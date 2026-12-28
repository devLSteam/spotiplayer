package app.spotidownloader;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.os.Handler;
import android.os.Looper;
import android.os.PowerManager;
import android.util.SizeF;
import android.widget.RemoteViews;

/**
 * The line that is sung, and the next. Without lyrics it shows the title. It has
 * no pictures, as it changes with every line.
 */
public class WidgetLyrics extends HomeWidget {
    private static final float WITH_TITLE = 100;

    private static final WidgetLyrics ONE = new WidgetLyrics();
    private static final Handler handler = new Handler(Looper.getMainLooper());
    /** Set while lines are followed. */
    private static Context following;

    private static final Runnable nextLine = WidgetLyrics::showLine;
    private static final BroadcastReceiver screen = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            showLine();
        }
    };

    /** Shows line after line for as long as it plays and somebody can see it. */
    static void follow(Context context, WidgetData data) {
        boolean follow = data.playing && !data.lyrics.isEmpty() && ONE.isPlaced(context);
        if (follow && following == null) {
            following = context.getApplicationContext();
            IntentFilter changes = new IntentFilter(Intent.ACTION_SCREEN_ON);
            changes.addAction(Intent.ACTION_SCREEN_OFF);
            following.registerReceiver(screen, changes);
        } else if (!follow && following != null) {
            following.unregisterReceiver(screen);
            following = null;
        }
        handler.removeCallbacks(nextLine);
        if (follow) {
            waitForLine(data);
        }
    }

    private static void showLine() {
        handler.removeCallbacks(nextLine);
        if (following == null) {
            return;
        }
        WidgetData data = WidgetData.now(following);
        ONE.refresh(following, data);
        waitForLine(data);
    }

    private static void waitForLine(WidgetData data) {
        int next = data.line() + 1;
        // The screen turning on goes on with it.
        if (next < data.lyrics.size()
                && following.getSystemService(PowerManager.class).isInteractive()) {
            long wait = data.lyrics.get(next).startMs - data.positionMs;
            handler.postDelayed(nextLine, Math.max(wait, 50));
        }
    }

    static boolean isWanted(Context context) {
        return ONE.isPlaced(context);
    }

    @Override
    public void onEnabled(Context context) {
        if (PlaybackService.now() != null) {
            MainActivity.play(context, "lyrics");
        }
    }

    @Override
    String state(WidgetData data) {
        return data.player() + "\n" + (data.lyrics.isEmpty() ? "" : data.line());
    }

    @Override
    SizeF[] sizes() {
        return new SizeF[] {new SizeF(NARROW, 40), new SizeF(NARROW, WITH_TITLE)};
    }

    @Override
    RemoteViews views(Context context, WidgetData data, float width, float height) {
        RemoteViews views = surface(context, R.layout.widget_lyrics, data.tint);
        titles(context, views, data);
        boolean sings = !data.lyrics.isEmpty();
        boolean title = sings && height >= WITH_TITLE;
        visible(views, R.id.widget_line, sings);
        visible(views, R.id.widget_line_next, sings);
        visible(views, R.id.widget_title, title || !sings);
        visible(views, R.id.widget_artist, !sings);
        if (sings) {
            int line = data.line();
            views.setTextViewText(R.id.widget_line, words(data, line));
            views.setTextViewText(R.id.widget_line_next, words(data, line + 1));
            int lines = height >= WITH_TITLE ? 2 : 1;
            views.setInt(R.id.widget_line, "setMaxLines", lines);
        }
        return views;
    }

    private static String words(WidgetData data, int line) {
        if (line >= data.lyrics.size()) {
            return "";
        }
        String words = line < 0 ? "" : data.lyrics.get(line).words;
        return words.trim().isEmpty() ? "♪" : words;
    }
}
