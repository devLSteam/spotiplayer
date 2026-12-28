package app.spotidownloader;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ServiceInfo;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.drawable.Icon;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.media.MediaDescription;
import android.media.MediaMetadata;
import android.media.browse.MediaBrowser.MediaItem;
import android.media.session.MediaSession;
import android.media.session.PlaybackState;
import android.net.wifi.WifiManager;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.PowerManager;
import android.os.Process;
import android.os.SystemClock;
import android.service.media.MediaBrowserService;
import android.util.Log;
import java.io.File;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * Keeps the music playing in the background and connects it with the system:
 * notification, lock screen, buttons of headsets, cars and other apps with sound.
 * The player itself is in Rust and gets everything as a command.
 */
public class PlaybackService extends MediaBrowserService {
    // The same numbers as in gui/src/platform/android.rs.
    static final int PLAY = 0;
    static final int PAUSE = 1;
    static final int NEXT = 2;
    static final int PREVIOUS = 3;
    static final int SEEK = 4;
    static final int DUCK = 5;
    static final int UNDUCK = 6;
    static final int JUMP = 7;

    private static final String TAG = "spotidownloader";
    private static final String CHANNEL = "playback";
    private static final int NOTIFICATION = 3;
    private static final String EXTRA_COMMAND = "command";
    /** How long a paused player stays ready before the system may end it. */
    private static final long IDLE_MS = 10 * 60 * 1000;
    /** How long the app may take to open. */
    private static final long OPEN_MS = 8 * 1000;

    private static final String ROOT = "root";
    /** Android Auto, the assistant, and what tests such apps. */
    private static final List<String> CARS = Arrays.asList(
            "com.google.android.projection.gearhead",
            "com.google.android.googlequicksearchbox",
            "com.google.android.carassistant",
            "com.google.android.mediasimulator",
            "com.example.android.mediacontroller");

    /** What is playing. Only used on the main thread. */
    static final class Now {
        String title;
        String artist;
        String album;
        String cover;
        long durationMs;
        long positionMs;
        /** When it was there, on the clock of SystemClock.elapsedRealtime. */
        long since;
        boolean playing;
    }

    private static Now now;
    private static PlaybackService running;
    private static String queue = "[]";

    private final Handler handler = new Handler(Looper.getMainLooper());
    private final Runnable idle = this::rest;
    private MediaSession session;
    private AudioManager audio;
    private AudioFocusRequest focus;
    private PowerManager.WakeLock wakeLock;
    private WifiManager.WifiLock wifiLock;
    private boolean hasFocus;
    /** Paused by a call or another app that is done soon. */
    private boolean resumes;
    private boolean foreground;
    /** Not only there for a car that looks at the lists. */
    private boolean started;
    private final Runnable notOpened = this::askToOpen;
    private boolean listensForUnplug;
    private String coverFile;
    private Bitmap cover;

