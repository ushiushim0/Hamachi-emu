package dev.hayate.android;

import android.app.ActivityManager;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.RectF;
import android.graphics.Typeface;
import android.os.BatteryManager;
import android.os.Handler;
import android.os.Looper;
import android.os.PowerManager;
import android.os.SystemClock;
import android.system.Os;
import android.system.OsConstants;
import android.view.View;

import java.io.FileInputStream;
import java.nio.charset.StandardCharsets;
import java.util.Locale;

/**
 * The performance overlay (Settings > Performance overlay), drawn over a corner of the Mac's screen
 * (MainActivity.placeHud): frames macOS drew a second, this process's CPU and memory, the GPU's load where the
 * phone lets apps read it, the temperature, with graphs of the last minute.
 *
 * <p>Frames: macOS sends a frame only when something on its screen changed (as on a Mac, and as
 * Metal's HUD counts them), so a still screen shows 0. The rate is over the last second, sampled
 * four times a second (not between two looks at the counter a second apart).
 */
final class PerfHud extends View {
    private static final int TICK_MS = 250, WINDOW = 4, HISTORY = 120;

    private final Handler main = new Handler(Looper.getMainLooper());
    private final Paint bg = new Paint(Paint.ANTI_ALIAS_FLAG), label = new Paint(Paint.ANTI_ALIAS_FLAG),
        value = new Paint(Paint.ANTI_ALIAS_FLAG), line = new Paint(Paint.ANTI_ALIAS_FLAG), grid = new Paint();
    private final RectF box = new RectF();
    private final Path path = new Path();
    private final float d;
    private int items;
    private String version = "";
    private boolean running;

    // Samples: the frame counter and CPU ticks at each tick (a ring of WINDOW + 1).
    private final long[] frameAt = new long[WINDOW + 1], timeAt = new long[WINDOW + 1], cpuAt = new long[WINDOW + 1];
    private int samples;
    private final float[] fpsHist = new float[HISTORY], cpuHist = new float[HISTORY];
    private int hist;
    private float fps = -1, cpu = -1, gpu = -1, temp = -1;
    private long rssKb = -1, availMb = -1;
    private int thermal = -1, slow;
    private final long clk;
    private final int cores = Runtime.getRuntime().availableProcessors();
    private static final String[] GPU_FILES = {"/sys/class/kgsl/kgsl-3d0/gpu_busy_percentage", "/sys/class/kgsl/kgsl-3d0/gpubusy"};
    private boolean gpuReadable = true;

    PerfHud(Context c) {
        super(c);
        d = c.getResources().getDisplayMetrics().density;
        long t = 100;
        try {
            t = Os.sysconf(OsConstants._SC_CLK_TCK);
        } catch (Exception ignored) {
        }
        clk = t > 0 ? t : 100;
        Typeface mono = Typeface.create(Typeface.MONOSPACE, Typeface.NORMAL);
        Typeface monoBold = Typeface.create(Typeface.MONOSPACE, Typeface.BOLD);
        label.setTypeface(mono);
        label.setTextSize(11 * d);
        label.setColor(0xffa8adb8);
        value.setTypeface(monoBold);
        value.setTextSize(11 * d);
        value.setColor(0xffffffff);
        line.setStyle(Paint.Style.STROKE);
        line.setStrokeWidth(1.5f * d);
        grid.setColor(0x33ffffff);
        grid.setStrokeWidth(1);
        setWillNotDraw(false);
    }

    /**
     * What it shows (AppSettings.HUD_*), how solid its background is (0 to 100 %) and the app's version;
     * the overlay starts or stops sampling.
     */
    void configure(boolean on, int items, int opacity, String version) {
        this.items = items;
        bg.setColor(Math.round(opacity * 2.55f) << 24 | 0x101014);
        // On a faint background, a shadow keeps the text readable over a light page.
        float blur = opacity < 60 ? 2.5f * d : 0;
        for (Paint p : new Paint[] {label, value}) p.setShadowLayer(blur, 0, 0, 0xff000000);
        label.setColor(opacity < 60 ? 0xffd5d9e0 : 0xffa8adb8);
        this.version = version != null ? version : "";
        setVisibility(on ? VISIBLE : GONE);
        if (on && !running) {
            running = true;
            samples = 0;
            main.post(tick);
        } else if (!on) {
            running = false;
            main.removeCallbacks(tick);
        }
        requestLayout();
        invalidate();
    }

    @Override
    protected void onDetachedFromWindow() {
        super.onDetachedFromWindow();
        running = false;
        main.removeCallbacks(tick);
    }

    private final Runnable tick = new Runnable() {
        @Override
        public void run() {
            if (!running) return;
            sample();
            invalidate(); // its size changes only with configure()
            main.postDelayed(this, TICK_MS);
        }
    };

