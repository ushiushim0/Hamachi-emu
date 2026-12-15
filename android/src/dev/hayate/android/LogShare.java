package dev.hayate.android;

import android.app.Activity;
import android.app.ActivityManager;
import android.content.ClipData;
import android.content.Context;
import android.content.Intent;
import android.net.Uri;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.widget.Toast;

import java.io.File;
import java.io.FileOutputStream;
import java.io.RandomAccessFile;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;

/** Shares the logs (the last install's, the last Mac run's) with an app the user picks: copies them, with a
 *  short report of the phone, to LogProvider's folder off the UI thread, then opens the share sheet. Runs only
 *  when asked, never while a Mac runs its blocks. */
final class LogShare {
    /** Each log's last part (a restore's verbose kernel log runs to many MB). */
    private static final long MAX_BYTES = 8L << 20;

    private LogShare() {}

    /** The logs there are, newest names first: install.log, hayate-err.log, hayate-serial.log. */
    static void share(Activity a, String... names) {
        Context app = a.getApplicationContext();
        Handler main = new Handler(Looper.getMainLooper());
        new Thread(() -> {
            ArrayList<Uri> uris = new ArrayList<>();
            String report = report(app);
            try {
                File dir = LogProvider.dir(app);
                dir.mkdirs();
                File[] old = dir.listFiles();
                if (old != null) for (File f : old) f.delete();
                try (FileOutputStream out = new FileOutputStream(new File(dir, "hamachi-report.txt"))) {
                    out.write(report.getBytes(StandardCharsets.UTF_8));
                }
                uris.add(LogProvider.uri("hamachi-report.txt"));
                for (String n : names) {
                    File src = new File(app.getFilesDir(), n);
                    if (src.length() > 0 && copyTail(src, new File(dir, n))) uris.add(LogProvider.uri(n));
                }
            } catch (Exception e) {
                uris.clear();
            }
            main.post(() -> {
                if (a.isFinishing() || a.isDestroyed()) return;
                if (uris.isEmpty()) { /* the report alone still says how the Mac's process last ended */
                    Toast.makeText(a, R.string.logs_none, Toast.LENGTH_LONG).show();
                    return;
                }
                Intent send = new Intent(Intent.ACTION_SEND_MULTIPLE);
                send.setType("text/plain");
                send.putParcelableArrayListExtra(Intent.EXTRA_STREAM, uris);
                send.putExtra(Intent.EXTRA_SUBJECT, a.getString(R.string.logs_subject));
                send.putExtra(Intent.EXTRA_TEXT, report);
                ClipData clip = ClipData.newRawUri(null, uris.get(0));
                for (int i = 1; i < uris.size(); i++) clip.addItem(new ClipData.Item(uris.get(i)));
                send.setClipData(clip);
                send.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
                try {
                    a.startActivity(Intent.createChooser(send, a.getString(R.string.logs_share)));
                } catch (Exception e) {
                    Toast.makeText(a, R.string.logs_none, Toast.LENGTH_LONG).show();
                }
            });
        }, "hamachi-logs").start();
    }

    /** The file's last MAX_BYTES into to. */
    private static boolean copyTail(File from, File to) {
        try (RandomAccessFile in = new RandomAccessFile(from, "r"); FileOutputStream out = new FileOutputStream(to)) {
            long len = in.length(), start = Math.max(0, len - MAX_BYTES);
            if (start > 0) out.write(("[... the first " + start + " bytes left out ...]\n").getBytes(StandardCharsets.UTF_8));
            in.seek(start);
            byte[] buf = new byte[1 << 16];
            int n;
            while ((n = in.read(buf)) > 0) out.write(buf, 0, n);
            return true;
        } catch (Exception e) {
            return false;
        }
    }

    /** What helps read the logs: the app, the phone, its chip, Android, memory. Nothing about the user. */
    private static String report(Context c) {
        StringBuilder s = new StringBuilder();
        String version = "?";
        try {
            version = c.getPackageManager().getPackageInfo(c.getPackageName(), 0).versionName;
        } catch (Exception ignored) {
        }
        ActivityManager.MemoryInfo mi = new ActivityManager.MemoryInfo();
        ActivityManager am = (ActivityManager) c.getSystemService(Context.ACTIVITY_SERVICE);
        if (am != null) am.getMemoryInfo(mi);
        s.append("Hamachi ").append(version).append('\n');
        s.append("Phone: ").append(Build.MANUFACTURER).append(' ').append(Build.MODEL).append(" (").append(Build.DEVICE).append(")\n");
        if (Build.VERSION.SDK_INT >= 31) s.append("Chip: ").append(Build.SOC_MANUFACTURER).append(' ').append(Build.SOC_MODEL).append('\n');
        s.append("Android ").append(Build.VERSION.RELEASE).append(" (SDK ").append(Build.VERSION.SDK_INT).append(")\n");
        s.append("CPU cores: ").append(Runtime.getRuntime().availableProcessors()).append('\n');
        s.append("Memory: ").append(mi.totalMem >> 20).append(" MB, ").append(mi.availMem >> 20).append(" MB free\n");
        s.append("Free storage: ").append(c.getFilesDir().getUsableSpace() >> 20).append(" MB\n");
        String exits = ExitInfo.recent(c, 5);
        if (!exits.isEmpty()) s.append("How the Mac's process last ended (Android's record):\n").append(exits);
        return s.toString();
    }
}
