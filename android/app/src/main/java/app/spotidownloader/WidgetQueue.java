package app.spotidownloader;

import android.content.Context;
import android.util.SizeF;
import android.widget.RemoteViews;

/** What is playing, and below it the next songs. */
public class WidgetQueue extends HomeWidget {
    private static final int PLAYER = 72;
    private static final int ROW = 48;
    private static final int MOST = 6;

    @Override
    String state(WidgetData data) {
        return data.player() + "\n" + data.next;
    }

    @Override
    SizeF[] sizes() {
        SizeF[] sizes = new SizeF[2 * MOST];
        for (int i = 0; i < MOST; i++) {
            float height = PLAYER + (i + 1) * ROW;
            sizes[2 * i] = new SizeF(MEDIUM, height);
            sizes[2 * i + 1] = new SizeF(WIDE, height);
        }
        return sizes;
    }

    @Override
    RemoteViews views(Context context, WidgetData data, float width, float height) {
        RemoteViews views = surface(context, R.layout.widget_queue, data.tint);
        player(context, views, data, width);
        views.removeAllViews(R.id.widget_rows);
        int rows = Math.min(data.next.size(), Math.max(1, (int) (height - PLAYER) / ROW));
        for (int i = 0; i < rows; i++) {
            WidgetData.Entry song = data.next.get(i);
            RemoteViews row = new RemoteViews(context.getPackageName(), R.layout.widget_row);
            row.setTextViewText(R.id.widget_row_title, song.title);
            row.setTextViewText(R.id.widget_row_artist, song.subtitle);
            WidgetArt.cover(context, row, R.id.widget_row_cover, song.cover, 36);
            row.setOnClickPendingIntent(
                    R.id.widget_row,
                    command(context, data, PlaybackService.JUMP, i, "jump:" + i));
            views.addView(R.id.widget_rows, row);
        }
        return views;
    }
}
