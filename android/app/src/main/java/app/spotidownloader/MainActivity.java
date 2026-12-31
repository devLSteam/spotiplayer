package app.spotidownloader;

import android.Manifest;
import android.app.AlertDialog;
import android.app.NativeActivity;
import android.content.ActivityNotFoundException;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.Context;
import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.content.pm.verify.domain.DomainVerificationManager;
import android.content.pm.verify.domain.DomainVerificationUserState;
import android.database.Cursor;
import android.media.MediaMetadataRetriever;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.os.ParcelFileDescriptor;
import android.os.PowerManager;
import android.provider.DocumentsContract;
import android.provider.DocumentsContract.Document;
import android.provider.MediaStore;
import android.provider.Settings;
import android.text.TextUtils;
import android.util.Log;
import android.view.Display;
import android.view.WindowManager;
import android.widget.Toast;
import java.io.File;
import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import java.util.TreeSet;

/**
 * Hosts the Rust app and gives it access to what only Java can do. The methods
 * without callers here are called from gui/src/platform/android.rs.
 */
public class MainActivity extends NativeActivity {
    private static final String TAG = "spotiplayer";
    private static final int PICK_FOLDER = 1;
    private static final int PICK_FONT = 2;
    private static final int PICK_PICTURE = 3;
    private static final int SAVE_COPY = 4;
    /** Enough for a cover. */
    private static final int PICTURE_SIZE = 1280;
    /** Bigger files are not taken for fonts. */
    private static final long MAX_FONT = 40L * 1024 * 1024;
    private static final long MAX_HISTORY = 600L * 1024 * 1024;
    /** How large the file may be that is being chosen. */
    private volatile long largest = MAX_FONT;
    private static final String FOLDER = "spotidownloader";

    private boolean serviceRunning;
    private volatile boolean onScreen;
    private boolean askedForNotifications;

    static {
        System.loadLibrary("spotiplayer_app");
    }

    private static native void folderPicked(String uri);

    private File toSave;

    private static native void fontPicked(String path);

    private static native void shared(String text);

    /** Passes on a command of {@link PlaybackService} to the player. */
    static native void playerCommand(int command, long value);

    /** What a car wants to hear. Waits until the app is ready. */
    private static native void wanted(String what);

    /** The user sees the app again. */
    private static native void returned();

    private static boolean alive;

    /** Whether the app, and with it the player, is there. Main thread only. */
    static boolean isAlive() {
        return alive;
    }

    /**
     * Plays an address, what follows "search:", or goes on for "". Opens the
     * app if it is not there, which the system may prevent.
     */
    static void play(Context context, String what) {
        wanted(what);
        if (alive) {
            return;
        }
        try {
            context.startActivity(new Intent(context, AppActivity.class)
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
        } catch (ActivityNotFoundException | SecurityException e) {
            Log.w(TAG, "cannot open the app", e);
        }
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        alive = true;
        // Coming back from the recent apps repeats the intent.
        boolean again = (getIntent().getFlags() & Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0;
        if (state == null && !again) {
            receive(getIntent());
        }
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        receive(intent);
    }

    private static void receive(Intent intent) {
        if (Intent.ACTION_SEND.equals(intent.getAction())) {
            String text = intent.getStringExtra(Intent.EXTRA_TEXT);
            if (text != null) {
                shared(text);
            }
        } else if (HomeWidget.ACTION_WANTED.equals(intent.getAction())) {
            String what = intent.getStringExtra(HomeWidget.EXTRA_WANTED);
            if (what != null) {
                wanted(what);
            }
        } else if (Intent.ACTION_VIEW.equals(intent.getAction())) {
            Uri link = intent.getData();
            // The own scheme only brings the app to the front.
            if (link != null && !"spotiplayer".equals(link.getScheme())) {
                shared(link.toString());
            }
        }
    }

    /**
     * Whether links to Spotify open here: "on" or "off", or "" where the
     * system asks each time and there is nothing to set.
     */
    public String opensLinks() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) {
            return "";
        }
        try {
            DomainVerificationUserState state =
                    getSystemService(DomainVerificationManager.class)
                            .getDomainVerificationUserState(getPackageName());
            if (state == null) {
                return "";
            }
            Integer chosen = state.getHostToStateMap().get("open.spotify.com");
            boolean on = state.isLinkHandlingAllowed() && chosen != null
                    && chosen != DomainVerificationUserState.DOMAIN_STATE_NONE;
            return on ? "on" : "off";
        } catch (PackageManager.NameNotFoundException e) {
            Log.w(TAG, "cannot see which links open here", e);
            return "";
        }
    }

