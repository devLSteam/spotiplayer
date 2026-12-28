package app.spotidownloader;

import android.content.Context;
import android.content.SharedPreferences;
import android.os.SystemClock;
import android.util.Log;
import java.io.File;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.time.LocalDate;
import java.util.ArrayList;
import java.util.List;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * What the widgets show. It comes from files, so it is also there while the app
 * is not running. Main thread only.
 */
final class WidgetData {
    private static final String STATE = "widget";
    private static final int DAYS = 7;
    /** As many as the largest widget shows. */
    private static final int MOST_RECENT = 12;

    /** A song or a list. */
    static final class Entry {
        String uri;
        String title;
        String subtitle;
        /** A file, or null. */
        String cover;

        @Override
        public String toString() {
            return uri + "\n" + title + "\n" + subtitle + "\n" + cover;
        }
    }

    static final class Line {
        long startMs;
        String words;
    }

    /** Whether there is a player. */
    boolean running;

    boolean playing;
    long positionMs;
    /** Null if nothing was ever played. */
    String title;

    String artist;
    String cover;
    /** Null if it cannot be liked. */
    Boolean liked;

    int tint;
    List<Entry> next = new ArrayList<>();
    List<Line> lyrics = new ArrayList<>();
    /** The last days up to today. */
    long[] minutes = new long[DAYS];

    LocalDate today = LocalDate.now();
    List<Entry> recent = new ArrayList<>();

    private static JSONObject file;
    private static List<Entry> lists;

    /** Keeps what plays for the time after the app. */
    static void keep(Context context, PlaybackService.Now now) {
        state(context)
                .edit()
                .putString("title", now.title)
                .putString("artist", now.artist)
                .putString("cover", now.cover)
                .apply();
    }

    private static SharedPreferences state(Context context) {
        return context.getSharedPreferences(STATE, Context.MODE_PRIVATE);
    }

    /** gui/src/widgets.rs has written its file again. */
    static void fileChanged() {
        file = null;
    }

    static void listsChanged() {
        lists = null;
    }

    static WidgetData now(Context context) {
        WidgetData data = new WidgetData();
        PlaybackService.Now now = PlaybackService.now();
        data.running = now != null;
        if (now != null) {
            data.playing = now.playing;
            data.positionMs = now.positionMs
                    + (now.playing ? SystemClock.elapsedRealtime() - now.since : 0);
        }
        SharedPreferences state = state(context);
        data.title = state.getString("title", null);
        data.artist = state.getString("artist", "");
        data.cover = state.getString("cover", null);
        if (file == null) {
            file = read(context);
        }
        try {
            data.take(file);
        } catch (JSONException e) {
            Log.w("spotidownloader", "cannot show all of the widgets", e);
        }
        if (lists == null) {
            lists = readLists(context);
        }
        data.recent = lists;
        return data;
    }

    private static JSONObject read(Context context) {
        File file = new File(context.getFilesDir(), "widgets.json");
        try {
            return new JSONObject(
                    new String(Files.readAllBytes(file.toPath()), StandardCharsets.UTF_8));
        } catch (IOException | JSONException e) {
            // Nothing was played yet.
            return new JSONObject();
        }
    }

    private void take(JSONObject file) throws JSONException {
        if (file.length() == 0) {
            return;
        }
        liked = file.isNull("liked") ? null : (Boolean) file.getBoolean("liked");
        tint = file.getInt("tint");
        JSONArray songs = file.getJSONArray("next");
        for (int i = 0; i < songs.length(); i++) {
            JSONObject song = songs.getJSONObject(i);
            Entry entry = new Entry();
            entry.title = song.getString("title");
            entry.subtitle = song.getString("artist");
            entry.cover = song.isNull("cover") ? null : song.getString("cover");
            next.add(entry);
        }
        JSONArray days = file.getJSONArray("days");
        for (int i = 0; i < days.length(); i++) {
            JSONArray day = days.getJSONArray(i);
            long ago = today.toEpochDay() - day.getLong(0);
            if (ago >= 0 && ago < DAYS) {
                minutes[DAYS - 1 - (int) ago] = day.getLong(1);
            }
        }
        JSONArray lines = file.getJSONArray("lyrics");
        for (int i = 0; i < lines.length(); i++) {
            Line line = new Line();
            line.startMs = lines.getJSONArray(i).getLong(0);
            line.words = lines.getJSONArray(i).getString(1);
            lyrics.add(line);
        }
    }

    /** The lists that were played last, which the car shows as well. */
    private static List<Entry> readLists(Context context) {
        List<Entry> lists = new ArrayList<>();
        JSONArray sections = PlaybackService.sections(context);
        File covers = new File(context.getFilesDir(), "covers");
        try {
            for (int i = 0; i < sections.length(); i++) {
                JSONObject section = sections.getJSONObject(i);
                if (!"Recent".equals(section.getString("title"))) {
                    continue;
                }
                JSONArray entries = section.getJSONArray("entries");
                for (int j = 0; j < Math.min(entries.length(), MOST_RECENT); j++) {
                    JSONObject entry = entries.getJSONObject(j);
                    Entry list = new Entry();
                    list.uri = entry.getString("uri");
                    list.title = entry.getString("title");
                    list.subtitle = entry.getString("subtitle");
                    list.cover = entry.isNull("cover")
                            ? null
                            : new File(covers, entry.getString("cover")).getPath();
                    lists.add(list);
                }
            }
        } catch (JSONException e) {
            Log.w("spotidownloader", "cannot show the last lists", e);
        }
        return lists;
    }

    /** The line that is sung, or -1 before the first. */
    int line() {
        // A little early, as reading takes its time.
        long position = positionMs + 150;
        int line = -1;
        while (line + 1 < lyrics.size() && lyrics.get(line + 1).startMs <= position) {
            line++;
        }
        return line;
    }

    /** Differs when the player looks different. */
    String player() {
        return title + "\n" + artist + "\n" + cover + "\n" + tint + "\n" + liked + "\n" + playing
                + "\n" + running;
    }
}
