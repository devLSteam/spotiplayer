package app.spotidownloader;

import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.BitmapShader;
import android.graphics.Canvas;
import android.graphics.Matrix;
import android.graphics.Paint;
import android.graphics.Shader;
import android.os.Build;
import android.util.LruCache;
import android.widget.RemoteViews;

/** Pictures for the widgets. Small ones, as launchers do not take big ones. */
final class WidgetArt {
    private static final int MOST_PIXELS = 480;

    /** The same picture is in the views for each size, and in several widgets. */
    private static final LruCache<String, Bitmap> kept = new LruCache<>(4 * 1024 * 1024) {
        @Override
        protected int sizeOf(String name, Bitmap picture) {
            return picture.getByteCount();
        }
    };

    private WidgetArt() {}

    /** A square cover with round corners, {@code size} dp wide. */
    static void cover(Context context, RemoteViews views, int id, String file, int size) {
        float density = context.getResources().getDisplayMetrics().density;
        int pixels = Math.min(Math.round(size * density), MOST_PIXELS);
        float corner = context.getResources().getDimension(R.dimen.widget_cover_radius);
        Bitmap picture = crop(file, pixels, pixels, corner * pixels / (size * density));
        show(views, id, picture, R.drawable.widget_empty);
    }

    /** A cover that fills the widget, which is that large in dp. */
    static void fill(
            Context context, RemoteViews views, int id, String file, float width, float height) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            // The launcher cuts the corners.
            Bitmap picture = crop(file, MOST_PIXELS, MOST_PIXELS, 0);
            show(views, id, picture, R.drawable.widget_background);
            return;
        }
        float density = context.getResources().getDisplayMetrics().density;
        float scale = Math.min(density, MOST_PIXELS / Math.max(width, height));
        float corner = context.getResources().getDimension(R.dimen.widget_radius) / density;
        Bitmap picture = crop(
                file, Math.round(width * scale), Math.round(height * scale), corner * scale);
        show(views, id, picture, R.drawable.widget_background);
    }

    private static void show(RemoteViews views, int id, Bitmap picture, int otherwise) {
        if (picture != null) {
            views.setImageViewBitmap(id, picture);
        } else {
            views.setImageViewResource(id, otherwise);
        }
    }

    /** The middle of the picture, or null if it cannot be read. */
    private static Bitmap crop(String file, int width, int height, float corner) {
        if (file == null || width <= 0 || height <= 0) {
            return null;
        }
        String name = file + " " + width + " " + height + " " + corner;
        Bitmap known = kept.get(name);
        if (known != null) {
            return known;
        }
        BitmapFactory.Options options = new BitmapFactory.Options();
        options.inJustDecodeBounds = true;
        BitmapFactory.decodeFile(file, options);
        int spare = Math.min(options.outWidth / width, options.outHeight / height);
        options.inSampleSize = Math.max(1, Integer.highestOneBit(Math.max(1, spare)));
        options.inJustDecodeBounds = false;
        Bitmap full = BitmapFactory.decodeFile(file, options);
        if (full == null) {
            return null;
        }
        float scale = Math.max((float) width / full.getWidth(), (float) height / full.getHeight());
        Matrix middle = new Matrix();
        middle.setScale(scale, scale);
        middle.postTranslate(
                (width - full.getWidth() * scale) / 2, (height - full.getHeight() * scale) / 2);
        BitmapShader shader =
                new BitmapShader(full, Shader.TileMode.CLAMP, Shader.TileMode.CLAMP);
        shader.setLocalMatrix(middle);
        Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG | Paint.FILTER_BITMAP_FLAG);
        paint.setShader(shader);
        Bitmap picture = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888);
        new Canvas(picture).drawRoundRect(0, 0, width, height, corner, corner, paint);
        kept.put(name, picture);
        return picture;
    }
}