    private void sample() {
        long now = SystemClock.elapsedRealtimeNanos();
        int i = samples % (WINDOW + 1);
        frameAt[i] = Native.frames();
        timeAt[i] = now;
        cpuAt[i] = cpuTicks();
        samples++;
        if (samples > WINDOW) {
            int o = samples % (WINDOW + 1); // the oldest: WINDOW ticks ago
            double secs = (now - timeAt[o]) / 1e9;
            if (secs > 0) {
                fps = (float) ((frameAt[i] - frameAt[o]) / secs);
                cpu = cpuAt[i] < 0 || cpuAt[o] < 0 ? -1 : (float) ((cpuAt[i] - cpuAt[o]) / (double) clk / secs * 100);
            }
            if (samples % 2 == 0) { // graphs: a point every half second (HISTORY: a minute)
                fpsHist[hist % HISTORY] = Math.max(0, fps);
                cpuHist[hist % HISTORY] = Math.max(0, cpu);
                hist++;
            }
        }
        // The slower readings, every second.
        if (slow++ % 4 == 0) {
            if ((items & AppSettings.HUD_MEM) != 0) {
                rssKb = rss();
                ActivityManager am = getContext().getSystemService(ActivityManager.class);
                if (am != null) {
                    ActivityManager.MemoryInfo mi = new ActivityManager.MemoryInfo();
                    am.getMemoryInfo(mi);
                    availMb = mi.availMem >> 20;
                }
            }
            if ((items & AppSettings.HUD_GPU) != 0) gpu = gpuBusy();
            if ((items & AppSettings.HUD_TEMP) != 0) {
                Intent b = getContext().registerReceiver(null, new IntentFilter(Intent.ACTION_BATTERY_CHANGED));
                temp = b != null ? b.getIntExtra(BatteryManager.EXTRA_TEMPERATURE, -10) / 10f : -1;
                PowerManager pm = getContext().getSystemService(PowerManager.class);
                thermal = pm != null ? pm.getCurrentThermalStatus() : -1;
            }
        }
    }

    /** This process's CPU time (user + system) in clock ticks, or -1. */
    private static long cpuTicks() {
        String s = read("/proc/self/stat");
        if (s == null) return -1;
        int p = s.lastIndexOf(')');
        if (p < 0) return -1;
        String[] f = s.substring(p + 2).trim().split(" +");
        try {
            return Long.parseLong(f[11]) + Long.parseLong(f[12]);
        } catch (Exception e) {
            return -1;
        }
    }

    private static long rss() {
        String s = read("/proc/self/status");
        if (s == null) return -1;
        for (String l : s.split("\n")) {
            if (l.startsWith("VmRSS:")) {
                try {
                    return Long.parseLong(l.substring(6).trim().split(" +")[0]);
                } catch (Exception e) {
                    return -1;
                }
            }
        }
        return -1;
    }

    /** The GPU's load (Adreno's kgsl files), or -1 where Android does not let apps read them. */
    private float gpuBusy() {
        if (!gpuReadable) return -1;
        String s = read(GPU_FILES[0]);
        if (s != null) {
            try {
                return Float.parseFloat(s.replace("%", "").trim());
            } catch (Exception ignored) {
            }
        }
        s = read(GPU_FILES[1]);
        if (s != null) {
            String[] f = s.trim().split(" +");
            try {
                long busy = Long.parseLong(f[0]), total = Long.parseLong(f[1]);
                return total > 0 ? busy * 100f / total : 0;
            } catch (Exception ignored) {
            }
        }
        gpuReadable = false;
        return -1;
    }

    private static String read(String path) {
        try (FileInputStream in = new FileInputStream(path)) {
            byte[] b = new byte[4096];
            int n = in.read(b);
            return n > 0 ? new String(b, 0, n, StandardCharsets.US_ASCII) : null;
        } catch (Exception e) {
            return null;
        }
    }

    // Layout: rows of label + value, then the graphs.
    private float rowH() {
        return 15 * d;
    }

    private int rows() {
        int n = 1; // the version
        if ((items & AppSettings.HUD_FPS) != 0) n++;
        if ((items & AppSettings.HUD_CPU) != 0) n++;
        if ((items & AppSettings.HUD_MEM) != 0) n++;
        if ((items & AppSettings.HUD_GPU) != 0) n++;
        if ((items & AppSettings.HUD_TEMP) != 0) n++;
        return n;
    }

    private int graphs() {
        if ((items & AppSettings.HUD_GRAPH) == 0) return 0;
        return ((items & AppSettings.HUD_FPS) != 0 ? 1 : 0) + ((items & AppSettings.HUD_CPU) != 0 ? 1 : 0);
    }

