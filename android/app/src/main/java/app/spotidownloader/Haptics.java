package app.spotidownloader;

import android.app.Activity;
import android.media.AudioAttributes;
import android.os.Build;
import android.os.VibrationAttributes;
import android.os.VibrationEffect;
import android.os.VibrationEffect.Composition;
import android.os.Vibrator;

/**
 * What the app feels like. Phones with a good motor get small compositions,
 * others the effects every phone has. Both follow the system's setting for
 * touch feedback.
 */
final class Haptics {
    /** How strong light, medium and strong are. */
    private static final float[] STRENGTHS = {0.6f, 1f, 1.6f};

    private Haptics() {}

    /** Puts a composition together from what the motor can do. */
    private static final class Made {
        final Composition composition = VibrationEffect.startComposition();
        private final Vibrator vibrator;
        private final float strength;

        Made(Vibrator vibrator, float strength) {
            this.vibrator = vibrator;
            this.strength = strength;
        }

        void add(int primitive, float scale, int delay) {
            if (!vibrator.areAllPrimitivesSupported(primitive)) {
                boolean soft = primitive == Composition.PRIMITIVE_LOW_TICK;
                primitive = soft ? Composition.PRIMITIVE_TICK : Composition.PRIMITIVE_CLICK;
                scale *= soft ? 0.6f : 0.9f;
            }
            composition.addPrimitive(primitive, Math.min(1f, scale * strength), delay);
        }
    }

    /**
     * Plays one of the feels in gui/ui/look.slint, like "Play 1" with how strong
     * it is. Only on the UI thread.
     */
    static void play(Activity activity, String wanted) {
        Vibrator vibrator = activity.getSystemService(Vibrator.class);
        if (vibrator == null || !vibrator.hasVibrator()) {
            return;
        }
        String[] parts = wanted.split(" ");
        String feel = parts[0];
        int strength = Integer.parseInt(parts[1]);
        VibrationEffect effect;
        if (Build.VERSION.SDK_INT >= 31
                && vibrator.areAllPrimitivesSupported(
                        Composition.PRIMITIVE_CLICK, Composition.PRIMITIVE_TICK)) {
            effect = compose(vibrator, feel, STRENGTHS[strength]);
        } else {
            effect = VibrationEffect.createPredefined(usual(feel, strength));
        }
        start(vibrator, effect, false);
    }

    /** A beat of the music, `strength` is from 0 to 1. */
    static void beat(Activity activity, float strength) {
        Vibrator vibrator = activity.getSystemService(Vibrator.class);
        if (vibrator == null || !vibrator.hasVibrator()) {
            return;
        }
        float scale = 0.35f + 0.65f * Math.max(0f, Math.min(1f, strength));
        VibrationEffect effect;
        if (Build.VERSION.SDK_INT >= 31
                && vibrator.areAllPrimitivesSupported(Composition.PRIMITIVE_THUD)) {
            effect =
                    VibrationEffect.startComposition()
                            .addPrimitive(Composition.PRIMITIVE_THUD, scale)
                            .compose();
        } else if (vibrator.hasAmplitudeControl()) {
            effect = VibrationEffect.createOneShot(28, Math.round(255 * scale));
        } else {
            effect = VibrationEffect.createOneShot(Math.round(12 + 18 * scale), -1);
        }
        start(vibrator, effect, true);
    }

    private static void start(Vibrator vibrator, VibrationEffect effect, boolean music) {
        if (Build.VERSION.SDK_INT >= 33) {
            int usage =
                    music ? VibrationAttributes.USAGE_MEDIA : VibrationAttributes.USAGE_TOUCH;
            vibrator.vibrate(effect, VibrationAttributes.createForUsage(usage));
        } else {
            vibrator.vibrate(
                    effect,
                    new AudioAttributes.Builder()
                            .setUsage(
                                    music
                                            ? AudioAttributes.USAGE_MEDIA
                                            : AudioAttributes.USAGE_ASSISTANCE_SONIFICATION)
                            .build());
        }
    }

