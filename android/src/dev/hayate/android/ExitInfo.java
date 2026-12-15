package dev.hayate.android;

import android.app.ActivityManager;
import android.app.ApplicationExitInfo;
import android.content.Context;

import java.text.SimpleDateFormat;
import java.util.Date;
import java.util.List;
import java.util.Locale;

/** Why the Macs' process (":vm") last ended, as Android recorded it: a crash leaves a line in the log, but
 *  Android stopping it for memory (lmkd) leaves nothing there, so the logs alone can say nothing at all. */
final class ExitInfo {
    private ExitInfo() {}

    /** The ":vm" process's last few ends, newest first, one line each ("" when Android has none). */
    static String recent(Context c, int max) {
        StringBuilder s = new StringBuilder();
        for (ApplicationExitInfo e : vmExits(c, max)) {
            s.append(new SimpleDateFormat("yyyy-MM-dd HH:mm:ss", Locale.US).format(new Date(e.getTimestamp())))
                .append("  ").append(reasonName(e.getReason()));
            if (e.getReason() == ApplicationExitInfo.REASON_SIGNALED || e.getReason() == ApplicationExitInfo.REASON_CRASH_NATIVE)
                s.append(" (signal ").append(e.getStatus()).append(')');
            else if (e.getReason() == ApplicationExitInfo.REASON_EXIT_SELF) s.append(" (status ").append(e.getStatus()).append(')');
            s.append(", ").append(e.getPss() >> 10).append(" MB PSS, ").append(e.getRss() >> 10).append(" MB RSS");
            if (e.getDescription() != null && !e.getDescription().isEmpty()) s.append(", ").append(e.getDescription());
            s.append('\n');
        }
        return s.toString();
    }

    /** The last end of the ":vm" process after `since` (ms), in the user's words, or null. */
    static String lastSince(Context c, long since) {
        List<ApplicationExitInfo> l = vmExits(c, 1);
        if (l.isEmpty() || l.get(0).getTimestamp() < since) return null;
        ApplicationExitInfo e = l.get(0);
        int r = e.getReason();
        if (r == ApplicationExitInfo.REASON_LOW_MEMORY)
            return c.getString(R.string.exit_low_memory, e.getPss() >> 10);
        if (r == ApplicationExitInfo.REASON_CRASH_NATIVE || r == ApplicationExitInfo.REASON_SIGNALED)
            return c.getString(R.string.exit_crashed, e.getStatus());
        if (r == ApplicationExitInfo.REASON_CRASH || r == ApplicationExitInfo.REASON_ANR)
            return c.getString(R.string.exit_crashed_app);
        return reasonName(r);
    }

    private static List<ApplicationExitInfo> vmExits(Context c, int max) {
        try {
            ActivityManager am = c.getSystemService(ActivityManager.class);
            List<ApplicationExitInfo> all = am.getHistoricalProcessExitReasons(c.getPackageName(), 0, 16);
            all.removeIf(e -> e.getProcessName() == null || !e.getProcessName().endsWith(":vm"));
            return all.size() > max ? all.subList(0, max) : all;
        } catch (Exception e) {
            return java.util.Collections.emptyList();
        }
    }

    private static String reasonName(int r) {
        switch (r) {
            case ApplicationExitInfo.REASON_EXIT_SELF: return "exited";
            case ApplicationExitInfo.REASON_SIGNALED: return "killed by a signal";
            case ApplicationExitInfo.REASON_LOW_MEMORY: return "stopped by Android for memory (low memory killer)";
            case ApplicationExitInfo.REASON_CRASH: return "crashed (Java)";
            case ApplicationExitInfo.REASON_CRASH_NATIVE: return "crashed (native)";
            case ApplicationExitInfo.REASON_ANR: return "not responding (ANR)";
            case ApplicationExitInfo.REASON_INITIALIZATION_FAILURE: return "failed to start";
            case ApplicationExitInfo.REASON_PERMISSION_CHANGE: return "stopped for a permission change";
            case ApplicationExitInfo.REASON_EXCESSIVE_RESOURCE_USAGE: return "stopped for excessive resource use";
            case ApplicationExitInfo.REASON_USER_REQUESTED: return "stopped by the user";
            case ApplicationExitInfo.REASON_USER_STOPPED: return "stopped by the user (app stopped)";
            case ApplicationExitInfo.REASON_DEPENDENCY_DIED: return "stopped as something it depends on ended";
            case ApplicationExitInfo.REASON_OTHER: return "stopped by Android (other)";
            case ApplicationExitInfo.REASON_FREEZER: return "stopped while frozen";
            default: return "ended (reason " + r + ")";
        }
    }
}
