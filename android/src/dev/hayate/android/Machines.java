package dev.hayate.android;

import android.content.Context;
import android.content.SharedPreferences;

import java.io.File;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.ArrayList;
import java.util.List;

/**
 * The virtual Macs this app knows, and each one's settings. A Mac is a folder in files/machines with
 * machine.json (its ECID), disk.img, auxiliary.bin and AVPBooter.vmapple2.bin. Settings live in
 * SharedPreferences, keyed by the folder.
 */
final class Machines {
    static final String ROM = "AVPBooter.vmapple2.bin";
    /** In a Mac's folder: the macOS installed on it, by name (NewMacActivity writes it when the install ends). */
    static final String INSTALLED = "installed";

    /** In a suspended Mac's folder: the whole Mac as it stood (the engine's), and what it ran with (the app's). */
    static final String STATE = "suspended.state", STATE_INFO = "suspended.info";

    static final int SCREEN_STANDARD = 0, SCREEN_SHARP = 1, SCREEN_WIDE = 2;
    static final int TOUCH_DIRECT = 0, TOUCH_TRACKPAD = 1, TOUCH_NATIVE = 2;

    static int touchLabelRes(int mode) {
        if (mode == TOUCH_TRACKPAD) return R.string.touch_trackpad;
        if (mode == TOUCH_NATIVE) return R.string.touch_native;
        return R.string.touch_direct;
    }

    /** One Mac and its settings. */
    static final class Mac {
        final File dir;
        String name;
        int ramMb, trackpadPercent;
        /** The Mac's CPU cores: {@link #defaultCpus} unless chosen, 1 to {@link #maxCpus}. */
        int cpus;
        /** {@link #SCREEN_STANDARD}: two thirds of the window's pixels, standard density;
         *  {@link #SCREEN_SHARP}: full pixels, HiDPI; {@link #SCREEN_WIDE}: fixed 1920 x 1080. */
        int screen;
        /** Automatically resize macOS display when window dimensions/orientation/fold state change. */
        boolean adaptiveDisplay;
        /** Installed custom Vulkan driver id, or "" for System Default. */
        String gpuDriverId;
        /** {@link #TOUCH_DIRECT}: pointer goes where finger touches; {@link #TOUCH_TRACKPAD}: trackpad mode. */
        int touch;
        boolean reverseScroll, verboseBoot;
        /** How many times bigger than macOS draws it the pointer is shown (1 to 4; HV_CURSOR_SCALE). */
        int cursorScale;
        /** The Mac's memory in a file on the phone's storage ({@link #ramFileEnv}): slower, but
         *  Android does not count it as Hamachi's memory. On unless chosen on phones with 8 GB or less. */
        boolean storageMemory;

        Mac(File dir) {
            this.dir = dir;
        }

        /** What is missing for it to start, or null. */
        String problem(Context c) {
            if (!new File(dir, "machine.json").canRead()) return c.getString(R.string.missing_file, "machine.json");
            if (!new File(dir, "disk.img").canRead()) return c.getString(R.string.missing_file, "disk.img");
            if (!new File(dir, "auxiliary.bin").canRead()) return c.getString(R.string.missing_file, "auxiliary.bin");
            if (!new File(dir, ROM).canRead()) return c.getString(R.string.missing_file, ROM);
            return null;
        }

        String summary(Context c) {
            String ram = ramMb % 1024 == 0 ? (ramMb / 1024) + " GB" : String.format(java.util.Locale.US, "%.1f GB", ramMb / 1024.0);
            int[] s = screenSize(c, screen, adaptiveDisplay);
            String hidpi = s[2] > 0 ? " HiDPI" : "";
            String touchStr = c.getString(touchLabelRes(touch));
            return c.getString(R.string.summary_format, ram, s[0], s[1], hidpi, touchStr);
        }

        /** The kernel's command line additions: its log on the UART always; verbose boot if set. */
        String bootArgs() {
            return verboseBoot ? "serial=3 -v" : "serial=3";
        }

        /** The macOS it has (the "installed" file in its folder), or null. */
        String osName() {
            try {
                String s = new String(Files.readAllBytes(new File(dir, "installed").toPath()), StandardCharsets.UTF_8).trim();
                return s.isEmpty() ? null : s;
            } catch (Exception e) {
                return null;
            }
        }