    private static VibrationEffect compose(Vibrator vibrator, String feel, float strength) {
        Made made = new Made(vibrator, strength);
        switch (feel) {
            case "Play":
                // Comes up and lands.
                made.add(Composition.PRIMITIVE_LOW_TICK, 0.4f, 0);
                made.add(Composition.PRIMITIVE_CLICK, 0.9f, 35);
                break;
            case "Pause":
                made.add(Composition.PRIMITIVE_CLICK, 0.55f, 0);
                made.add(Composition.PRIMITIVE_LOW_TICK, 0.3f, 35);
                break;
            case "Next":
                made.add(Composition.PRIMITIVE_TICK, 0.4f, 0);
                made.add(Composition.PRIMITIVE_CLICK, 0.6f, 25);
                break;
            case "Previous":
                made.add(Composition.PRIMITIVE_CLICK, 0.6f, 0);
                made.add(Composition.PRIMITIVE_TICK, 0.4f, 25);
                break;
            case "Like":
                // A heartbeat.
                made.add(Composition.PRIMITIVE_CLICK, 0.5f, 0);
                made.add(Composition.PRIMITIVE_CLICK, 1f, 90);
                break;
            case "Unlike":
                made.add(Composition.PRIMITIVE_LOW_TICK, 0.7f, 0);
                break;
            case "On":
                made.add(Composition.PRIMITIVE_TICK, 0.5f, 0);
                made.add(Composition.PRIMITIVE_CLICK, 0.7f, 30);
                break;
            case "Off":
                made.add(Composition.PRIMITIVE_TICK, 0.6f, 0);
                made.add(Composition.PRIMITIVE_LOW_TICK, 0.4f, 30);
                break;
            case "Hold":
                made.add(Composition.PRIMITIVE_QUICK_RISE, 0.35f, 0);
                made.add(Composition.PRIMITIVE_CLICK, 0.8f, 0);
                break;
            case "Step":
                made.add(Composition.PRIMITIVE_LOW_TICK, 0.45f, 0);
                break;
            case "Drop":
                made.add(Composition.PRIMITIVE_THUD, 0.35f, 0);
                break;
            case "Done":
                made.add(Composition.PRIMITIVE_TICK, 0.5f, 0);
                made.add(Composition.PRIMITIVE_CLICK, 0.8f, 70);
                break;
            case "Fail":
                // Knocks twice, dull.
                made.add(Composition.PRIMITIVE_LOW_TICK, 1f, 0);
                made.add(Composition.PRIMITIVE_THUD, 0.6f, 60);
                break;
            case "Row":
                made.add(Composition.PRIMITIVE_LOW_TICK, 0.3f, 0);
                break;
            case "Edge":
                made.add(Composition.PRIMITIVE_CLICK, 0.45f, 0);
                made.add(Composition.PRIMITIVE_LOW_TICK, 0.35f, 30);
                break;
            default:
                made.add(Composition.PRIMITIVE_TICK, 0.6f, 0);
                break;
        }
        return made.composition.compose();
    }

    /** The closest effect that every phone has. */
    private static int usual(String feel, int strength) {
        int level;
        switch (feel) {
            case "Row":
            case "Step":
            case "Off":
            case "Tick":
                level = 0;
                break;
            case "Like":
            case "Done":
            case "Fail":
                return VibrationEffect.EFFECT_DOUBLE_CLICK;
            case "Hold":
            case "Play":
                level = 2;
                break;
            default:
                level = 1;
                break;
        }
        // Rows stay soft, however strong the rest is.
        level = feel.equals("Row") ? 0 : level + strength - 1;
        if (level <= 0) {
            return VibrationEffect.EFFECT_TICK;
        }
        return level == 1 ? VibrationEffect.EFFECT_CLICK : VibrationEffect.EFFECT_HEAVY_CLICK;
    }
}
