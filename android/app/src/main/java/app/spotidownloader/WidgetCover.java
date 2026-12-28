package app.spotidownloader;

import android.content.Context;
import android.util.SizeF;
import android.widget.RemoteViews;

/** The cover as large as it can be. */
public class WidgetCover extends HomeWidget {
    @Override
    String state(WidgetData data) {
        return data.player();
    }

    @Override
    SizeF[] sizes() {
        return new SizeF[] {
            new SizeF(NARROW, NARROW), new SizeF(MEDIUM, NARROW), new SizeF(LARGE, NARROW),
        };
    }

    @Override
    RemoteViews views(Context context, WidgetData data, float width, float height) {
        RemoteViews views = new RemoteViews(context.getPackageName(), R.layout.widget_cover);
        views.setOnClickPendingIntent(android.R.id.background, open(context, null));
        WidgetArt.fill(context, views, R.id.widget_cover, data.cover, width, height);
        titles(context, views, data);
        playButton(context, views, data);
        skipButtons(context, views, data, width >= LARGE, width >= MEDIUM);
        return views;
    }
}
