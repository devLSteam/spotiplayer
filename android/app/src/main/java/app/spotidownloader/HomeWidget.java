package app.spotidownloader;

import android.app.PendingIntent;
import android.appwidget.AppWidgetManager;
import android.appwidget.AppWidgetProvider;
import android.content.ActivityNotFoundException;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.os.Build;
import android.os.Bundle;
import android.util.SizeF;
import android.view.View;
import android.widget.RemoteViews;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.Map;

/**
 * What all widgets have in common. They are only drawn anew when something they
 * show has changed. While the app is not running, they keep what was there last,
 * and their buttons open the app. Main thread only.
 */
abstract class HomeWidget extends AppWidgetProvider {
    private static final String COMMAND = "app.spotidownloader.WIDGET";
    private static final String EXTRA_COMMAND = "command";
    private static final String EXTRA_VALUE = "value";
    /** Opens the app, which then does what the extra says. */
    static final String ACTION_WANTED = "app.spotidownloader.WANTED";
    static final String EXTRA_WANTED = "wanted";
    /** Not a command of the player, but something for the app. */
    private static final int WANTED = -1;

    private static final HomeWidget[] ALL = {
        new Widget(),
        new WidgetSmall(),
        new WidgetCover(),
        new WidgetQueue(),
        new WidgetRecent(),
        new WidgetListening(),
        new WidgetActions(),
        new WidgetLyrics(),
    };

    /** What each of them shows. */
    private static final Map<Class<?>, String> shown = new HashMap<>();

    /** Differs when the widget has to look different. */
    abstract String state(WidgetData data);

    /** From which sizes on, in dp, it looks different. */
    abstract SizeF[] sizes();

    abstract RemoteViews views(Context context, WidgetData data, float width, float height);

    /** Shows what is new in all widgets that are on the home screen. */
    static void refresh(Context context) {
        WidgetData data = WidgetData.now(context);
        for (HomeWidget widget : ALL) {
            widget.refresh(context, data);
        }
        WidgetLyrics.follow(context, data);
    }

    final void refresh(Context context, WidgetData data) {
        String state = state(data);
        if (state.equals(shown.get(getClass()))) {
            return;
        }
        AppWidgetManager widgets = AppWidgetManager.getInstance(context);
        int[] ids = ids(context, widgets);
        if (ids.length > 0) {
            shown.put(getClass(), state);
            show(context, widgets, ids, data);
        }
    }

    private int[] ids(Context context, AppWidgetManager widgets) {
        // Not every device has widgets.
        return widgets == null
                ? new int[0]
                : widgets.getAppWidgetIds(new ComponentName(context, getClass()));
    }

    final boolean isPlaced(Context context) {
        return ids(context, AppWidgetManager.getInstance(context)).length > 0;
    }

