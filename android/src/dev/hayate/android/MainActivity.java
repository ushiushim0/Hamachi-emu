package dev.hayate.android;

import android.Manifest;
import android.app.Activity;
import android.app.AlertDialog;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.res.Configuration;
import android.graphics.Typeface;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.SurfaceHolder;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.TextView;

import java.io.File;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;

/**
 * A running Mac: its display kept at its screen's shape in the middle of the window (and
 * dynamically resized to follow rotation, folding/unfolding, or multi-window resizing when
 * adaptive display is enabled), touch and keys going to it ({@link MacView}), a boot panel until
 * macOS draws, and the session's buttons in the corner.
 *
 * <p>This activity runs in its own process (":vm"), one Mac per process, kept in the foreground by
 * {@link MacService}; Back goes home and leaves the Mac running.
 */
public final class MainActivity extends Activity implements SurfaceHolder.Callback {
    private static final int REQ_AUDIO = 3001;
    private static final long RESIZE_DEBOUNCE_MS = 350;

    private int macW = 1920, macH = 1080;
    private int lastWinW = 0, lastWinH = 0;
    /** The soft keyboard's height now, and the height the display was fitted above (0: the whole window). */
    private int imeBottom, fittedAboveIme;
    private final java.util.List<View> floating = new java.util.ArrayList<>();

    private FrameLayout root;
    private MacView display;
    private KeyBar keyBar;
    private LinearLayout bootPanel;
    private TextView bootTitle, bootLog;
    private final Handler main = new Handler(Looper.getMainLooper());
    private Machines.Mac mac;
    private long startedAt;
    private boolean ended, shuttingDown, showLog;

    private final Runnable pendingResize = this::applyAdaptiveResize;

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        // The whole screen, camera cutout included: by default a landscape window with its bars
        // hidden leaves the cutout's edge black, and the Mac's screen size came from the full bounds.
        WindowManager.LayoutParams wl = getWindow().getAttributes();
        wl.layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS;
        getWindow().setAttributes(wl);
        getWindow().setStatusBarColor(0xff000000);
        getWindow().setNavigationBarColor(0xff000000);
        root = new FrameLayout(this) {
            @Override
            protected void onLayout(boolean changed, int l, int t, int r, int b) {
                super.onLayout(changed, l, t, r, b);
                int w = r - l, h = b - t;
                fit(w, h);
                maybeScheduleResize(w, h);
            }
        };
        root.setBackgroundColor(0xff000000);
        display = new MacView(this);
        display.getHolder().addCallback(this);
        display.onKeyboard = () -> display.toggleKeyboard();
        root.addView(display, new FrameLayout.LayoutParams(macW, macH, Gravity.CENTER));

        bootPanel = new LinearLayout(this);
        bootPanel.setOrientation(LinearLayout.VERTICAL);
        bootPanel.setGravity(Gravity.CENTER_HORIZONTAL);
        bootPanel.setPadding(Ui.dp(this, 24), Ui.dp(this, 24), Ui.dp(this, 24), Ui.dp(this, 24));
        bootTitle = Ui.text(this, "", 20, Ui.TEXT);
        bootTitle.setTypeface(Typeface.DEFAULT_BOLD);
        bootTitle.setGravity(Gravity.CENTER);
        bootPanel.addView(bootTitle);
        ProgressBar spin = new ProgressBar(this);
        LinearLayout.LayoutParams sp = new LinearLayout.LayoutParams(Ui.dp(this, 36), Ui.dp(this, 36));
        sp.topMargin = Ui.dp(this, 16);
        sp.bottomMargin = Ui.dp(this, 12);
        bootPanel.addView(spin, sp);
        TextView logToggle = Ui.text(this, getString(R.string.boot_show_log), 14, Ui.ACCENT);
        logToggle.setPadding(Ui.dp(this, 12), Ui.dp(this, 6), Ui.dp(this, 12), Ui.dp(this, 6));
        logToggle.setOnClickListener(v -> {
            showLog = !showLog;
            logToggle.setText(showLog ? R.string.boot_hide_log : R.string.boot_show_log);
            bootLog.setVisibility(showLog ? View.VISIBLE : View.GONE);
        });
        bootPanel.addView(logToggle);
        bootLog = Ui.text(this, "", 10, 0xffb0b0b0);
        bootLog.setTypeface(Typeface.MONOSPACE);
        bootLog.setGravity(Gravity.BOTTOM);
        bootLog.setMaxLines(30);
        bootLog.setVisibility(View.GONE);
        bootPanel.addView(bootLog, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        root.addView(bootPanel, new FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER));