        /** Bytes its disk takes on this phone (the image is sparse: only what macOS wrote). */
        long bytesUsed() {
            long n = 0;
            for (String f : new String[] {"disk.img", "auxiliary.bin"}) {
                try {
                    n += android.system.Os.stat(new File(dir, f).getPath()).st_blocks * 512;
                } catch (Exception ignored) {
                }
            }
            return n;
        }

        /** Whether the next start goes on where it was suspended. */
        boolean suspended() {
            return new File(dir, STATE).exists();
        }

        /** The disk's size as macOS sees it. */
        long diskBytes() {
            return new File(dir, "disk.img").length();
        }
    }

    /** What a suspended Mac ran with: it only goes on with the same, whatever its settings say by now. */
    static final class Suspended {
        int width, height, widthMm, heightMm, cpus, ramMb;
        /** When this app was installed or updated last: after an update the engine may refuse the state. */
        long appUpdated;

        void write(File dir) throws java.io.IOException {
            Files.write(new File(dir, STATE_INFO).toPath(), (width + " " + height + " " + widthMm + " " + heightMm + " " + cpus + " "
                + ramMb + " " + appUpdated).getBytes(StandardCharsets.UTF_8));
        }

        /** Null when this Mac is not suspended. */
        static Suspended read(Mac m) {
            if (!m.suspended()) return null;
            try {
                String[] w = new String(Files.readAllBytes(new File(m.dir, STATE_INFO).toPath()), StandardCharsets.UTF_8).trim().split(" ");
                Suspended s = new Suspended();
                s.width = Integer.parseInt(w[0]);
                s.height = Integer.parseInt(w[1]);
                s.widthMm = Integer.parseInt(w[2]);
                s.heightMm = Integer.parseInt(w[3]);
                s.cpus = Integer.parseInt(w[4]);
                s.ramMb = Integer.parseInt(w[5]);
                s.appUpdated = Long.parseLong(w[6]);
                return s;
            } catch (Exception e) {
                return null;
            }
        }
    }

    static long appUpdated(Context c) {
        try {
            return c.getPackageManager().getPackageInfo(c.getPackageName(), 0).lastUpdateTime;
        } catch (Exception e) {
            return 0;
        }
    }

    /** Free space suspending asks for: all of the Mac's memory, and what the GPU holds. */
    static long suspendBytes(int ramMb) {
        return ((long) ramMb + 512) << 20;
    }

    /** Drops a suspended state: the next start is a usual one. */
    static void discardSuspended(File dir) {
        for (String f : new String[] {STATE, STATE + ".root", STATE + ".aux", STATE + ".code", STATE_INFO}) new File(dir, f).delete();
    }

    private Machines() {}

    /** Read again from the file each time: the Macs' process (":vm") and the app's both write it, and a stale copy would undo the other's changes. */
    @SuppressWarnings("deprecation")
    private static SharedPreferences prefs(Context c) {
        return c.getSharedPreferences("machines", Context.MODE_MULTI_PROCESS);
    }

    /** The least memory a Mac gets: macOS 27 is unusable with less. */
    static final int MIN_RAM_MB = 3072;

    /** Storage memory is on unless chosen on phones with 8 GB or less. */
    static boolean storageMemoryByDefault(Context c) {
        return nominalRamGb(c) <= 8;
    }

    /**
     * The engine's HV_RAM_FILE: a file in the app's storage when {@code onStorage} and there is room
     * for all of the Mac's memory and 1 GB more (the engine removes the file at once; it goes away with
     * the process), else "memfd", memory Android counts as Hamachi's.
     */
    static String ramFileEnv(Context c, boolean onStorage, int ramMb) {
        File f = new File(c.getFilesDir(), "mac-memory");
        f.delete(); // left by a Mac that was killed before the engine removed it
        if (onStorage && c.getFilesDir().getUsableSpace() > ((long) ramMb + 1024) << 20) return "HV_RAM_FILE=" + f.getAbsolutePath();
        return "HV_RAM_FILE=memfd";
    }

    static long deviceRamMb(Context c) {
        android.app.ActivityManager am = c.getSystemService(android.app.ActivityManager.class);
        android.app.ActivityManager.MemoryInfo mi = new android.app.ActivityManager.MemoryInfo();
        am.getMemoryInfo(mi);
        return mi.totalMem / (1024 * 1024);
    }