    private void show(Context context, AppWidgetManager widgets, int[] ids, WidgetData data) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            // The launcher takes the one that fits.
            Map<SizeF, RemoteViews> views = new LinkedHashMap<>();
            for (SizeF size : sizes()) {
                views.put(size, views(context, data, size.getWidth(), size.getHeight()));
            }
            widgets.updateAppWidget(ids, new RemoteViews(views));
            return;
        }
        SizeF smallest = sizes()[0];
        for (int id : ids) {
            Bundle options = widgets.getAppWidgetOptions(id);
            // As it is while the phone is upright.
            float width = options.getInt(AppWidgetManager.OPTION_APPWIDGET_MIN_WIDTH);
            float height = options.getInt(AppWidgetManager.OPTION_APPWIDGET_MAX_HEIGHT);
            widgets.updateAppWidget(
                    id,
                    views(
                            context,
                            data,
                            width > 0 ? width : smallest.getWidth(),
                            height > 0 ? height : smallest.getHeight()));
        }
    }

    @Override
    public final void onUpdate(Context context, AppWidgetManager widgets, int[] ids) {
        WidgetData data = WidgetData.now(context);
        show(context, widgets, ids, data);
        WidgetLyrics.follow(context, data);
    }

    @Override
    public final void onAppWidgetOptionsChanged(
            Context context, AppWidgetManager widgets, int id, Bundle options) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) {
            show(context, widgets, new int[] {id}, WidgetData.now(context));
        }
    }

    @Override
    public void onReceive(Context context, Intent intent) {
        if (!COMMAND.equals(intent.getAction())) {
            super.onReceive(context, intent);
            return;
        }
        int command = intent.getIntExtra(EXTRA_COMMAND, WANTED);
        if (PlaybackService.now() != null) {
            // The app runs, so the player is there.
            if (command == WANTED) {
                MainActivity.play(context, intent.getStringExtra(EXTRA_WANTED));
            } else {
                MainActivity.playerCommand(command, intent.getLongExtra(EXTRA_VALUE, 0));
            }
            return;
        }
        // The system ended the app, and the buttons are still the old ones.
        shown.clear();
        refresh(context);
        try {
            context.startActivity(wanting(
                            context, command == PlaybackService.PLAY ? "" : null)
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
        } catch (ActivityNotFoundException | SecurityException e) {
            // The next tap opens it.
        }
    }

    // What taps do.

    /** Not in MainActivity, which would load the whole app for it. */
    private static Intent wanting(Context context, String what) {
        Intent intent = new Intent(context, MainActivity.class);
        // Otherwise all of them would be the same to the system.
        return what == null
                ? intent
                : intent.setAction(ACTION_WANTED).setIdentifier(what).putExtra(EXTRA_WANTED, what);
    }

    /** Opens the app, which then does {@code what}, see gui/src/widgets.rs. */
    static PendingIntent open(Context context, String what) {
        return PendingIntent.getActivity(
                context,
                0,
                wanting(context, what),
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
    }

    /** Tells the player, or opens the app if there is none. */
    static PendingIntent command(
            Context context, WidgetData data, int command, long value, String otherwise) {
        if (!data.running) {
            return open(context, otherwise);
        }
        return broadcast(
                context,
                command + ":" + value,
                new Intent().putExtra(EXTRA_COMMAND, command).putExtra(EXTRA_VALUE, value));
    }

    private static PendingIntent broadcast(Context context, String name, Intent extras) {
        Intent intent = new Intent(context, Widget.class)
                .setAction(COMMAND)
                .setIdentifier(name)
                .putExtras(extras);
        return PendingIntent.getBroadcast(
                context,
                0,
                intent,
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
    }

    // What several of them show.

    /** With the color of the cover, and a tap opens the app. */
    static RemoteViews surface(Context context, int layout, int tint) {
        RemoteViews views = new RemoteViews(context.getPackageName(), layout);
        views.setOnClickPendingIntent(android.R.id.background, open(context, null));
        views.setViewVisibility(R.id.widget_tint, tint == 0 ? View.INVISIBLE : View.VISIBLE);
        if (tint != 0) {
            views.setInt(R.id.widget_tint, "setColorFilter", 0xFF000000 | tint);
        }
        return views;
    }

    static void visible(RemoteViews views, int id, boolean on) {
        views.setViewVisibility(id, on ? View.VISIBLE : View.GONE);
    }

    static void titles(Context context, RemoteViews views, WidgetData data) {
        boolean known = data.title != null;
        views.setTextViewText(
                R.id.widget_title, known ? data.title : context.getString(R.string.app_name));
        views.setTextViewText(
                R.id.widget_artist, known ? data.artist : context.getString(R.string.widget_idle));
    }

    static void playButton(Context context, RemoteViews views, WidgetData data) {
        views.setImageViewResource(
                R.id.widget_play, data.playing ? R.drawable.widget_pause : R.drawable.widget_play);
        views.setContentDescription(
                R.id.widget_play, context.getString(data.playing ? R.string.pause : R.string.play));
        views.setOnClickPendingIntent(R.id.widget_play, toggle(context, data));
    }

    static PendingIntent toggle(Context context, WidgetData data) {
        int command = data.playing ? PlaybackService.PAUSE : PlaybackService.PLAY;
        return command(context, data, command, 0, "");
    }

    static void skipButtons(
            Context context, RemoteViews views, WidgetData data, boolean previous, boolean next) {
        visible(views, R.id.widget_previous, previous);
        visible(views, R.id.widget_next, next);
        views.setOnClickPendingIntent(
                R.id.widget_previous,
                command(context, data, PlaybackService.PREVIOUS, 0, null));
        views.setOnClickPendingIntent(
                R.id.widget_next, command(context, data, PlaybackService.NEXT, 0, null));
    }

    /** All of widget_player.xml, with as many buttons as there is space for. */
    static void player(Context context, RemoteViews views, WidgetData data, float width) {
        titles(context, views, data);
        WidgetArt.cover(context, views, R.id.widget_cover, data.cover, 48);
        playButton(context, views, data);
        skipButtons(context, views, data, width >= LARGE, width >= MEDIUM);
        visible(views, R.id.widget_like, width >= WIDE && data.liked != null);
        boolean liked = Boolean.TRUE.equals(data.liked);
        views.setImageViewResource(
                R.id.widget_like, liked ? R.drawable.widget_liked : R.drawable.widget_like);
        views.setContentDescription(
                R.id.widget_like, context.getString(liked ? R.string.unlike : R.string.like));
        views.setOnClickPendingIntent(
                R.id.widget_like,
                data.running
                        ? broadcast(context, "like", new Intent().putExtra(EXTRA_WANTED, "like"))
                        : open(context, null));
    }

    /** Widths that have space for one more button. */
    static final float NARROW = 110;

    static final float MEDIUM = 210;
    static final float LARGE = 260;
    static final float WIDE = 310;
}
