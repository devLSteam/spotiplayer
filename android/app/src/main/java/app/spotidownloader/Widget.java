package app.spotidownloader;

import android.content.Context;
import android.util.SizeF;
import android.widget.RemoteViews;

/** What is playing, in one row. */
public class Widget extends HomeWidget {
    @Override
    String state(WidgetData data) {
        return data.player();
    }

    @Override
    SizeF[] sizes() {
        return new SizeF[] {
            new SizeF(NARROW, 40), new SizeF(MEDIUM, 40), new SizeF(LARGE, 40), new SizeF(WIDE, 40),
        };
    }

    @Override
    RemoteViews views(Context context, WidgetData data, float width, float height) {
        RemoteViews views = surface(context, R.layout.widget, data.tint);
        player(context, views, data, width);
        return views;
    }
}
