package app.spotidownloader;

import android.content.Context;
import android.util.SizeF;
import android.widget.RemoteViews;
import java.time.format.TextStyle;
import java.util.Arrays;
import java.util.Locale;

/** How long there was music on the last days. */
public class WidgetListening extends HomeWidget {
    /** Levels of the drawables, which are as high as that. */
    private static final int HIGHEST = 10000;

    private static final int LOWEST = 500;

    @Override
    String state(WidgetData data) {
        return data.today + Arrays.toString(data.minutes);
    }

    @Override
    SizeF[] sizes() {
        return new SizeF[] {new SizeF(NARROW, NARROW)};
    }

    @Override
    RemoteViews views(Context context, WidgetData data, float width, float height) {
        RemoteViews views = surface(context, R.layout.widget_listening, 0);
        views.setOnClickPendingIntent(android.R.id.background, open(context, "page:listening"));
        long all = Arrays.stream(data.minutes).sum();
        String time = all < 60
                ? context.getString(R.string.widget_minutes, all)
                : context.getString(R.string.widget_hours, all / 60, all % 60);
        views.setTextViewText(R.id.widget_time, time);
        long most = Math.max(1, Arrays.stream(data.minutes).max().orElse(0));
        views.removeAllViews(R.id.widget_bars);
        for (int i = 0; i < data.minutes.length; i++) {
            int ago = data.minutes.length - 1 - i;
            RemoteViews day = new RemoteViews(context.getPackageName(), R.layout.widget_day);
            day.setImageViewResource(
                    R.id.widget_bar, ago == 0 ? R.drawable.widget_bar_today : R.drawable.widget_bar);
            // Days without music still have a place.
            int level = (int) Math.max(LOWEST, HIGHEST * data.minutes[i] / most);
            day.setInt(R.id.widget_bar, "setImageLevel", level);
            String name = data.today
                    .minusDays(ago)
                    .getDayOfWeek()
                    .getDisplayName(TextStyle.NARROW, Locale.ENGLISH);
            day.setTextViewText(R.id.widget_day_name, name);
            views.addView(R.id.widget_bars, day);
        }
        return views;
    }
}