    /** Nominal advertised RAM in GB (e.g. 11.2 GiB reported by Android -> 12 GB). */
    static int nominalRamGb(Context c) {
        long mb = deviceRamMb(c);
        int[] tiers = {2, 3, 4, 6, 8, 10, 12, 16, 18, 24, 32};
        for (int gb : tiers) {
            if (mb <= gb * 1024L + 256L) return gb;
        }
        return (int) Math.round(mb / 1024.0);
    }

    /*
     * Memory for the Mac, scaled cleanly for any Android device (4 GB through 24+ GB): Android, the
     * GPU's copies of macOS's surfaces, and the engine's own buffers need the rest. Reserve 30% of
     * device RAM clamped to [2 GB, 3.5 GB] so 6 GB phones still offer a 2–3 GB range while 12+ GB
     * phones reserve a full 3.5 GB headroom.
     */
    static final int ZONE_SAFE = 0, ZONE_CAUTION = 1, ZONE_RISKY = 2;

    private static int floor512(long mb) {
        return (int) (mb / 512 * 512);
    }

    /** The most CPU cores a Mac can have: the phone's, at most 8 (the engine's limit). */
    static int maxCpus() {
        return Math.max(1, Math.min(8, Runtime.getRuntime().availableProcessors()));
    }

    /** CPU cores unless chosen: 4, or fewer on a phone with fewer. */
    static int defaultCpus() {
        return Math.min(4, maxCpus());
    }

    /** Whether {@code cpus} keep the whole phone busy: the settings warn of the heat. On the Fold7 6 cores began
        faster than 4 and were slower within two minutes (2026-12-18). */
    static boolean heavyCpus(int cpus) {
        return cpus >= 6;
    }

    /** Guest RAM limit in MB: device RAM minus adaptive headroom (2–3.5 GB), at least 2 GB. */
    static int maxRamMb(Context c) {
        long dev = deviceRamMb(c);
        long reserve = Math.min(3584L, Math.max(2048L, dev * 30 / 100));
        return Math.max(MIN_RAM_MB, floor512(dev - reserve));
    }

    /** The largest safe amount (green). */
    static int safeRamMb(Context c) {
        return Math.max(MIN_RAM_MB, Math.min(maxRamMb(c), floor512(deviceRamMb(c) * 36 / 100)));
    }

    /** The largest amount that works with care (yellow). */
    static int cautionRamMb(Context c) {
        return Math.min(maxRamMb(c), Math.max(safeRamMb(c), floor512(deviceRamMb(c) / 2)));
    }

    static int ramZone(Context c, int mb) {
        return mb <= safeRamMb(c) ? ZONE_SAFE : mb <= cautionRamMb(c) ? ZONE_CAUTION : ZONE_RISKY;
    }

    /** Default guest RAM: the safe amount, at most 4 GB, at least 2 GB. */
    static int defaultRamMb(Context c) {
        return Math.max(MIN_RAM_MB, Math.min(4096, safeRamMb(c)));
    }

    /**
     * Computes macOS display size (px) and physical size (mm, 0 for standard density) for a given
     * window size {@code winW x winH}, preserving the window's actual orientation & aspect ratio.
     */
    static int[] screenSizeForWindow(Context c, int screen, int winW, int winH) {
        if (screen == SCREEN_WIDE) return new int[] {1920, 1080, 0, 0};
        if (winW < 100 || winH < 100) {
            android.view.WindowManager wm = c.getSystemService(android.view.WindowManager.class);
            android.graphics.Rect b = wm.getCurrentWindowMetrics().getBounds();
            winW = b.width();
            winH = b.height();
        }
        if (screen == SCREEN_STANDARD) {
            // Widths a multiple of 64 pixels: a GPU whose linear images align their rows to 64 texels
            // (Turnip) then draws the Mac's screens in place, not through a copy each use.
            int w = (winW * 2 / 3) & ~63;
            // Ensure macOS UI remains usable on narrow/cover/split windows (min side >= 640 px when possible).
            int minSide = Math.min(w, heightFor(w, winW, winH));
            if (minSide > 0 && minSide < 640) w = Math.round(w * (640f / minSide)) & ~63;
            w = Math.max(320, Math.min(4096, w));
            int h = Math.max(240, Math.min(4096, heightFor(w, winW, winH)));
            return new int[] {w, h, 0, 0};
        }
        // SCREEN_SHARP (HiDPI)
        int w = Math.max(640, Math.min(4096, winW & ~63));
        int h = Math.max(480, Math.min(4096, heightFor(w, winW, winH)));
        android.util.DisplayMetrics dm = c.getResources().getDisplayMetrics();
        float xdpi = dm.xdpi > 50 ? dm.xdpi : dm.densityDpi;
        float ydpi = dm.ydpi > 50 ? dm.ydpi : dm.densityDpi;
        float dpi = (xdpi + ydpi) / 2f;
        return new int[] {w, h, Math.max(50, Math.round(w / dpi * 25.4f)), Math.max(50, Math.round(h / dpi * 25.4f))};
    }