    @Override
    protected void onMeasure(int w, int h) {
        float pad = 8 * d;
        float width = 188 * d;
        float height = pad * 2 + rows() * rowH() + graphs() * (34 * d);
        setMeasuredDimension((int) width, (int) height);
    }

    @Override
    protected void onDraw(Canvas c) {
        float pad = 8 * d, x = pad, y = pad;
        box.set(0, 0, getWidth(), getHeight());
        c.drawRoundRect(box, 8 * d, 8 * d, bg);
        float base = -label.ascent();
        float valX = 52 * d;

        c.drawText("Hamachi", x, y + base, label);
        value.setColor(0xffffffff);
        float vx = x + label.measureText("Hamachi "), size = value.getTextSize(), room = getWidth() - pad - vx, wide = value.measureText(version);
        if (wide > room) value.setTextSize(size * room / wide); // a development build's long name
        c.drawText(version, vx, y + base, value);
        value.setTextSize(size);
        y += rowH();
        if ((items & AppSettings.HUD_FPS) != 0) {
            c.drawText("FPS", x, y + base, label);
            String v = fps < 0 ? "-" : fps < 0.5f ? "0  idle" : String.format(Locale.US, "%.0f  %.1f ms", fps, 1000f / fps);
            value.setColor(fps < 0 ? 0xffffffff : fps >= 50 ? 0xff5ee08a : fps >= 25 ? 0xffffd166 : fps < 0.5f ? 0xffa8adb8 : 0xffff6b6b);
            c.drawText(v, valX, y + base, value);
            y += rowH();
        }
        value.setColor(0xffffffff);
        if ((items & AppSettings.HUD_CPU) != 0) {
            c.drawText("CPU", x, y + base, label);
            c.drawText(cpu < 0 ? "-" : String.format(Locale.US, "%.0f%%  /%d00%%", cpu, cores), valX, y + base, value);
            y += rowH();
        }
        if ((items & AppSettings.HUD_MEM) != 0) {
            c.drawText("MEM", x, y + base, label);
            String v = rssKb < 0 ? "-" : String.format(Locale.US, "%.2f GB  free %.1f", rssKb / 1048576f, availMb / 1024f);
            c.drawText(v, valX, y + base, value);
            y += rowH();
        }
        if ((items & AppSettings.HUD_GPU) != 0) {
            c.drawText("GPU", x, y + base, label);
            c.drawText(gpu < 0 ? "n/a" : String.format(Locale.US, "%.0f%%", gpu), valX, y + base, value);
            y += rowH();
        }
        if ((items & AppSettings.HUD_TEMP) != 0) {
            c.drawText("TEMP", x, y + base, label);
            String[] states = {"ok", "light", "moderate", "severe", "critical", "emergency", "shutdown"};
            String st = thermal >= 0 && thermal < states.length ? states[thermal] : "";
            value.setColor(thermal >= 2 ? 0xffff6b6b : thermal == 1 ? 0xffffd166 : 0xffffffff);
            c.drawText(temp < 0 ? "-" : String.format(Locale.US, "%.1f°C  %s", temp, st), valX, y + base, value);
            value.setColor(0xffffffff);
            y += rowH();
        }
        if ((items & AppSettings.HUD_GRAPH) != 0) {
            if ((items & AppSettings.HUD_FPS) != 0) {
                graph(c, x, y + 4 * d, getWidth() - 2 * pad, 26 * d, fpsHist, 60, 0xff5ee08a, "FPS");
                y += 34 * d;
            }
            if ((items & AppSettings.HUD_CPU) != 0) {
                graph(c, x, y + 4 * d, getWidth() - 2 * pad, 26 * d, cpuHist, cores * 100, 0xff6bb5ff, "CPU");
            }
        }
    }

    /** The last HISTORY points of h (oldest left), scaled to max. */
    private void graph(Canvas c, float x, float y, float w, float h, float[] hv, float max, int color, String name) {
        c.drawLine(x, y + h, x + w, y + h, grid);
        c.drawLine(x, y, x + w, y, grid);
        int n = Math.min(hist, HISTORY);
        if (n >= 2) {
            path.reset();
            for (int k = 0; k < n; k++) {
                float v = hv[(hist - n + k) % HISTORY];
                float px = x + w * (HISTORY - n + k) / (HISTORY - 1f);
                float py = y + h - h * Math.min(1f, v / max);
                if (k == 0) path.moveTo(px, py);
                else path.lineTo(px, py);
            }
            line.setColor(color);
            c.drawPath(path, line);
        }
        label.setTextSize(9 * d);
        c.drawText(name, x + 2 * d, y - label.ascent() + 1 * d, label);
        label.setTextSize(11 * d);
    }
}