    /** Opens the system's page where the user allows it. */
    public void chooseLinks() {
        runOnUiThread(() -> {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) {
                return;
            }
            Uri app = Uri.fromParts("package", getPackageName(), null);
            try {
                startActivity(new Intent(Settings.ACTION_APP_OPEN_BY_DEFAULT_SETTINGS, app));
            } catch (ActivityNotFoundException e) {
                // Some makers leave that page out; it is also in this one.
                startActivity(new Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, app));
            }
        });
    }

    @Override
    protected void onResume() {
        super.onResume();
        onScreen = true;
        returned();
    }

    @Override
    protected void onPause() {
        onScreen = false;
        super.onPause();
    }

    /** Shows a notification unless the app is on screen. */
    public void notifyUser(String text) {
        runOnUiThread(() -> {
            if (!onScreen) {
                WorkService.notifyUser(this, text);
            }
        });
    }

    /** Whether anybody sees it and the battery lasts. */
    public boolean mayAnimate() {
        PowerManager power = getSystemService(PowerManager.class);
        return onScreen && !power.isPowerSaveMode();
    }

    /** Shows the app with this icon, one of those in the manifest. */
    public void setIcon(String chosen) {
        PackageManager packages = getPackageManager();
        String[] names = {"MainActivity", "IconPlay", "IconClassic", "IconNight", "IconSnow", "IconSunset", "IconViolet"};
        // The new one first, so there is always one.
        setShown(packages, chosen, true);
        for (String name : names) {
            if (!name.equals(chosen)) {
                setShown(packages, name, false);
            }
        }
    }

    private void setShown(PackageManager packages, String name, boolean shown) {
        ComponentName icon = new ComponentName(getPackageName(), "app.spotidownloader." + name);
        int now = packages.getComponentEnabledSetting(icon);
        boolean usual = name.equals("MainActivity");
        boolean before = now == PackageManager.COMPONENT_ENABLED_STATE_DEFAULT
                ? usual : now == PackageManager.COMPONENT_ENABLED_STATE_ENABLED;
        if (before != shown) {
            packages.setComponentEnabledSetting(icon,
                    shown ? PackageManager.COMPONENT_ENABLED_STATE_ENABLED
                            : PackageManager.COMPONENT_ENABLED_STATE_DISABLED,
                    PackageManager.DONT_KILL_APP);
        }
    }

    public Canvas openCanvas(String file, int width) throws IOException {
        return new Canvas(file, width);
    }

    public boolean onWifi() {
        ConnectivityManager manager = getSystemService(ConnectivityManager.class);
        Network network = manager.getActiveNetwork();
        NetworkCapabilities current =
                network == null ? null : manager.getNetworkCapabilities(network);
        return current != null
                && (current.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)
                        || current.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET));
    }

    /** Shows the folder that export used for {@code subdir}. */
    public void openFolder(String tree, String subdir) throws IOException {
        Uri folder;
        if (tree == null) {
            folder = DocumentsContract.buildDocumentUri(
                    "com.android.externalstorage.documents", "primary:" + musicDirectory(subdir));
        } else {
            folder = targetDirectory(Uri.parse(tree), subdir);
        }
        Intent view = new Intent(Intent.ACTION_VIEW)
                .setDataAndType(folder, Document.MIME_TYPE_DIR);
        if (tree != null) {
            view.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
        }
        runOnUiThread(() -> {
            try {
                startActivity(view);
            } catch (RuntimeException e) {
                Log.w(TAG, "cannot open the folder", e);
                Toast.makeText(this, R.string.no_file_manager, Toast.LENGTH_LONG).show();
            }
        });
    }

    /** Going back from the first page must not end running downloads. */
    @Override
    public void finish() {
        moveTaskToBack(true);
    }

    /** Opens the sign-in page in the browser the user picks. */
    public void openUrl(String url) {
        runOnUiThread(() -> {
            // Only real browsers handle an address without a host, so this
            // leaves out apps like Spotify's that open just their own links.
            Intent any = new Intent(Intent.ACTION_VIEW, Uri.fromParts("https", "", null))
                    .addCategory(Intent.CATEGORY_BROWSABLE);
            PackageManager packages = getPackageManager();
            List<ResolveInfo> browsers = new ArrayList<>();
            Set<String> seen = new HashSet<>();
            for (ResolveInfo info :
                    packages.queryIntentActivities(any, PackageManager.MATCH_ALL)) {
                if (info.activityInfo.exported && seen.add(info.activityInfo.packageName)) {
                    browsers.add(info);
                }
            }
            if (browsers.size() < 2) {
                openIn(url, browsers.isEmpty() ? null : browsers.get(0));
                return;
            }
            CharSequence[] names = new CharSequence[browsers.size()];
            for (int i = 0; i < names.length; i++) {
                names[i] = browsers.get(i).loadLabel(packages);
            }
            new AlertDialog.Builder(this, android.R.style.Theme_Material_Dialog_Alert)
                    .setTitle(R.string.choose_browser)
                    .setItems(names, (dialog, index) -> openIn(url, browsers.get(index)))
                    .show();
        });
    }

    private void openIn(String url, ResolveInfo browser) {
        Intent view = new Intent(Intent.ACTION_VIEW, Uri.parse(url))
                .addCategory(Intent.CATEGORY_BROWSABLE);
        if (browser != null) {
            view.setClassName(browser.activityInfo.packageName, browser.activityInfo.name);
        }
        try {
            startActivity(view);
        } catch (RuntimeException e) {
            Log.w(TAG, "cannot open a browser", e);
            Toast.makeText(this, R.string.no_browser, Toast.LENGTH_LONG).show();
        }
    }

    /** Lets the user pick an app to send a link to. */
    public void shareText(String text) {
        runOnUiThread(() -> {
            Intent send = new Intent(Intent.ACTION_SEND)
                    .setType("text/plain")
                    .putExtra(Intent.EXTRA_TEXT, text);
            startActivity(Intent.createChooser(send, null));
        });
    }

    /** The modes that only differ from the current one in how fast they are. */
    private List<Display.Mode> displayModes() {
        Display display = getWindowManager().getDefaultDisplay();
        Display.Mode now = display.getMode();
        List<Display.Mode> modes = new ArrayList<>();
        for (Display.Mode mode : display.getSupportedModes()) {
            if (mode.getPhysicalWidth() == now.getPhysicalWidth()
                    && mode.getPhysicalHeight() == now.getPhysicalHeight()) {
                modes.add(mode);
            }
        }
        return modes;
    }

    /** Pictures per second the display can show, like "60,90,120". */
    public String frameRates() {
        TreeSet<Integer> rates = new TreeSet<>();
        for (Display.Mode mode : displayModes()) {
            int rate = Math.round(mode.getRefreshRate());
            // Slower ones are for resting pictures.
            if (rate >= 48) {
                rates.add(rate);
            }
        }
        return TextUtils.join(",", rates);
    }

    /** "0" leaves the choice to the system. */
    public void setFrameRate(String text) {
        int rate = Integer.parseInt(text);
        runOnUiThread(() -> {
            WindowManager.LayoutParams params = getWindow().getAttributes();
            params.preferredDisplayModeId = 0;
            for (Display.Mode mode : displayModes()) {
                if (rate > 0 && Math.round(mode.getRefreshRate()) == rate) {
                    params.preferredDisplayModeId = mode.getModeId();
                }
            }
            getWindow().setAttributes(params);
        });
    }

    /** Shows the text in a notification while working; null ends it. */
    public void setWork(String text) {
        runOnUiThread(() -> {
            Intent service = new Intent(this, WorkService.class);
            if (text == null) {
                serviceRunning = false;
                stopService(service);
                return;
            }
            if (serviceRunning) {
                WorkService.update(this, text);
                return;
            }
            askForNotifications();
            try {
                startForegroundService(service.putExtra(WorkService.EXTRA_TEXT, text));
                serviceRunning = true;
            } catch (IllegalStateException e) {
                // Not allowed from the background; go on without it.
                Log.w(TAG, "cannot start the service", e);
            }
        });
    }

    private void askForNotifications() {
        if (Build.VERSION.SDK_INT >= 33
                && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
                        != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(new String[] {Manifest.permission.POST_NOTIFICATIONS}, 0);
        }
    }

    /** Shows the next songs, given as JSON, in the car. */
    public void setQueue(String next) {
        runOnUiThread(() -> PlaybackService.showQueue(next));
    }

    /** Tells the car that there are other lists now. */
    public void listsChanged() {
        runOnUiThread(() -> PlaybackService.listsChanged(this));
    }

    /** Lets the widgets read their file again. */
    public void widgetsChanged() {
        runOnUiThread(() -> {
            WidgetData.fileChanged();
            HomeWidget.refresh(this);
        });
    }

    /** Whether the lyrics are to be loaded for the home screen. */
    public boolean hasLyricsWidget() {
        return WidgetLyrics.isWanted(this);
    }

    /** Tells the system what is playing. Without a title, nothing is. */
    public void setPlayback(
            String title,
            String artist,
            String album,
            String cover,
            long durationMs,
            long positionMs,
            boolean playing) {
        runOnUiThread(() -> {
            PlaybackService.Now now = null;
            if (title != null) {
                now = new PlaybackService.Now();
                now.title = title;
                now.artist = artist;
                now.album = album;
                now.cover = cover;
                now.durationMs = durationMs;
                now.positionMs = positionMs;
                now.playing = playing;
            }
            if (playing && onScreen && !askedForNotifications) {
                askedForNotifications = true;
                askForNotifications();
            }
            PlaybackService.show(this, now);
        });
    }

    /**
     * Opens a download that export put there. {@code file} is its name below
     * the download folder. Returns a file descriptor the caller has to close.
     */
    public int openAudio(String tree, String file) throws IOException {
        int slash = file.lastIndexOf('/');
        String subdir = slash < 0 ? null : file.substring(0, slash);
        String name = file.substring(slash + 1);
        Uri found = null;
        if (tree == null) {
            Uri list = MediaStore.Audio.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY);
            try (Cursor cursor = getContentResolver().query(
                    list,
                    new String[] {MediaStore.MediaColumns._ID},
                    MediaStore.MediaColumns.RELATIVE_PATH + "=? AND "
                            + MediaStore.MediaColumns.DISPLAY_NAME + "=?",
                    new String[] {musicDirectory(subdir) + "/", name},
                    null)) {
                if (cursor != null && cursor.moveToFirst()) {
                    found = Uri.withAppendedPath(list, cursor.getString(0));
                }
            }
        } else {
            Uri root = Uri.parse(tree);
            Uri directory = DocumentsContract.buildDocumentUriUsingTree(
                    root, DocumentsContract.getTreeDocumentId(root));
            for (String part : parts(subdir)) {
                directory = directory == null ? null : findChild(root, directory, part, true);
            }
            found = directory == null ? null : findChild(root, directory, name, false);
        }
        if (found == null) {
            throw new IOException(name + " is gone");
        }
        return openFile(found.toString());
    }

    /** Returns a file descriptor the caller has to close. */
    public int openFile(String uri) throws IOException {
        try (ParcelFileDescriptor descriptor =
                getContentResolver().openFileDescriptor(Uri.parse(uri), "r")) {
            if (descriptor == null) {
                throw new IOException("cannot read the file");
            }
            return descriptor.detachFd();
        }
    }

    /**
     * All files in a folder chosen by the user and those below it, one in each
     * line: its address, a tab and its name.
     */
    public String filesIn(String tree) {
        Uri root = Uri.parse(tree);
        StringBuilder files = new StringBuilder();
        ArrayDeque<String> folders = new ArrayDeque<>();
        folders.add(DocumentsContract.getTreeDocumentId(root));
        String[] columns = {
            Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME, Document.COLUMN_MIME_TYPE
        };
        while (!folders.isEmpty()) {
            Uri children =
                    DocumentsContract.buildChildDocumentsUriUsingTree(root, folders.remove());
            try (Cursor cursor = getContentResolver().query(children, columns, null, null, null)) {
                while (cursor != null && cursor.moveToNext()) {
                    String id = cursor.getString(0);
                    String name = cursor.getString(1);
                    if (Document.MIME_TYPE_DIR.equals(cursor.getString(2))) {
                        folders.add(id);
                    } else if (name != null) {
                        files.append(DocumentsContract.buildDocumentUriUsingTree(root, id))
                                .append('\t')
                                .append(name.replaceAll("[\\r\\n]", " "))
                                .append('\n');
                    }
                }
            }
        }
        return files.toString();
    }

    public void pickFolder() {
        runOnUiThread(() -> {
            try {
                startActivityForResult(
                        new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE), PICK_FOLDER);
            } catch (RuntimeException e) {
                Log.w(TAG, "no folder picker", e);
            }
        });
    }

    /** Lets the phone answer a touch. */
    public void haptic(String feel) {
        runOnUiThread(() -> Haptics.play(this, feel));
    }

    /** Lets a beat be felt, from 0 to 1. */
    public void beat(String strength) {
        runOnUiThread(() -> Haptics.beat(this, Float.parseFloat(strength)));
    }

    public void pickHistory() {
        largest = MAX_HISTORY;
        pickFile();
    }

    public void pickFont() {
        largest = MAX_FONT;
        pickFile();
    }

    private void pickFile() {
        runOnUiThread(() -> {
            try {
                // Many apps do not know the type of font files.
                startActivityForResult(
                        new Intent(Intent.ACTION_OPEN_DOCUMENT)
                                .addCategory(Intent.CATEGORY_OPENABLE)
                                .setType("*/*"),
                        PICK_FONT);
            } catch (RuntimeException e) {
                Log.w(TAG, "no file picker", e);
            }
        });
    }

    public void pickPicture() {
        runOnUiThread(() -> {
            try {
                startActivityForResult(
                        new Intent(Intent.ACTION_OPEN_DOCUMENT)
                                .addCategory(Intent.CATEGORY_OPENABLE)
                                .setType("image/*"),
                        PICK_PICTURE);
            } catch (RuntimeException e) {
                Log.w(TAG, "no picture picker", e);
            }
        });
    }

    private android.net.wifi.WifiManager.MulticastLock multicast;

    /** Lets others in the network find this phone. */
    public synchronized void setMulticast(String on) {
        if (multicast == null) {
            multicast = getApplicationContext()
                    .getSystemService(android.net.wifi.WifiManager.class)
                    .createMulticastLock("spotiplayer:together");
            multicast.setReferenceCounted(false);
        }
        if ("on".equals(on)) {
            multicast.acquire();
        } else {
            multicast.release();
        }
    }

    /** Hands over a new version of the app, which was already fetched. */
    public void installUpdate(String path) {
        new Thread(() -> {
            File file = new File(path);
            try {
                Installer.install(getApplicationContext(), file);
            } catch (IOException | RuntimeException e) {
                Log.w(TAG, "cannot install the update", e);
                runOnUiThread(() ->
                        Toast.makeText(this, R.string.update_failed, Toast.LENGTH_LONG).show());
            } finally {
                file.delete();
            }
        }).start();
    }

    private Tilt tilt;

    public void setTilt(String on) {
        runOnUiThread(() -> {
            if (tilt == null) {
                tilt = new Tilt(this);
            }
            tilt.set("on".equals(on));
        });
    }

    /** From -1 for the left to 1 for the right. */
    static native void tilted(float tilt);

    /** Lets the user choose where a copy of this file goes. */
    public void saveCopy(String path) {
        runOnUiThread(() -> {
            toSave = new File(path);
            try {
                startActivityForResult(
                        new Intent(Intent.ACTION_CREATE_DOCUMENT)
                                .addCategory(Intent.CATEGORY_OPENABLE)
                                .setType("application/json")
                                .putExtra(Intent.EXTRA_TITLE, toSave.getName()),
                        SAVE_COPY);
            } catch (RuntimeException e) {
                Log.w(TAG, "no file picker", e);
                fontPicked("");
            }
        });
    }

    private void copyTo(Uri target) {
        File file = toSave;
        try (java.io.OutputStream out = getContentResolver().openOutputStream(target, "wt")) {
            java.nio.file.Files.copy(file.toPath(), out);
            fontPicked(file.getPath());
        } catch (IOException | RuntimeException e) {
            Log.w(TAG, "cannot save the copy", e);
            fontPicked("");
        }
    }

    /** The system knows more kinds of pictures, and which side is up. */
    private void copyPicture(Uri picture) {
        File copy = new File(getCacheDir(), "picked.jpg");
        try (java.io.OutputStream out = new java.io.FileOutputStream(copy)) {
            android.graphics.Bitmap bitmap = android.graphics.ImageDecoder.decodeBitmap(
                    android.graphics.ImageDecoder.createSource(getContentResolver(), picture),
                    (decoder, info, source) -> {
                        decoder.setAllocator(android.graphics.ImageDecoder.ALLOCATOR_SOFTWARE);
                        int side = Math.min(info.getSize().getWidth(), info.getSize().getHeight());
                        decoder.setTargetSampleSize(Math.max(1, side / PICTURE_SIZE));
                    });
            bitmap.compress(android.graphics.Bitmap.CompressFormat.JPEG, 95, out);
        } catch (IOException | RuntimeException e) {
            Log.w(TAG, "cannot read the picture", e);
        }
        fontPicked(copy.getPath());
    }

    private void copyFont(Uri font) {
        File copy = new File(getCacheDir(), "picked.font");
        try (java.io.InputStream in = getContentResolver().openInputStream(font);
                java.io.OutputStream out = new java.io.FileOutputStream(copy)) {
            byte[] buffer = new byte[64 * 1024];
            long size = 0;
            int read;
            // One byte too many is enough to be refused later.
            while (size <= largest && (read = in.read(buffer)) > 0) {
                out.write(buffer, 0, read);
                size += read;
            }
        } catch (IOException | RuntimeException e) {
            Log.w(TAG, "cannot read the font", e);
        }
        fontPicked(copy.getPath());
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        if (request == PICK_FONT && result == RESULT_OK && data != null) {
            Uri font = data.getData();
            new Thread(() -> copyFont(font), "font").start();
            return;
        }
        if (request == SAVE_COPY && result == RESULT_OK && data != null && toSave != null) {
            Uri target = data.getData();
            new Thread(() -> copyTo(target), "copy").start();
            return;
        }
        if (request == PICK_PICTURE && result == RESULT_OK && data != null) {
            Uri picture = data.getData();
            new Thread(() -> copyPicture(picture), "picture").start();
            return;
        }
        if (request != PICK_FOLDER || result != RESULT_OK || data == null) {
            return;
        }
        Uri tree = data.getData();
        getContentResolver().takePersistableUriPermission(
                tree,
                Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_GRANT_WRITE_URI_PERMISSION);
        folderPicked(tree.toString());
    }

    /** Readable name of a folder chosen by the user. */
    public String folderName(String tree) {
        String id = DocumentsContract.getTreeDocumentId(Uri.parse(tree));
        String path = id.substring(id.indexOf(':') + 1);
        return path.isEmpty() ? "Device storage" : path;
    }

    /**
     * Copies a finished file to where the user can see it: into the chosen
     * folder, or into Music/spotidownloader if {@code tree} is null. Returns
     * its name there.
     */
    public String export(String path, String tree, String subdir, String mime) throws IOException {
        File file = new File(path);
        Uri target = tree == null
                ? exportToMusic(file, subdir, mime)
                : exportToTree(file, Uri.parse(tree), subdir, mime);
        // It differs if the name was taken.
        try (Cursor cursor = getContentResolver().query(
                target, new String[] {MediaStore.MediaColumns.DISPLAY_NAME}, null, null, null)) {
            if (cursor != null && cursor.moveToFirst() && cursor.getString(0) != null) {
                return cursor.getString(0);
            }
        }
        return file.getName();
    }

    /** Called from Rust. */
    public byte[] seal(byte[] plain) throws Exception {
        return Keys.seal(plain);
    }

    /** Called from Rust. */
    public byte[] unseal(byte[] sealed) throws Exception {
        return Keys.open(sealed);
    }

    /** Puts a JPEG among the pictures and returns the folder. */
    public String savePicture(byte[] jpeg, String name) throws IOException {
        String folder = Environment.DIRECTORY_PICTURES + "/" + FOLDER;
        ContentValues values = new ContentValues();
        values.put(MediaStore.MediaColumns.DISPLAY_NAME, name + ".jpg");
        values.put(MediaStore.MediaColumns.MIME_TYPE, "image/jpeg");
        values.put(MediaStore.MediaColumns.RELATIVE_PATH, folder);
        values.put(MediaStore.MediaColumns.IS_PENDING, 1);
        ContentResolver resolver = getContentResolver();
        Uri target = resolver.insert(
                MediaStore.Images.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY), values);
        if (target == null) {
            throw new IOException("no place for pictures");
        }
        try (OutputStream out = resolver.openOutputStream(target)) {
            if (out == null) {
                throw new IOException("cannot write the picture");
            }
            out.write(jpeg);
        } catch (IOException | RuntimeException e) {
            resolver.delete(target, null, null);
            throw e;
        }
        values.clear();
        values.put(MediaStore.MediaColumns.IS_PENDING, 0);
        resolver.update(target, values, null, null);
        return folder;
    }

    /** Copies a file that is not audio into the chosen folder, replacing an earlier one. */
    public void exportExtra(String path, String tree, String subdir, String name)
            throws IOException {
        Uri root = Uri.parse(tree);
        Uri directory = targetDirectory(root, subdir);
        Uri target = findChild(root, directory, name, false);
        if (target == null) {
            // Another type could get a second extension.
            target = DocumentsContract.createDocument(
                    getContentResolver(), directory, "application/octet-stream", name);
        }
        if (target == null) {
            throw new IOException("cannot create a file in the chosen folder");
        }
        copy(new File(path), target);
    }

    /**
     * Finds an earlier download by its name and length, where export puts it.
     * Returns its name or null.
     */
    public String findExisting(
            String tree, String subdir, String base, String extension, int durationMs) {
        ContentResolver resolver = getContentResolver();
        Uri list;
        Uri root = tree == null ? null : Uri.parse(tree);
        String idColumn;
        String where = null;
        String[] values = null;
        if (root == null) {
            list = MediaStore.Audio.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY);
            idColumn = MediaStore.MediaColumns._ID;
            where = MediaStore.MediaColumns.RELATIVE_PATH + "=?";
            values = new String[] {musicDirectory(subdir) + "/"};
        } else {
            Uri directory = DocumentsContract.buildDocumentUriUsingTree(
                    root, DocumentsContract.getTreeDocumentId(root));
            for (String part : parts(subdir)) {
                directory = findChild(root, directory, part, true);
                if (directory == null) {
                    return null;
                }
            }
            list = DocumentsContract.buildChildDocumentsUriUsingTree(
                    root, DocumentsContract.getDocumentId(directory));
            idColumn = Document.COLUMN_DOCUMENT_ID;
        }
        // Both use the same name for this column.
        String[] columns = {idColumn, MediaStore.MediaColumns.DISPLAY_NAME};
        try (Cursor cursor = resolver.query(list, columns, where, values, null)) {
            while (cursor != null && cursor.moveToNext()) {
                String name = cursor.getString(1);
                if (name == null || !isCopyOf(name, base, "." + extension)) {
                    continue;
                }
                Uri file = root == null
                        ? Uri.withAppendedPath(list, cursor.getString(0))
                        : DocumentsContract.buildDocumentUriUsingTree(root, cursor.getString(0));
                if (Math.abs(duration(file) - durationMs) <= 3000) {
                    return name;
                }
            }
        }
        return null;
    }

    /** Whether it is the name itself or one like "name (1).ogg". */
    private static boolean isCopyOf(String name, String base, String extension) {
        if (!name.startsWith(base)
                || !name.endsWith(extension)
                || name.length() < base.length() + extension.length()) {
            return false;
        }
        String between = name.substring(base.length(), name.length() - extension.length());
        return between.isEmpty() || between.matches(" \\(\\d+\\)");
    }

    /** Length of an audio file in milliseconds; negative if it cannot be read. */
    private long duration(Uri file) {
        MediaMetadataRetriever retriever = new MediaMetadataRetriever();
        try {
            retriever.setDataSource(this, file);
            String length =
                    retriever.extractMetadata(MediaMetadataRetriever.METADATA_KEY_DURATION);
            return length == null ? Long.MIN_VALUE / 2 : Long.parseLong(length);
        } catch (RuntimeException e) {
            Log.w(TAG, "cannot read the length", e);
            return Long.MIN_VALUE / 2;
        } finally {
            try {
                retriever.release();
            } catch (IOException | RuntimeException e) {
                Log.w(TAG, "cannot release the file", e);
            }
        }
    }

    private static String[] parts(String subdir) {
        return subdir == null ? new String[0] : subdir.split("/");
    }

    private static String musicDirectory(String subdir) {
        String directory = Environment.DIRECTORY_MUSIC + "/" + FOLDER;
        return subdir == null ? directory : directory + "/" + subdir;
    }

    /** Copies an album cover into the chosen folder, unless it already has one. */
    public void exportCover(String path, String tree, String subdir) throws IOException {
        File file = new File(path);
        Uri root = Uri.parse(tree);
        Uri directory = targetDirectory(root, subdir);
        if (findChild(root, directory, "cover.jpg", false) != null
                || findChild(root, directory, "cover.png", false) != null) {
            return;
        }
        String mime = path.endsWith(".png") ? "image/png" : "image/jpeg";
        exportToTree(file, root, subdir, mime);
    }

    private Uri exportToMusic(File file, String subdir, String mime) throws IOException {
        ContentResolver resolver = getContentResolver();
        String directory = musicDirectory(subdir);
        ContentValues values = new ContentValues();
        values.put(MediaStore.Audio.Media.DISPLAY_NAME, file.getName());
        values.put(MediaStore.Audio.Media.MIME_TYPE, mime);
        values.put(MediaStore.Audio.Media.RELATIVE_PATH, directory);
        values.put(MediaStore.Audio.Media.IS_PENDING, 1);
        Uri target = resolver.insert(
                MediaStore.Audio.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY), values);
        if (target == null) {
            throw new IOException("cannot create a file in " + directory);
        }
        try {
            copy(file, target);
        } catch (IOException | RuntimeException e) {
            resolver.delete(target, null, null);
            throw e;
        }
        values.clear();
        values.put(MediaStore.Audio.Media.IS_PENDING, 0);
        resolver.update(target, values, null, null);
        return target;
    }

    private Uri exportToTree(File file, Uri tree, String subdir, String mime) throws IOException {
        ContentResolver resolver = getContentResolver();
        Uri directory = targetDirectory(tree, subdir);
        Uri target = DocumentsContract.createDocument(resolver, directory, mime, file.getName());
        if (target == null) {
            throw new IOException("cannot create a file in the chosen folder");
        }
        try {
            copy(file, target);
        } catch (IOException | RuntimeException e) {
            DocumentsContract.deleteDocument(resolver, target);
            throw e;
        }
        return target;
    }

    private Uri targetDirectory(Uri tree, String subdir) throws IOException {
        Uri directory = DocumentsContract.buildDocumentUriUsingTree(
                tree, DocumentsContract.getTreeDocumentId(tree));
        for (String part : parts(subdir)) {
            directory = childDirectory(tree, directory, part);
        }
        return directory;
    }

    /** Finds a file or folder by its name; null if there is none. */
    private Uri findChild(Uri tree, Uri parent, String name, boolean folder) {
        ContentResolver resolver = getContentResolver();
        Uri children = DocumentsContract.buildChildDocumentsUriUsingTree(
                tree, DocumentsContract.getDocumentId(parent));
        String[] columns = {
            Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME, Document.COLUMN_MIME_TYPE
        };
        try (Cursor cursor = resolver.query(children, columns, null, null, null)) {
            while (cursor != null && cursor.moveToNext()) {
                if (name.equals(cursor.getString(1))
                        && folder == Document.MIME_TYPE_DIR.equals(cursor.getString(2))) {
                    return DocumentsContract.buildDocumentUriUsingTree(tree, cursor.getString(0));
                }
            }
        }
        return null;
    }

    private Uri childDirectory(Uri tree, Uri parent, String name) throws IOException {
        Uri existing = findChild(tree, parent, name, true);
        if (existing != null) {
            return existing;
        }
        Uri created = DocumentsContract.createDocument(
                getContentResolver(), parent, Document.MIME_TYPE_DIR, name);
        if (created == null) {
            throw new IOException("cannot create the folder " + name);
        }
        return created;
    }

    private void copy(File from, Uri to) throws IOException {
        try (InputStream in = new FileInputStream(from);
                OutputStream out = getContentResolver().openOutputStream(to, "wt")) {
            if (out == null) {
                throw new IOException("cannot write to the target");
            }
            in.transferTo(out);
        }
    }
}