    /**
     * The height (a multiple of 8) that keeps the window's shape at width {@code w}: the width is
     * rounded to 64 pixels, and rounding the height on its own changed the shape enough to leave
     * black bars beside the display.
     */
    static int heightFor(int w, int winW, int winH) {
        return Math.max(8, Math.round(w * (float) winH / Math.max(1, winW) / 8f) * 8);
    }

    static int[] screenSize(Context c, int screen, boolean adaptive) {
        if (screen == SCREEN_WIDE) return new int[] {1920, 1080, 0, 0};
        android.view.WindowManager wm = c.getSystemService(android.view.WindowManager.class);
        if (adaptive) {
            android.graphics.Rect cur = wm.getCurrentWindowMetrics().getBounds();
            return screenSizeForWindow(c, screen, cur.width(), cur.height());
        }
        android.graphics.Rect b = wm.getMaximumWindowMetrics().getBounds();
        int w = Math.max(b.width(), b.height()), h = Math.min(b.width(), b.height());
        return screenSizeForWindow(c, screen, w, h);
    }

    static int[] screenSize(Context c, int screen) {
        return screenSize(c, screen, true);
    }

    static Mac load(Context c, File dir) {
        SharedPreferences p = prefs(c);
        String k = dir.getAbsolutePath() + "/";
        Mac m = new Mac(dir);
        m.name = p.getString(k + "name", dir.getName());
        m.ramMb = Math.max(MIN_RAM_MB, Math.min(p.getInt(k + "ram", defaultRamMb(c)), maxRamMb(c)));
        m.storageMemory = p.getBoolean(k + "storageMemory", storageMemoryByDefault(c));
        m.cpus = Math.max(1, Math.min(p.getInt(k + "cpus", defaultCpus()), maxCpus()));
        m.reverseScroll = p.getBoolean(k + "reverseScroll", false);
        m.verboseBoot = p.getBoolean(k + "verboseBoot", false);
        m.trackpadPercent = p.getInt(k + "trackpad", 100);
        m.screen = p.getInt(k + "screen", SCREEN_WIDE); // 16:9 (1920 x 1080) on every phone unless chosen otherwise
        m.adaptiveDisplay = p.getBoolean(k + "adaptiveDisplay", false);
        m.gpuDriverId = p.getString(k + "gpuDriverId", "");
        m.touch = p.getInt(k + "touch", TOUCH_DIRECT);
        m.cursorScale = Math.max(1, Math.min(p.getInt(k + "cursorScale", 2), 4));
        return m;
    }

    static void save(Context c, Mac m) {
        String k = m.dir.getAbsolutePath() + "/";
        prefs(c).edit()
            .putString(k + "name", m.name)
            .putInt(k + "ram", m.ramMb)
            .putBoolean(k + "storageMemory", m.storageMemory)
            .putInt(k + "cpus", m.cpus)
            .putBoolean(k + "reverseScroll", m.reverseScroll)
            .putBoolean(k + "verboseBoot", m.verboseBoot)
            .putInt(k + "trackpad", m.trackpadPercent)
            .putInt(k + "screen", m.screen)
            .putBoolean(k + "adaptiveDisplay", m.adaptiveDisplay)
            .putString(k + "gpuDriverId", m.gpuDriverId != null ? m.gpuDriverId : "")
            .putInt(k + "touch", m.touch)
            .putInt(k + "cursorScale", m.cursorScale)
            .commit(); // on the disk now: the other process reads it from there
    }

