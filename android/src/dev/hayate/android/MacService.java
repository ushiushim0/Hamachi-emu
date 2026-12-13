package dev.hayate.android;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.Build;
import android.os.IBinder;

/**
 * Keeps a running Mac's process (":vm") in the foreground while its window is not: without it,
 * Android counts the process as cached once another app is in front and its low-memory killer ends
 * it first (the guest's RAM makes it the largest), so the Mac dies mid-session.
 */
public final class MacService extends Service {
    private static final String CHANNEL = "mac";

    /** Starts the service for the Mac named {@code name} (from the Mac's activity, in the foreground). */
    static void start(android.content.Context c, String name) {
        try {
            c.startForegroundService(new Intent(c, MacService.class).putExtra("name", name));
        } catch (RuntimeException e) {
            android.util.Log.w("hayate", "foreground service not started: " + e);
        }
    }

    /** Starts the service while NewMacActivity installs macOS on the Mac named {@code name}. */
    static void startInstall(android.content.Context c, String name) {
        try {
            c.startForegroundService(new Intent(c, MacService.class).putExtra("name", name).putExtra("install", true));
        } catch (RuntimeException e) {
            android.util.Log.w("hayate", "foreground service not started: " + e);
        }
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        NotificationManager nm = getSystemService(NotificationManager.class);
        nm.createNotificationChannel(new NotificationChannel(CHANNEL, getString(R.string.service_channel_name), NotificationManager.IMPORTANCE_LOW));
        String name = intent != null ? intent.getStringExtra("name") : null;
        boolean install = intent != null && intent.getBooleanExtra("install", false);
        PendingIntent open = PendingIntent.getActivity(this, 0,
            new Intent(this, install ? NewMacActivity.class : MainActivity.class).addFlags(Intent.FLAG_ACTIVITY_REORDER_TO_FRONT),
            PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        Notification n = new Notification.Builder(this, CHANNEL)
            .setSmallIcon(install ? R.drawable.ic_download : R.drawable.ic_notif_mac)
            .setContentTitle(getString(install ? R.string.service_installing_title : R.string.service_running_title, name != null ? name : "Mac"))
            .setContentIntent(open)
            .setOngoing(true)
            .build();
        try {
            if (Build.VERSION.SDK_INT >= 34) {
                startForeground(1, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE);
            } else {
                startForeground(1, n);
            }
        } catch (RuntimeException e) {
            android.util.Log.w("hayate", "startForeground: " + e);
            stopSelf();
        }
        return START_NOT_STICKY;
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
