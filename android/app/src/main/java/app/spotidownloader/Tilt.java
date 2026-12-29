package app.spotidownloader;

import android.app.Activity;
import android.hardware.Sensor;
import android.hardware.SensorEvent;
import android.hardware.SensorEventListener;
import android.hardware.SensorManager;
import android.view.Surface;
import android.view.WindowManager;

/** How far the phone is tilted to the side, for the filter of the DJ desk. */
final class Tilt implements SensorEventListener {
    /** So far it has to be tilted for all of it: 45 degrees. */
    private static final float MOST = 0.7f;

    private final Activity activity;
    private final SensorManager sensors;

    Tilt(Activity activity) {
        this.activity = activity;
        sensors = activity.getSystemService(SensorManager.class);
    }

    void set(boolean on) {
        sensors.unregisterListener(this);
        if (!on) {
            activity.getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            return;
        }
        Sensor sensor = sensors.getDefaultSensor(Sensor.TYPE_GRAVITY);
        if (sensor == null) {
            sensor = sensors.getDefaultSensor(Sensor.TYPE_ACCELEROMETER);
        }
        if (sensor != null) {
            sensors.registerListener(this, sensor, SensorManager.SENSOR_DELAY_GAME);
        }
        // Nobody touches it meanwhile.
        activity.getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
    }

    @Override
    @SuppressWarnings("deprecation")
    public void onSensorChanged(SensorEvent event) {
        float x = event.values[0];
        float y = event.values[1];
        float z = event.values[2];
        float all = (float) Math.sqrt(x * x + y * y + z * z);
        if (all < 1) {
            return;
        }
        float side;
        switch (activity.getWindowManager().getDefaultDisplay().getRotation()) {
            case Surface.ROTATION_90:
                side = -y;
                break;
            case Surface.ROTATION_180:
                side = -x;
                break;
            case Surface.ROTATION_270:
                side = y;
                break;
            default:
                side = x;
        }
        // The sensor points up, which is to the left when the right is lower.
        MainActivity.tilted(Math.max(-1, Math.min(1, -side / all / MOST)));
    }

    @Override
    public void onAccuracyChanged(Sensor sensor, int accuracy) {}
}
