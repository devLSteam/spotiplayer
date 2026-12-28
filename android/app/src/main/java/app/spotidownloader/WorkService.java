package app.spotidownloader;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.IBinder;

/** Keeps the app alive in the background while it signs in or downloads. */
public class WorkService extends Service {
    static final String EXTRA_TEXT = "text";
    private static final String CHANNEL = "downloads";
    private static final String FINISHED_CHANNEL = "finished";
    private static final int NOTIFICATION = 1;
    private static final int FINISHED_NOTIFICATION = 2;

    static Notification notification(Context context, String text) {
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        manager.createNotificationChannel(new NotificationChannel(
                CHANNEL,
                context.getString(R.string.channel_name),
                NotificationManager.IMPORTANCE_LOW));
        return new Notification.Builder(context, CHANNEL)
                .setSmallIcon(R.drawable.notification)
                .setContentTitle(context.getString(R.string.app_name))
                .setContentText(text)
                .setContentIntent(open(context))
                .setOnlyAlertOnce(true)
                .setOngoing(true)
                .build();
    }

    static void update(Context context, String text) {
        context.getSystemService(NotificationManager.class)
                .notify(NOTIFICATION, notification(context, text));
    }

    /** A notification of its own, which stays until the user has seen it. */
    static void notifyUser(Context context, String text) {
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        manager.createNotificationChannel(new NotificationChannel(
                FINISHED_CHANNEL,
                context.getString(R.string.finished_channel_name),
                NotificationManager.IMPORTANCE_DEFAULT));
        manager.notify(
                FINISHED_NOTIFICATION,
                new Notification.Builder(context, FINISHED_CHANNEL)
                        .setSmallIcon(R.drawable.notification)
                        .setContentTitle(context.getString(R.string.app_name))
                        .setContentText(text)
                        .setContentIntent(open(context))
                        .setAutoCancel(true)
                        .build());
    }

    private static PendingIntent open(Context context) {
        return PendingIntent.getActivity(
                context,
                0,
                new Intent(context, MainActivity.class),
                PendingIntent.FLAG_IMMUTABLE);
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        String text = intent == null ? "" : intent.getStringExtra(EXTRA_TEXT);
        startForeground(
                NOTIFICATION,
                notification(this, text),
                ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC);
        // Without the activity there is nothing to continue.
        return START_NOT_STICKY;
    }

    /** Android 15 ends such services after six hours a day. */
    @Override
    public void onTimeout(int startId, int fgsType) {
        stopSelf();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