    /** Every Mac in files/machines. */
    static List<Mac> all(Context c) {
        List<Mac> out = new ArrayList<>();
        File[] dirs = new File(c.getFilesDir(), "machines").listFiles(File::isDirectory);
        if (dirs == null) return out;
        java.util.Arrays.sort(dirs);
        for (File d : dirs) if (new File(d, "machine.json").exists()) out.add(load(c, d));
        return out;
    }

    /** A new Mac's folder in the app's storage, named after it. */
    static File newDir(Context c, String name) {
        File root = new File(c.getFilesDir(), "machines");
        root.mkdirs();
        String base = name.replaceAll("[^A-Za-z0-9._-]+", "-").replaceAll("^-+|-+$", "");
        if (base.isEmpty()) base = "Mac";
        File d = new File(root, base);
        for (int i = 2; d.exists(); i++) d = new File(root, base + "-" + i);
        return d;
    }

    static void deleteTree(File f) {
        File[] kids = f.listFiles();
        if (kids != null) for (File k : kids) deleteTree(k);
        f.delete();
    }

    /** Deletes a Mac's folder and its settings (a half-installed one). */
    static void forget(Context c, File dir) {
        deleteTree(dir);
        String k = dir.getAbsolutePath() + "/";
        SharedPreferences.Editor e = prefs(c).edit();
        for (String key : prefs(c).getAll().keySet()) if (key.startsWith(k)) e.remove(key);
        e.commit();
    }

    /** Names the folder of the Mac being installed, while NewMacActivity installs one. */
    static File installingFile(Context c) {
        return new File(c.getFilesDir(), "installing");
    }

    /** The folder of the Mac being installed, or null. A Mac whose install was cut short (its process ended) is deleted. */
    static File installing(Context c) {
        File f = installingFile(c);
        if (!f.exists()) return null;
        File dir;
        try {
            dir = new File(new String(Files.readAllBytes(f.toPath()), StandardCharsets.UTF_8).trim());
        } catch (Exception e) {
            return null;
        }
        if (vmAlive(c)) return dir;
        if (dir.getParentFile() != null && dir.getParentFile().equals(new File(c.getFilesDir(), "machines"))) forget(c, dir);
        long started = f.lastModified();
        f.delete();
        try { /* Home says so, with why Android says it ended and the install log to share */
            String why = ExitInfo.lastSince(c, started);
            Files.write(installStoppedFile(c).toPath(), (why != null ? why : "").getBytes(StandardCharsets.UTF_8));
        } catch (Exception ignored) {
        }
        return null;
    }

    /** There when an install was cut short by its process ending, until the user dismisses Home's note. */
    static File installStoppedFile(Context c) {
        return new File(c.getFilesDir(), "install-stopped");
    }

    // ---- The running Mac (the session runs in its own process, ":vm") ----

    static boolean vmAlive(Context c) {
        android.app.ActivityManager am = c.getSystemService(android.app.ActivityManager.class);
        List<android.app.ActivityManager.RunningAppProcessInfo> ps = am.getRunningAppProcesses();
        if (ps != null)
            for (android.app.ActivityManager.RunningAppProcessInfo p : ps)
                if (p.processName.endsWith(":vm")) return true;
        return false;
    }

    /** Ends the Macs' process when nothing runs in it (a Mac that has stopped leaves it): same app, same user. */
    static void endIdleVm(Context c) {
        android.app.ActivityManager am = c.getSystemService(android.app.ActivityManager.class);
        List<android.app.ActivityManager.RunningAppProcessInfo> ps = am.getRunningAppProcesses();
        if (ps != null)
            for (android.app.ActivityManager.RunningAppProcessInfo p : ps)
                if (p.processName.endsWith(":vm")) android.os.Process.killProcess(p.pid);
    }

    static File runningFile(Context c) {
        return new File(c.getFilesDir(), "running");
    }

    /** The folder of the Mac the session process runs, or null when none runs. */
    static File running(Context c) {
        if (!vmAlive(c) || installingFile(c).exists()) return null;
        try {
            return new File(new String(Files.readAllBytes(runningFile(c).toPath()), StandardCharsets.UTF_8).trim());
        } catch (Exception e) {
            return null;
        }
    }
}
