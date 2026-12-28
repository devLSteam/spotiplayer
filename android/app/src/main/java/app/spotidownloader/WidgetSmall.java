package app.spotidownloader;

import android.content.Context;
import android.util.SizeF;
import android.widget.RemoteViews;

/** A button on the cover, with the title if there is space beside it. */
public class WidgetSmall extends HomeWidget {
    private static final float WITH_TITLE = 130;

    @Override
    String state(WidgetData data) {
        return data.player();
    }

    @Override
    SizeF[] sizes() {
        return new SizeF[] {new SizeF(40, 40), new SizeF(WITH_TITLE, 40)};
    }

    @Override
    RemoteViews views(Context context, WidgetData data, float width, float height) {
        RemoteViews views = new RemoteViews(context.getPackageName(), R.layout.widget_small);
        boolean title = width >= WITH_TITLE;
        // All of it is the button if there is nothing else.
        views.setOnClickPendingIntent(
                android.R.id.background, title ? open(context, null) : toggle(context, data));
        WidgetArt.fill(context, views, R.id.widget_cover, data.cover, width, height);
        visible(views, R.id.widget_titles, title);
        titles(context, views, data);
        playButton(context, views, data);
        return views;
    }
}