        keyBar = new KeyBar(this);
        keyBar.setVisibility(View.GONE);
        root.addView(keyBar, new FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM));
        View kb = cornerButton("⌨", getString(R.string.menu_keyboard), v -> display.toggleKeyboard());
        View more = cornerButton("⋯", getString(R.string.menu_button), v -> menu());
        root.addView(kb, cornerPlace(1));
        root.addView(more, cornerPlace(0));
        floating.add(keyBar);
        floating.add(kb);
        floating.add(more);
        // The soft keyboard goes over the display, which keeps its size (resizing it as the keyboard
        // comes and goes was slow); the key bar and the corner buttons ride above the keyboard. The
        // menu's "Fit screen" puts the display above the keyboard when wanted.
        getWindow().setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_NOTHING | WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_HIDDEN);
        // The keyboard's insets reach the views only when the window does not fit itself to them (with
        // it fitting, adjustNothing ate them, and nothing above moved).
        getWindow().setDecorFitsSystemWindows(false);
        root.setOnApplyWindowInsetsListener((v, insets) -> {
            int ime = insets.isVisible(WindowInsets.Type.ime()) ? insets.getInsets(WindowInsets.Type.ime()).bottom : 0;
            if (ime != imeBottom) {
                imeBottom = ime;
                for (View f : floating) f.setTranslationY(-ime);
                root.post(this::panAboveKeyboard);
            }
            return insets;
        });
        setContentView(root);
        display.requestFocus();
        hideBars();
        requestMicPermissionIfNeeded();
        start();
    }

    private void requestMicPermissionIfNeeded() {
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            android.content.SharedPreferences p = getSharedPreferences("session", MODE_PRIVATE);
            if (!p.getBoolean("askedMic", false)) {
                p.edit().putBoolean("askedMic", true).apply();
                requestPermissions(new String[] {Manifest.permission.RECORD_AUDIO}, REQ_AUDIO);
            }
        }
    }

    /** Schedules a debounced guest display resize when the host window dimensions change (ignoring IME). */
    private void maybeScheduleResize(int w, int h) {
        if (w < 100 || h < 100 || mac == null || !mac.adaptiveDisplay || mac.screen == Machines.SCREEN_WIDE) return;
        WindowInsets insets = root.getRootWindowInsets();
        if (insets != null && insets.isVisible(WindowInsets.Type.ime())) return;
        if (Math.abs(w - lastWinW) < 16 && Math.abs(h - lastWinH) < 16) return;
        lastWinW = w;
        lastWinH = h;
        main.removeCallbacks(pendingResize);
        main.postDelayed(pendingResize, RESIZE_DEBOUNCE_MS);
    }

    private void applyAdaptiveResize() {
        if (ended || mac == null || !mac.adaptiveDisplay || mac.screen == Machines.SCREEN_WIDE) return;
        if (!Native.running() || lastWinW < 100 || lastWinH < 100) return;
        int[] target = Machines.screenSizeForWindow(this, mac.screen, lastWinW, lastWinH);
        if (target[0] == macW && target[1] == macH) return;
        resizeGuestTo(target[0], target[1], target[2], target[3]);
    }

    private void resizeGuestTo(int w, int h, int wMm, int hMm) {
        w = Math.max(320, Math.min(4096, w & ~63)); // a multiple of 64: see Machines.screenSizeForWindow
        h = Math.max(240, Math.min(4096, h & ~7));
        macW = w;
        macH = h;
        display.macW = w;
        display.macH = h;
        try {
            Files.write(new File(getFilesDir(), "screen").toPath(), (macW + "x" + macH).getBytes(StandardCharsets.UTF_8));
        } catch (Exception ignored) {
        }
        Native.resizeDisplay(w, h, wMm, hMm);
        root.requestLayout();
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        hideBars();
        if (root != null) root.requestLayout();
    }

    /** A small, faint round button in the bottom corner. */
    private TextView cornerButton(String glyph, String what, View.OnClickListener click) {
        TextView b = new TextView(this);
        b.setText(glyph);
        b.setTextSize(20);
        b.setTextColor(0xffffffff);
        b.setGravity(Gravity.CENTER);
        android.graphics.drawable.GradientDrawable bg = new android.graphics.drawable.GradientDrawable();
        bg.setShape(android.graphics.drawable.GradientDrawable.OVAL);
        bg.setColor(0x80333333);
        b.setBackground(bg);
        b.setAlpha(0.75f);
        b.setContentDescription(what);
        b.setFocusable(false); // keys stay with the display
        b.setOnClickListener(v -> {
            KeyBar.flash(v);
            click.onClick(v);
        });
        return b;
    }

    /** The {@code i}th corner button's place, counted from the right. */
    private FrameLayout.LayoutParams cornerPlace(int i) {
        int size = Ui.dp(this, 42), margin = size / 4;
        FrameLayout.LayoutParams p = new FrameLayout.LayoutParams(size, size, Gravity.BOTTOM | Gravity.END);
        p.setMargins(margin, margin, margin + i * (size + margin), margin);
        return p;
    }

    /**
     * With the soft keyboard open, the display slides up (it keeps its size: resizing is slow) as far
     * as it takes for the Mac's pointer, where the text being typed usually is, and a little below it
     * to show above the keyboard and the key bar; with the keyboard closed, back down.
     */
    private void panAboveKeyboard() {
        float shift = 0;
        if (imeBottom > 0 && display.getHeight() > 0) {
            int visible = root.getHeight() - imeBottom - (keyBar.getVisibility() == View.VISIBLE ? keyBar.getHeight() : 0);
            float pointer = display.getTop() + (float) display.pointerMacY * display.getHeight() / Math.max(1, display.macH);
            float want = pointer + Ui.dp(this, 96) - visible;
            float most = display.getBottom() - visible;
            shift = Math.max(0, Math.min(want, most));
        }
        display.animate().translationY(-shift).setDuration(180).start();
    }

    /** The display in the Mac's screen's shape, as large as it fits above the key bar. */
    private void fit(int w, int h) {
        h -= fittedAboveIme;
        if (keyBar != null && keyBar.getVisibility() == View.VISIBLE) h -= keyBar.getHeight();
        int dw = w, dh = (int) ((long) w * macH / macW);
        if (dh > h) {
            dh = h;
            dw = (int) ((long) h * macW / macH);
        }
        // Within 3% of the space's shape (rounding of the Mac's screen size): fill it, no thin bars.
        if (w - dw <= w * 3 / 100 && h - dh <= h * 3 / 100) {
            dw = w;
            dh = h;
        }
        FrameLayout.LayoutParams p = (FrameLayout.LayoutParams) display.getLayoutParams();
        int gravity = fittedAboveIme > 0 || keyBar != null && keyBar.getVisibility() == View.VISIBLE ? Gravity.TOP | Gravity.CENTER_HORIZONTAL : Gravity.CENTER;
        if (p.width != dw || p.height != dh || p.gravity != gravity) {
            p.width = dw;
            p.height = dh;
            p.gravity = gravity;
            display.setLayoutParams(p);
        }
    }

    /**
     * The menu's "Fit screen": the display fitted to what is visible now (above the keyboard when it
     * is open, else the whole window), and with adaptive display on, the Mac's screen resized to that
     * shape. Nothing else moves the display when the keyboard comes or goes.
     */
    private void fitScreen() {
        fittedAboveIme = imeBottom;
        root.requestLayout();
        root.post(this::panAboveKeyboard); /* fitted above it: no need to slide */
        if (mac != null && mac.adaptiveDisplay && mac.screen != Machines.SCREEN_WIDE && Native.running()) {
            int w = root.getWidth(), h = root.getHeight() - fittedAboveIme
                - (keyBar.getVisibility() == View.VISIBLE ? keyBar.getHeight() : 0);
            if (w >= 100 && h >= 100) {
                int[] target = Machines.screenSizeForWindow(this, mac.screen, w, h);
                if (target[0] != macW || target[1] != macH) resizeGuestTo(target[0], target[1], target[2], target[3]);
            }
        }
        android.widget.Toast.makeText(this, fittedAboveIme > 0 ? R.string.fit_above_keyboard : R.string.fit_whole_window,
            android.widget.Toast.LENGTH_SHORT).show();
    }

    private void hideBars() {
        WindowInsetsController c = getWindow().getInsetsController();
        if (c != null) {
            c.hide(WindowInsets.Type.statusBars() | WindowInsets.Type.navigationBars());
            c.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
        }
    }

    private File machineDir() {
        String extra = getIntent().getStringExtra("dir");
        if (extra != null) return new File(extra);
        java.util.List<Machines.Mac> all = Machines.all(this);
        return all.isEmpty() ? new File(getFilesDir(), "machines/Mac") : all.get(0).dir;
    }

    /** Starts the Mac with its settings (the extras override them). */
    private void start() {
        mac = Machines.load(this, machineDir());
        android.graphics.Rect bounds = getWindowManager().getCurrentWindowMetrics().getBounds();
        lastWinW = bounds.width();
        lastWinH = bounds.height();
        int[] screen = Machines.screenSize(this, mac.screen, mac.adaptiveDisplay);
        Intent in = getIntent();
        display.mode = in.getIntExtra("touch", mac.touch);
        display.reverseScroll = mac.reverseScroll;
        display.speed = mac.trackpadPercent / 100f;
        if (startedAt == 0) startedAt = System.currentTimeMillis();
        if (Native.state() != Native.NOT_STARTED) {
            // This process already runs the Mac (the activity was made again): its screen is the one it started with.
            readScreen();
            showState();
            return;
        }
        String problem = mac.problem(this);
        if (problem != null) {
            stopped(getString(R.string.home_cannot_start, problem));
            return;
        }
        macW = screen[0];
        macH = screen[1];
        display.macW = macW;
        display.macH = macH;
        root.requestLayout();
        int ram = in.getIntExtra("ram", mac.ramMb);
        String args = in.getStringExtra("bootArgs");
        String gpu = in.getStringExtra("gpu");
        String gpuLib = gpu == null ? new File(getApplicationInfo().nativeLibraryDir, "libreims_vgpu.so").getAbsolutePath() : ("none".equals(gpu) ? "" : gpu);
        try {
            Files.write(Machines.runningFile(this).toPath(), mac.dir.getAbsolutePath().getBytes(StandardCharsets.UTF_8));
            Files.write(new File(getFilesDir(), "screen").toPath(), (macW + "x" + macH).getBytes(StandardCharsets.UTF_8));
        } catch (Exception ignored) {
        }
        MacService.start(this, mac.name);
        Native.setEnv("HAYATE_CPUS=" + mac.cpus); // the Mac's CPU cores (an intent's env below may still change it)
        // Apply selected custom Vulkan driver (e.g. Mesa Turnip via libadrenotools), if configured.
        String drvEnv = GpuDrivers.envForDriver(this, mac.gpuDriverId);
        if (drvEnv != null) Native.setEnv(drvEnv);
        String env = in.getStringExtra("env");
        if (env != null) Native.setEnv(env);
        int rc = Native.start(mac.dir.getAbsolutePath(), ram, args != null ? args : mac.bootArgs(), gpuLib, screen[0], screen[1], screen[2], screen[3]);
        if (rc == -2) {
            stopped(getString(R.string.boot_missing_files, mac.dir.getAbsolutePath()));
            return;
        }
        showState();
    }

    /** The screen size this process's Mac currently uses. */
    private void readScreen() {
        try {
            String[] s = new String(Files.readAllBytes(new File(getFilesDir(), "screen").toPath()), StandardCharsets.UTF_8).trim().split("x");
            macW = Integer.parseInt(s[0]);
            macH = Integer.parseInt(s[1]);
        } catch (Exception ignored) {
        }
        display.macW = macW;
        display.macH = macH;
        root.requestLayout();
    }

    /** The boot panel until macOS draws, the state twice a second. */
    private void showState() {
        if (ended) return;
        int s = Native.state();
        long secs = (System.currentTimeMillis() - startedAt) / 1000;
        switch (s) {
            case Native.RUNNING:
                if (Native.frames() > 0) {
                    bootPanel.setVisibility(View.GONE);
                } else {
                    bootPanel.setVisibility(View.VISIBLE);
                    bootTitle.setText(getString(R.string.boot_starting, mac.name, secs));
                    if (showLog) bootLog.setText(Native.console(30));
                }
                break;
            case Native.RESET:
                restart();
                return;
            case Native.SHUT_DOWN:
                stopped(getString(R.string.boot_shut_down, mac.name));
                return;
            case Native.STOPPED:
                stopped(getString(R.string.boot_engine_stopped, Native.console(8)));
                return;
            default:
                break;
        }
        main.removeCallbacks(tick);
        main.postDelayed(tick, 500);
    }

    private final Runnable tick = this::showState;

    /** The Mac is off: say why, and offer the home screen, which ends this process (one Mac each). */
    private void stopped(String why) {
        if (ended) return;
        ended = true;
        Machines.runningFile(this).delete();
        bootPanel.setVisibility(View.VISIBLE);
        bootTitle.setText(why);
        bootPanel.getChildAt(1).setVisibility(View.GONE);
        TextView home = Ui.pill(this, getString(R.string.boot_go_home), true, v -> goHome(true));
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        lp.topMargin = Ui.dp(this, 16);
        bootPanel.addView(home, 2, lp);
    }

    /**
     * The guest reset the machine (macOS restarting, or iBoot applying an update): the engine holds
     * one machine per process, so the Mac starts again in a new process.
     */
    private void restart() {
        if (ended) return;
        ended = true;
        android.content.SharedPreferences p = getSharedPreferences("session", MODE_PRIVATE);
        long now = System.currentTimeMillis();
        int resets = now - p.getLong("lastReset", 0) < 60_000 ? p.getInt("resets", 0) + 1 : 1;
        p.edit().putLong("lastReset", now).putInt("resets", resets).commit();
        if (resets > 5) {
            ended = false;
            stopped(getString(R.string.boot_restart_loop, resets - 1));
            return;
        }
        bootTitle.setText(R.string.boot_restarting);
        Intent again = new Intent(getIntent()).setClass(this, MainActivity.class)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TASK);
        startActivity(again);
        Runtime.getRuntime().exit(0);
    }

    /** The home screen; with {@code end}, this session's process too (its Mac is off). */
    private void goHome(boolean end) {
        startActivity(new Intent(this, HomeActivity.class).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
        if (end) {
            finishAndRemoveTask();
            android.os.Process.killProcess(android.os.Process.myPid());
        }
    }

    @Override
    public void onBackPressed() {
        if (sessionMenu != null && sessionMenu.showing()) {
            sessionMenu.hide();
            return;
        }
        if (keyBar.getVisibility() == View.VISIBLE) {
            setKeyBar(false);
            return;
        }
        goHome(ended); // a running Mac keeps running; Home's "Open" comes back to it
    }

    private void setKeyBar(boolean on) {
        keyBar.setVisibility(on ? View.VISIBLE : View.GONE);
        root.requestLayout();
    }

    private SessionMenu sessionMenu;

    private void menu() {
        if (sessionMenu == null) sessionMenu = new SessionMenu(this, root);
        if (sessionMenu.showing()) {
            sessionMenu.hide();
            return;
        }
        String name = mac != null ? mac.name : "Mac";
        String touch = getString(display.mode == Machines.TOUCH_DIRECT ? R.string.touch_direct : R.string.touch_trackpad);
        sessionMenu.show(name, startedAt, !ended && Native.running(), touch, new SessionMenu.Actions() {
            @Override
            public void keyboard() {
                display.toggleKeyboard();
            }

            @Override
            public void keyBar() {
                setKeyBar(keyBar.getVisibility() != View.VISIBLE);
            }

            @Override
            public void fitScreen() {
                MainActivity.this.fitScreen();
            }

            @Override
            public void touchMode() {
                display.mode = display.mode == Machines.TOUCH_DIRECT ? Machines.TOUCH_TRACKPAD : Machines.TOUCH_DIRECT;
                if (mac != null) {
                    mac.touch = display.mode;
                    Machines.save(MainActivity.this, mac);
                }
                android.widget.Toast.makeText(MainActivity.this,
                    display.mode == Machines.TOUCH_DIRECT ? R.string.touch_direct : R.string.touch_trackpad,
                    android.widget.Toast.LENGTH_SHORT).show();
            }

            @Override
            public void settings() {
                if (mac != null) startActivity(new Intent(MainActivity.this, MacSettingsActivity.class)
                    .putExtra("dir", mac.dir.getAbsolutePath()).putExtra("running", !ended));
            }

            @Override
            public void home() {
                goHome(ended);
            }

            @Override
            public void shutDown() {
                shuttingDown = true;
                Native.powerButton();
            }

            @Override
            public void forceStop() {
                new AlertDialog.Builder(MainActivity.this, android.R.style.Theme_DeviceDefault_Dialog_Alert)
                    .setTitle(getString(R.string.dialog_force_stop_title, name))
                    .setMessage(R.string.dialog_force_stop_message)
                    .setPositiveButton(R.string.menu_force_stop, (d, w) -> {
                        Machines.runningFile(MainActivity.this).delete();
                        goHome(true);
                    })
                    .setNegativeButton(R.string.dialog_cancel, null)
                    .show();
            }
        });
    }

    @Override
    protected void onNewIntent(Intent in) {
        super.onNewIntent(in);
        if ("dev.hayate.android.POWER".equals(in.getAction())) Native.powerButton();
        if ("dev.hayate.android.RESIZE".equals(in.getAction())) {
            int w = in.getIntExtra("width", 0);
            int h = in.getIntExtra("height", 0);
            int wMm = in.getIntExtra("widthMm", 0);
            int hMm = in.getIntExtra("heightMm", 0);
            if (w >= 320 && h >= 240) resizeGuestTo(w, h, wMm, hMm);
        }
        if ("dev.hayate.android.KEY".equals(in.getAction())) {
            int code = in.getIntExtra("code", 0);
            if (code > 0) {
                if (in.hasExtra("down")) {
                    Native.key(code, in.getBooleanExtra("down", true));
                } else {
                    Keys.chord(code);
                }
            }
            String knob = in.getStringExtra("knob"); // "HV_NAME=value": an engine knob changed while running (test builds; flushes the JIT)
            if (knob != null && knob.indexOf('=') > 0) {
                try {
                    int r = Native.knob(knob.substring(0, knob.indexOf('=')), Integer.parseInt(knob.substring(knob.indexOf('=') + 1).trim()));
                    android.util.Log.i("Hamachi", "knob " + knob + (r != 0 ? " set" : " unknown"));
                } catch (NumberFormatException ignored) {
                }
            }
            if (in.hasExtra("px")) display.pointerAt(in.getIntExtra("px", 0), in.getIntExtra("py", 0)); // test builds
            if (in.hasExtra("ime")) { // show or hide the soft keyboard, as its button does (test builds)
                if (in.getBooleanExtra("ime", true) != display.keyboardShown()) display.toggleKeyboard();
            }
            String text = in.getStringExtra("text"); // typed as the on-screen keyboard types (test builds)
            if (text != null) for (int i = 0; i < text.length(); i++) Keys.type(text.charAt(i));
            String keys = in.getStringExtra("keys");
            if (keys != null) {
                for (String chord : keys.split(",")) {
                    String[] parts = chord.trim().split("[+]");
                    int[] codes = new int[parts.length];
                    try {
                        for (int i = 0; i < parts.length; i++) codes[i] = Integer.parseInt(parts[i].trim());
                    } catch (NumberFormatException e) {
                        continue;
                    }
                    Keys.chord(codes);
                }
            }
        }
    }

    @Override
    public void surfaceCreated(SurfaceHolder h) {
        Native.setSurface(h.getSurface());
    }

    @Override
    public void surfaceChanged(SurfaceHolder h, int format, int w, int hgt) {
        Native.setSurface(h.getSurface());
    }

    @Override
    public void surfaceDestroyed(SurfaceHolder h) {
        Native.setSurface(null);
    }

    @Override
    public void onWindowFocusChanged(boolean focus) {
        super.onWindowFocusChanged(focus);
        if (focus) hideBars();
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (mac != null) {
            // Settings may have changed while away (input & adaptive display apply at once).
            Machines.Mac now = Machines.load(this, mac.dir);
            display.reverseScroll = now.reverseScroll;
            display.speed = now.trackpadPercent / 100f;
            display.mode = now.touch;
            mac.name = now.name;
            mac.screen = now.screen;
            mac.adaptiveDisplay = now.adaptiveDisplay;
            mac.gpuDriverId = now.gpuDriverId;
            if (mac.adaptiveDisplay && mac.screen != Machines.SCREEN_WIDE && root.getWidth() > 0 && root.getHeight() > 0) {
                lastWinW = root.getWidth();
                lastWinH = root.getHeight();
                applyAdaptiveResize();
            }
        }
    }

    @Override
    public boolean dispatchKeyEvent(KeyEvent e) {
        return macKey(e) || super.dispatchKeyEvent(e);
    }

    /** A key for the Mac, if it is one it has (Back and the volume keys stay Android's): true when it went there. */
    static boolean macKey(KeyEvent e) {
        int kc = e.getKeyCode();
        if (kc == KeyEvent.KEYCODE_BACK || kc == KeyEvent.KEYCODE_VOLUME_UP || kc == KeyEvent.KEYCODE_VOLUME_DOWN) return false;
        int code = Keys.code(e);
        if (code == 0 || !Native.running()) return false;
        Keys.endShiftRun();
        if (e.getAction() == KeyEvent.ACTION_DOWN && e.getRepeatCount() == 0) Native.key(code, true);
        else if (e.getAction() == KeyEvent.ACTION_UP) Native.key(code, false);
        return true; // repeats: the Mac repeats on its own
    }
}
