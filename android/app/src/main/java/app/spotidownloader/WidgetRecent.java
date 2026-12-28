package app.spotidownloader;

import android.content.Context;
import android.util.SizeF;
import android.widget.RemoteViews;

/** The lists that were played last. A tap opens and plays them. */
public class WidgetRecent extends HomeWidget {
    private static final int PADDING = 16;
    private static final int TILE = 56;
    private static final int[] WIDTHS = {110, 230, 380};
    private static final int MOST_ROWS = 4;

    @Override
    String state(WidgetData data) {
        return data.recent.toString();
    }

    @Override
    SizeF[] sizes() {
        SizeF[] sizes = new SizeF[WIDTHS.length * MOST_ROWS];
        for (int i = 0; i < sizes.length; i++) {
            int rows = i / WIDTHS.length + 1;
            sizes[i] = new SizeF(WIDTHS[i % WIDTHS.length], PADDING + rows * TILE - 8);
        }
        return sizes;
    }

    @Override
    RemoteViews views(Context context, WidgetData data, float width, float height) {
        RemoteViews views = surface(context, R.layout.widget_recent, 0);
        int columns = 0;
        for (int from : WIDTHS) {
            columns += width >= from ? 1 : 0;
        }
        columns = Math.max(1, columns);
        int rows = Math.max(1, (int) (height - PADDING + 8) / TILE);
        rows = Math.min(rows, MOST_ROWS);
        visible(views, R.id.widget_empty, data.recent.isEmpty());
        views.removeAllViews(R.id.widget_rows);
        for (int row = 0; row < rows && row * columns < data.recent.size(); row++) {
            RemoteViews tiles = new RemoteViews(context.getPackageName(), R.layout.widget_tiles);
            tiles.removeAllViews(R.id.widget_tiles);
            for (int i = row * columns; i < (row + 1) * columns; i++) {
                tiles.addView(R.id.widget_tiles, tile(context, data, i));
            }
            views.addView(R.id.widget_rows, tiles);
        }
        return views;
    }

    private static RemoteViews tile(Context context, WidgetData data, int index) {
        RemoteViews tile = new RemoteViews(context.getPackageName(), R.layout.widget_tile);
        if (index >= data.recent.size()) {
            // Keeps the others as wide as they are.
            tile.setViewVisibility(R.id.widget_tile, android.view.View.INVISIBLE);
            return tile;
        }
        WidgetData.Entry list = data.recent.get(index);
        tile.setTextViewText(R.id.widget_tile_title, list.title);
        WidgetArt.cover(context, tile, R.id.widget_tile_cover, list.cover, 48);
        tile.setOnClickPendingIntent(R.id.widget_tile, open(context, "open:" + list.uri));
        return tile;
    }
}
