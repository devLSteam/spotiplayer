package app.spotidownloader;

import android.graphics.Rect;
import android.media.Image;
import android.media.MediaCodec;
import android.media.MediaCodecInfo.CodecCapabilities;
import android.media.MediaExtractor;
import android.media.MediaFormat;
import java.io.IOException;
import java.nio.ByteBuffer;

/**
 * Decodes the short video of a song into small pictures, over and over. Used by
 * one thread only.
 */
public final class Canvas {
    /** Pictures that come sooner after the last one are left out. */
    private static final long GAP_US = 60_000;
    private static final long WAIT_US = 10_000;
    /** So often there may be nothing before it counts as broken. */
    private static final int PATIENCE = 300;

    private final MediaExtractor extractor = new MediaExtractor();
    private final MediaCodec codec;
    private final MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
    private final int width;
    private final int height;
    private final byte[] pixels;
    private byte[] luma = new byte[0];
    private byte[] blue = new byte[0];
    private byte[] red = new byte[0];
    private boolean fed;
    private long last = -GAP_US;

    /** {@code most} is how wide the pictures may be. */
    Canvas(String file, int most) throws IOException {
        MediaCodec codec = null;
        try {
            extractor.setDataSource(file);
            MediaFormat format = null;
            for (int i = 0; i < extractor.getTrackCount() && format == null; i++) {
                MediaFormat track = extractor.getTrackFormat(i);
                if (track.getString(MediaFormat.KEY_MIME).startsWith("video/")) {
                    extractor.selectTrack(i);
                    format = track;
                }
            }
            if (format == null) {
                throw new IOException("no video");
            }
            int fullWidth = format.getInteger(MediaFormat.KEY_WIDTH);
            int fullHeight = format.getInteger(MediaFormat.KEY_HEIGHT);
            width = Math.max(1, Math.min(most, fullWidth));
            height = Math.max(1, (int) ((long) fullHeight * width / fullWidth));
            pixels = new byte[width * height * 3];
            format.setInteger(
                    MediaFormat.KEY_COLOR_FORMAT, CodecCapabilities.COLOR_FormatYUV420Flexible);
            codec = MediaCodec.createDecoderByType(format.getString(MediaFormat.KEY_MIME));
            codec.configure(format, null, null, 0);
            codec.start();
            this.codec = codec;
        } catch (IOException | RuntimeException e) {
            extractor.release();
            if (codec != null) {
                codec.release();
            }
            throw e;
        }
    }

    public int width() {
        return width;
    }

    public int height() {
        return height;
    }

    /** Red, green and blue of what {@link #next} decoded. */
    public byte[] pixels() {
        return pixels;
    }

    /**
     * Decodes the next picture. Returns when it is to be shown in microseconds,
     * which starts again with the video, or -1 if there is none.
     */
    public long next() {
        for (int nothing = 0; nothing < PATIENCE; ) {
            feed();
            int index = codec.dequeueOutputBuffer(info, WAIT_US);
            if (index < 0) {
                nothing++;
                continue;
            }
            boolean over = (info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0;
            boolean wanted = info.size > 0 && info.presentationTimeUs - last >= GAP_US;
            boolean read = false;
            if (wanted) {
                Image image = codec.getOutputImage(index);
                if (image != null) {
                    convert(image);
                    image.close();
                    read = true;
                }
            }
            codec.releaseOutputBuffer(index, false);
            last = read ? info.presentationTimeUs : last;
            if (over) {
                codec.flush();
                extractor.seekTo(0, MediaExtractor.SEEK_TO_CLOSEST_SYNC);
                fed = false;
                last = -GAP_US;
            }
            if (read) {
                return info.presentationTimeUs;
            }
            nothing++;
        }
        return -1;
    }

    public void close() {
        codec.release();
        extractor.release();
    }

    private void feed() {
        while (!fed) {
            int index = codec.dequeueInputBuffer(0);
            if (index < 0) {
                return;
            }
            int size = extractor.readSampleData(codec.getInputBuffer(index), 0);
            if (size < 0) {
                codec.queueInputBuffer(index, 0, 0, 0, MediaCodec.BUFFER_FLAG_END_OF_STREAM);
                fed = true;
            } else {
                codec.queueInputBuffer(index, 0, size, extractor.getSampleTime(), 0);
                extractor.advance();
            }
        }
    }

    /** Takes a row out of a plane, whose last one may be shorter. */
    private static byte[] row(Image.Plane plane, int row, byte[] into) {
        ByteBuffer buffer = plane.getBuffer();
        int stride = plane.getRowStride();
        if (into.length < stride) {
            into = new byte[stride];
        }
        buffer.position(row * stride);
        buffer.get(into, 0, Math.min(stride, buffer.remaining()));
        return into;
    }

    /** Scales it down and turns it into red, green and blue. */
    private void convert(Image image) {
        Rect crop = image.getCropRect();
        Image.Plane[] planes = image.getPlanes();
        int lumaStep = planes[0].getPixelStride();
        int chromaStep = planes[1].getPixelStride();
        int at = 0;
        for (int y = 0; y < height; y++) {
            int fromY = crop.top + y * crop.height() / height;
            luma = row(planes[0], fromY, luma);
            blue = row(planes[1], fromY / 2, blue);
            red = row(planes[2], fromY / 2, red);
            for (int x = 0; x < width; x++) {
                int fromX = crop.left + x * crop.width() / width;
                int chroma = fromX / 2 * chromaStep;
                // As in BT.709, in 1024ths.
                int l = 1192 * ((luma[fromX * lumaStep] & 255) - 16);
                int u = (blue[chroma] & 255) - 128;
                int v = (red[chroma] & 255) - 128;
                pixels[at++] = clamp(l + 1836 * v);
                pixels[at++] = clamp(l - 218 * u - 546 * v);
                pixels[at++] = clamp(l + 2163 * u);
            }
        }
    }

    private static byte clamp(int value) {
        return (byte) Math.max(0, Math.min(255, value >> 10));
    }
}
