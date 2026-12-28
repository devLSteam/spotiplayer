package app.spotidownloader;

import android.content.Context;
import android.util.SizeF;
import android.widget.RemoteViews;

/** Ways into the app. Only their number differs, never what they show. */
public class WidgetActions extends HomeWidget {
    private static final float WITH_NAMES = 200;

    @Override
    String state(WidgetData data) {
        return "";
    }

    @Override
    SizeF[] sizes() {
        return new SizeF[] {new SizeF(110, 40), new SizeF(WITH_NAMES, 40), new SizeF(WITH_NAMES, 60)};
    }

    @Override
    RemoteViews views(Context context, WidgetData data, float width, float height) {
        RemoteViews views = surface(context, R.layout.widget_actions, 0);
        int[] buttons = {
            R.id.widget_search, R.id.widget_shuffle, R.id.widget_jam, R.id.widget_library,
        };
        int[] names = {
            R.id.widget_search_name,
            R.id.widget_shuffle_name,
            R.id.widget_jam_name,
            R.id.widget_library_name,
        };
        String[] wanted = {"page:search", "shuffle:liked", "page:jam", "page:library"};
        for (int i = 0; i < buttons.length; i++) {
            views.setOnClickPendingIntent(buttons[i], open(context, wanted[i]));
            visible(views, names[i], width >= WITH_NAMES && height >= 60);
        }
        return views;
    }
}
