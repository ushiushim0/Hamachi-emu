package dev.hayate.android;

import android.app.Activity;
import android.graphics.Typeface;
import android.os.Handler;
import android.os.Looper;
import android.text.TextUtils;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.widget.FrameLayout;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.TextView;

/**
 * The running Mac's session panel: flat sharp charcoal surface with borderless monochrome tiles
 * and hairline-separated power controls.
 */
final class SessionMenu {
    interface Actions {
        void keyboard();

        void keyBar();

        void fitScreen();

        void touchMode();

        void settings();

        void home();

        void suspend();

        void shutDown();

        void forceStop();
    }

    private final Activity a;
    private final FrameLayout root;
    private final Handler main = new Handler(Looper.getMainLooper());
    private FrameLayout shade;
    private TextView status;
    private long lastFrames = -1, lastAt;

    SessionMenu(Activity a, FrameLayout root) {
        this.a = a;
        this.root = root;
    }

    boolean showing() {
        return shade != null;
    }

    void hide() {
        if (shade == null) return;
        root.removeView(shade);
        shade = null;
        main.removeCallbacksAndMessages(null);
        lastFrames = -1;
    }

    /** {@code above}: pixels at the bottom the keyboard and key bar cover; {@code canFit}: the Mac's screen
     *  follows the window (with a fixed size, "Fit screen" has nothing to do and is greyed). */
    void show(String name, long startedAt, boolean running, int touchMode, int above, boolean canFit, Actions act) {
        hide();
        shade = new FrameLayout(a);
        shade.setBackgroundColor(0x40000000);
        shade.setOnClickListener(v -> hide());

        LinearLayout panel = new LinearLayout(a);
        panel.setOrientation(LinearLayout.VERTICAL);
        panel.setBackground(Ui.round((Ui.PAGE & 0x00ffffff) | 0xeb000000, 24));
        panel.setPadding(Ui.dp(a, 16), Ui.dp(a, 14), Ui.dp(a, 16), Ui.dp(a, 12));
        panel.setClickable(true);
        panel.setElevation(Ui.dp(a, 12));

        TextView title = Ui.text(a, name, 17, Ui.TEXT);
        title.setTypeface(Typeface.DEFAULT_BOLD);
        title.setLetterSpacing(-0.01f);
        panel.addView(title);

        status = Ui.tnum(Ui.text(a, a.getString(running ? R.string.menu_running : R.string.menu_stopped), 12.5f, running ? Ui.GOOD : Ui.DIM));
        status.setTypeface(Ui.medium());
        status.setPadding(0, Ui.dp(a, 2), 0, 0);
        panel.addView(status);

        int touchIcon = touchMode == Machines.TOUCH_TRACKPAD ? R.drawable.ic_trackpad
            : touchMode == Machines.TOUCH_NATIVE ? R.drawable.ic_touch : R.drawable.ic_pointer;
        String touchLabel = a.getString(Machines.touchLabelRes(touchMode));

        LinearLayout tiles = new LinearLayout(a);
        tiles.setPadding(0, Ui.dp(a, 12), 0, 0);
        tiles.addView(tile(R.drawable.ic_keyboard, a.getString(R.string.menu_keyboard), Ui.TEXT, v -> {
            hide();
            act.keyboard();
        }), tileParams(false));
        tiles.addView(tile(R.drawable.ic_command, a.getString(R.string.menu_special_keys), Ui.TEXT, v -> {
            hide();
            act.keyBar();
        }), tileParams(true));
        tiles.addView(tile(touchIcon, touchLabel, touchMode == Machines.TOUCH_NATIVE ? Ui.ACCENT : Ui.TEXT, v -> {
            hide();
            act.touchMode();
        }), tileParams(true));
        panel.addView(tiles);

        LinearLayout tiles2 = new LinearLayout(a);
        tiles2.setPadding(0, Ui.dp(a, 4), 0, Ui.dp(a, 12));
        View fit = tile(R.drawable.ic_fit_screen, a.getString(R.string.menu_fit_screen), Ui.TEXT, v -> {
            if (!canFit) {
                android.widget.Toast.makeText(a, R.string.menu_fit_fixed, android.widget.Toast.LENGTH_LONG).show();
                return;
            }
            hide();
            act.fitScreen();
        });
        if (!canFit) fit.setAlpha(0.35f);
        tiles2.addView(fit, tileParams(false));
        tiles2.addView(tile(R.drawable.ic_settings, a.getString(R.string.menu_settings), Ui.TEXT, v -> {
            hide();
            act.settings();
        }), tileParams(true));
        tiles2.addView(tile(R.drawable.ic_home, a.getString(R.string.menu_home), Ui.TEXT, v -> {
            hide();
            act.home();
        }), tileParams(true));
        panel.addView(tiles2);

        if (running) {
            Ui.spacer(panel, 12);
            LinearLayout rows = Ui.card(a);
            LinearLayout suspend = Ui.iconRow(a, R.drawable.ic_suspend, "", null, Ui.TEXT, false, v -> {
                hide();
                act.suspend();
            });
            android.text.SpannableStringBuilder words = new android.text.SpannableStringBuilder(a.getString(R.string.menu_suspend));
            int noteAt = words.append('\n').length();
            words.append(a.getString(R.string.menu_suspend_note));
            words.setSpan(new android.text.style.RelativeSizeSpan(0.8f), noteAt, words.length(), 0);
            words.setSpan(new android.text.style.ForegroundColorSpan(Ui.DIM), noteAt, words.length(), 0);
            ((TextView) suspend.getChildAt(1)).setText(words);
            if (Native.gpuFrames() > 0) Ui.addRow(rows, suspend); // not while it boots still
            Ui.addRow(rows, Ui.iconRow(a, R.drawable.ic_power, a.getString(R.string.menu_shutdown), null, Ui.TEXT, false, v -> {
                hide();
                act.shutDown();
            }));
            Ui.addRow(rows, Ui.iconRow(a, R.drawable.ic_warning, a.getString(R.string.menu_force_stop), null, Ui.BAD, false, v -> {
                hide();
                act.forceStop();
            }));
            panel.addView(rows);
        }

        // Above the keyboard and the dock; when that leaves too little height, it scrolls.
        android.widget.ScrollView box = new android.widget.ScrollView(a);
        box.setVerticalScrollBarEnabled(false);
        box.setOverScrollMode(View.OVER_SCROLL_NEVER);
        box.addView(panel);
        int w = Math.min(Ui.dp(a, 356), root.getWidth() - Ui.dp(a, 24));
        FrameLayout.LayoutParams lp = new FrameLayout.LayoutParams(w, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM | Gravity.END);
        lp.setMargins(Ui.dp(a, 12), Ui.dp(a, 12), Ui.dp(a, 14), Ui.dp(a, 62) + above);
        shade.addView(box, lp);
        shade.setAlpha(0f);
        root.addView(shade, new FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));
        shade.animate().alpha(1f).setDuration(100).start();
        if (running) tick(startedAt);
    }

    private void tick(long startedAt) {
        if (shade == null) return;
        long now = System.currentTimeMillis(), frames = Native.frames();
        long secs = Math.max(0, (now - startedAt) / 1000);
        String time = secs >= 3600 ? String.format(java.util.Locale.US, "%d:%02d:%02d", secs / 3600, secs / 60 % 60, secs % 60)
            : String.format(java.util.Locale.US, "%d:%02d", secs / 60, secs % 60);
        String fps = "";
        if (lastFrames >= 0 && now > lastAt) fps = String.format(java.util.Locale.US, " · %.0f fps", (frames - lastFrames) * 1000.0 / (now - lastAt));
        status.setText(a.getString(R.string.menu_status_format, time, fps));
        lastFrames = frames;
        lastAt = now;
        main.postDelayed(() -> tick(startedAt), 1000);
    }

    private View tile(int iconRes, String label, int iconTint, View.OnClickListener click) {
        LinearLayout t = new LinearLayout(a);
        t.setOrientation(LinearLayout.VERTICAL);
        t.setGravity(Gravity.CENTER);
        t.setPadding(Ui.dp(a, 6), Ui.dp(a, 13), Ui.dp(a, 6), Ui.dp(a, 11));
        t.setBackground(Ui.rippleFlat(Ui.SURFACE, Ui.RIPPLE_LIGHT));
        ImageView iv = Ui.icon(a, iconRes, 21, iconTint);
        t.addView(iv);
        TextView l = Ui.text(a, label, 11.5f, Ui.DIM);
        l.setTypeface(Ui.medium());
        l.setGravity(Gravity.CENTER);
        l.setSingleLine(true);
        l.setAutoSizeTextTypeUniformWithConfiguration(9, 12, 1, TypedValue.COMPLEX_UNIT_SP);
        l.setEllipsize(TextUtils.TruncateAt.END);
        l.setPadding(0, Ui.dp(a, 7), 0, 0);
        t.addView(l, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        t.setOnClickListener(click);
        return t;
    }

    private LinearLayout.LayoutParams tileParams(boolean gap) {
        LinearLayout.LayoutParams p = new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1);
        if (gap) p.leftMargin = Ui.dp(a, 4);
        return p;
    }
}