    private final BroadcastReceiver unplugged = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            MainActivity.playerCommand(PAUSE, 0);
        }
    };

    /** What is playing, or null without a player. */
    static Now now() {
        return now;
    }

    /** Shows what is playing; null ends the service. Main thread only. */
    static void show(Context context, Now next) {
        now = next;
        if (next != null) {
            next.since = SystemClock.elapsedRealtime();
            WidgetData.keep(context, next);
        }
        HomeWidget.refresh(context);
        if (running != null) {
            running.update();
        }
        if (next != null && next.playing && (running == null || !running.started)) {
            try {
                context.startForegroundService(new Intent(context, PlaybackService.class));
            } catch (IllegalStateException e) {
                // Not allowed from the background; the music plays as long as
                // the system lets it.
                Log.w(TAG, "cannot start the playback service", e);
            }
        }
    }

    static void showQueue(String next) {
        queue = next;
        if (running != null) {
            running.updateQueue();
        }
    }

    static void listsChanged(Context context) {
        WidgetData.listsChanged();
        HomeWidget.refresh(context);
        if (running == null) {
            return;
        }
        running.notifyChildrenChanged(ROOT);
        for (int i = 0; i < sections(running).length(); i++) {
            running.notifyChildrenChanged(String.valueOf(i));
        }
    }

    @Override
    public void onCreate() {
        super.onCreate();
        running = this;
        getSystemService(NotificationManager.class)
                .createNotificationChannel(new NotificationChannel(
                        CHANNEL,
                        getString(R.string.playback_channel_name),
                        NotificationManager.IMPORTANCE_LOW));
        audio = getSystemService(AudioManager.class);
        focus = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                .setAudioAttributes(new AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                        .build())
                .setOnAudioFocusChangeListener(this::focusChanged, handler)
                .build();
        wakeLock = getSystemService(PowerManager.class)
                .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "spotidownloader:playback");
        wakeLock.setReferenceCounted(false);
        wifiLock = getApplicationContext()
                .getSystemService(WifiManager.class)
                .createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "spotidownloader:playback");
        wifiLock.setReferenceCounted(false);

        session = new MediaSession(this, "spotidownloader");
        session.setSessionActivity(openApp());
        session.setCallback(
                new MediaSession.Callback() {
                    @Override
                    public void onPlay() {
                        if (now == null) {
                            open("");
                        } else {
                            MainActivity.playerCommand(PLAY, 0);
                        }
                    }

                    @Override
                    public void onPlayFromMediaId(String id, Bundle extras) {
                        open(id);
                    }

                    @Override
                    public void onPlayFromSearch(String query, Bundle extras) {
                        open("search:" + (query == null ? "" : query));
                    }

                    @Override
                    public void onSkipToQueueItem(long id) {
                        MainActivity.playerCommand(JUMP, id);
                    }

                    @Override
                    public void onPause() {
                        resumes = false;
                        MainActivity.playerCommand(PAUSE, 0);
                    }

                    @Override
                    public void onSkipToNext() {
                        MainActivity.playerCommand(NEXT, 0);
                    }

                    @Override
                    public void onSkipToPrevious() {
                        MainActivity.playerCommand(PREVIOUS, 0);
                    }

                    @Override
                    public void onSeekTo(long position) {
                        MainActivity.playerCommand(SEEK, position);
                    }

                    @Override
                    public void onStop() {
                        MainActivity.playerCommand(PAUSE, 0);
                    }
                },
                handler);
        session.setActive(true);
        setSessionToken(session.getSessionToken());
        updateQueue();
        if (now != null) {
            showState();
        }
    }

    private static final long ACTIONS = PlaybackState.ACTION_PLAY
            | PlaybackState.ACTION_PAUSE
            | PlaybackState.ACTION_PLAY_PAUSE
            | PlaybackState.ACTION_SKIP_TO_NEXT
            | PlaybackState.ACTION_SKIP_TO_PREVIOUS
            | PlaybackState.ACTION_SKIP_TO_QUEUE_ITEM
            | PlaybackState.ACTION_PLAY_FROM_MEDIA_ID
            | PlaybackState.ACTION_PLAY_FROM_SEARCH
            | PlaybackState.ACTION_SEEK_TO
            | PlaybackState.ACTION_STOP;

    /** Plays something new, for which the app has to be there. */
    private void open(String what) {
        boolean opens = !MainActivity.isAlive();
        MainActivity.play(this, what);
        if (opens) {
            session.setPlaybackState(new PlaybackState.Builder()
                    .setActions(ACTIONS)
                    .setState(PlaybackState.STATE_CONNECTING, 0, 0f)
                    .build());
            handler.removeCallbacks(notOpened);
            handler.postDelayed(notOpened, OPEN_MS);
        }
    }

    /** Apps may not always open themselves. */
    private void askToOpen() {
        if (!MainActivity.isAlive()) {
            session.setPlaybackState(new PlaybackState.Builder()
                    .setActions(ACTIONS)
                    .setState(PlaybackState.STATE_ERROR, 0, 0f)
                    .setErrorMessage(getString(R.string.open_on_phone))
                    .build());
        }
    }

    private void updateQueue() {
        List<MediaSession.QueueItem> items = new ArrayList<>();
        try {
            JSONArray next = new JSONArray(queue);
            for (int i = 0; i < next.length(); i++) {
                JSONObject song = next.getJSONObject(i);
                MediaDescription description = new MediaDescription.Builder()
                        .setMediaId(String.valueOf(i))
                        .setTitle(song.getString("title"))
                        .setSubtitle(song.getString("artist"))
                        .build();
                items.add(new MediaSession.QueueItem(description, i));
            }
        } catch (JSONException e) {
            Log.w(TAG, "cannot show the queue", e);
        }
        session.setQueueTitle(getString(R.string.queue));
        session.setQueue(items.isEmpty() ? null : items);
    }

    // The lists, as gui/src/car.rs left them.

    static JSONArray sections(Context context) {
        File file = new File(context.getFilesDir(), "car.json");
        try {
            return new JSONArray(
                    new String(Files.readAllBytes(file.toPath()), StandardCharsets.UTF_8));
        } catch (IOException | JSONException e) {
            // The app was never opened.
            return new JSONArray();
        }
    }

    @Override
    public BrowserRoot onGetRoot(String client, int uid, Bundle hints) {
        String[] packages = getPackageManager().getPackagesForUid(uid);
        boolean itself = packages != null && Arrays.asList(packages).contains(client);
        boolean known = uid == Process.myUid()
                || uid == Process.SYSTEM_UID
                || (itself && CARS.contains(client));
        if (!known || (hints != null && hints.getBoolean(BrowserRoot.EXTRA_RECENT))) {
            return null;
        }
        Bundle style = new Bundle();
        style.putBoolean("android.media.browse.CONTENT_STYLE_SUPPORTED", true);
        // Everything as a grid of covers.
        style.putInt("android.media.browse.CONTENT_STYLE_PLAYABLE_HINT", 2);
        return new BrowserRoot(ROOT, style);
    }

    @Override
    public void onLoadChildren(String parent, Result<List<MediaItem>> result) {
        JSONArray sections = sections(this);
        List<MediaItem> items = new ArrayList<>();
        try {
            if (ROOT.equals(parent)) {
                for (int i = 0; i < sections.length(); i++) {
                    MediaDescription tab = new MediaDescription.Builder()
                            .setMediaId(String.valueOf(i))
                            .setTitle(sections.getJSONObject(i).getString("title"))
                            .build();
                    items.add(new MediaItem(tab, MediaItem.FLAG_BROWSABLE));
                }
            } else {
                JSONArray entries = sections.getJSONObject(Integer.parseInt(parent))
                        .getJSONArray("entries");
                for (int i = 0; i < entries.length(); i++) {
                    JSONObject entry = entries.getJSONObject(i);
                    MediaDescription.Builder list = new MediaDescription.Builder()
                            .setMediaId(entry.getString("uri"))
                            .setTitle(entry.getString("title"))
                            .setSubtitle(entry.getString("subtitle"));
                    if (!entry.isNull("cover")) {
                        list.setIconUri(Covers.uri(entry.getString("cover")));
                    }
                    items.add(new MediaItem(list.build(), MediaItem.FLAG_PLAYABLE));
                }
            }
        } catch (JSONException | NumberFormatException e) {
            Log.w(TAG, "cannot show " + parent, e);
        }
        result.sendResult(items);
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        // Every start asks for a notification, whatever comes of it.
        started = true;
        enterForeground();
        update();
        int command = intent == null ? -1 : intent.getIntExtra(EXTRA_COMMAND, -1);
        if (command >= 0) {
            MainActivity.playerCommand(command, 0);
        }
        // Without the activity there is nothing to continue.
        return START_NOT_STICKY;
    }

    private void enterForeground() {
        try {
            startForeground(
                    NOTIFICATION,
                    notification(),
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK);
            foreground = true;
        } catch (IllegalStateException e) {
            Log.w(TAG, "cannot stay in the foreground", e);
        }
    }

    private void update() {
        if (now == null) {
            // A car may keep the service.
            handler.removeCallbacks(idle);
            listenForUnplug(false);
            abandonFocus();
            wakeLock.release();
            wifiLock.release();
            stopForeground(STOP_FOREGROUND_REMOVE);
            foreground = false;
            started = false;
            session.setPlaybackState(new PlaybackState.Builder()
                    .setActions(ACTIONS)
                    .setState(PlaybackState.STATE_NONE, 0, 0f)
                    .build());
            stopSelf();
            return;
        }
        showState();
        handler.removeCallbacks(idle);
        if (now.playing) {
            requestFocus();
            wakeLock.acquire();
            wifiLock.acquire();
            listenForUnplug(true);
            if (!foreground && started) {
                enterForeground();
            }
        } else {
            wakeLock.release();
            wifiLock.release();
            listenForUnplug(false);
            if (!resumes) {
                abandonFocus();
            }
            handler.postDelayed(idle, IDLE_MS);
        }
        if (started) {
            getSystemService(NotificationManager.class).notify(NOTIFICATION, notification());
        }
    }

    private void showState() {
        handler.removeCallbacks(notOpened);
        loadCover();
        session.setMetadata(new MediaMetadata.Builder()
                .putString(MediaMetadata.METADATA_KEY_TITLE, now.title)
                .putString(MediaMetadata.METADATA_KEY_ARTIST, now.artist)
                .putString(MediaMetadata.METADATA_KEY_ALBUM, now.album)
                .putLong(MediaMetadata.METADATA_KEY_DURATION, now.durationMs)
                .putBitmap(MediaMetadata.METADATA_KEY_ALBUM_ART, cover)
                .build());
        session.setPlaybackState(new PlaybackState.Builder()
                .setActions(ACTIONS)
                .setState(
                        now.playing ? PlaybackState.STATE_PLAYING : PlaybackState.STATE_PAUSED,
                        now.positionMs,
                        now.playing ? 1f : 0f)
                .build());
    }

    /** Paused for long: the notification stays, but can be swiped away. */
    private void rest() {
        stopForeground(STOP_FOREGROUND_DETACH);
        foreground = false;
    }

    private void loadCover() {
        if (now.cover == null) {
            cover = null;
        } else if (!now.cover.equals(coverFile)) {
            cover = BitmapFactory.decodeFile(now.cover);
        }
        coverFile = now.cover;
    }

    private void requestFocus() {
        if (hasFocus) {
            return;
        }
        resumes = false;
        hasFocus = audio.requestAudioFocus(focus) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED;
        if (!hasFocus) {
            // Such as during a call.
            MainActivity.playerCommand(PAUSE, 0);
        }
    }

    private void abandonFocus() {
        if (hasFocus) {
            audio.abandonAudioFocusRequest(focus);
            hasFocus = false;
        }
    }

    private void focusChanged(int change) {
        switch (change) {
            case AudioManager.AUDIOFOCUS_GAIN:
                hasFocus = true;
                MainActivity.playerCommand(UNDUCK, 0);
                if (resumes) {
                    resumes = false;
                    MainActivity.playerCommand(PLAY, 0);
                }
                break;
            case AudioManager.AUDIOFOCUS_LOSS:
                hasFocus = false;
                resumes = false;
                MainActivity.playerCommand(PAUSE, 0);
                break;
            case AudioManager.AUDIOFOCUS_LOSS_TRANSIENT:
                // The request stays, so the system tells when it is over.
                resumes = now != null && now.playing;
                MainActivity.playerCommand(PAUSE, 0);
                break;
            case AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK:
                MainActivity.playerCommand(DUCK, 0);
                break;
            default:
                break;
        }
    }

    private void listenForUnplug(boolean on) {
        if (on == listensForUnplug) {
            return;
        }
        listensForUnplug = on;
        if (on) {
            registerReceiver(
                    unplugged, new IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY));
        } else {
            unregisterReceiver(unplugged);
        }
    }

    private Notification notification() {
        boolean playing = now != null && now.playing;
        return new Notification.Builder(this, CHANNEL)
                .setSmallIcon(R.drawable.notification)
                .setContentTitle(now == null ? getString(R.string.app_name) : now.title)
                .setContentText(now == null ? null : now.artist)
                .setLargeIcon(cover)
                .setContentIntent(openApp())
                .setVisibility(Notification.VISIBILITY_PUBLIC)
                .setOnlyAlertOnce(true)
                .setShowWhen(false)
                .setOngoing(playing)
                .addAction(action(
                        android.R.drawable.ic_media_previous, R.string.previous, PREVIOUS))
                .addAction(playing
                        ? action(android.R.drawable.ic_media_pause, R.string.pause, PAUSE)
                        : action(android.R.drawable.ic_media_play, R.string.play, PLAY))
                .addAction(action(android.R.drawable.ic_media_next, R.string.next, NEXT))
                .setStyle(new Notification.MediaStyle()
                        .setMediaSession(session.getSessionToken())
                        .setShowActionsInCompactView(0, 1, 2))
                .build();
    }

    private Notification.Action action(int icon, int text, int command) {
        Intent intent = new Intent(this, PlaybackService.class).putExtra(EXTRA_COMMAND, command);
        PendingIntent pending = PendingIntent.getForegroundService(
                this,
                command,
                intent,
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        return new Notification.Action.Builder(
                        Icon.createWithResource(this, icon), getString(text), pending)
                .build();
    }

    private PendingIntent openApp() {
        return PendingIntent.getActivity(
                this, 0, new Intent(this, MainActivity.class), PendingIntent.FLAG_IMMUTABLE);
    }

    @Override
    public void onDestroy() {
        running = null;
        handler.removeCallbacks(idle);
        handler.removeCallbacks(notOpened);
        listenForUnplug(false);
        abandonFocus();
        wakeLock.release();
        wifiLock.release();
        session.release();
        super.onDestroy();
    }
}
