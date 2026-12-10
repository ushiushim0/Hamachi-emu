package dev.hayate.android;

import android.app.Activity;
import android.graphics.Typeface;
import android.os.Handler;
import android.os.Looper;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;

/**
 * The running Mac's menu: a panel over the display with the Mac's name and how it runs (time, frames
 * per second), the keyboard, the special keys, the touch mode, its settings, home, and shutting it
 * down. Tapping outside closes it.
 */
final class SessionMenu {
    interface Actions {
        void keyboard();

        void keyBar();

        void fitScreen();

        void touchMode();

        void settings();

        void home();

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
    }

    void show(String name, long startedAt, boolean running, String touchLabel, Actions act) {
        hide();
        shade = new FrameLayout(a);
        shade.setBackgroundColor(0x66000000);
        shade.setOnClickListener(v -> hide());

        LinearLayout panel = new LinearLayout(a);
        panel.setOrientation(LinearLayout.VERTICAL);
        panel.setBackground(Ui.round(0xf21b1c20, 22, a));
        panel.setPadding(Ui.dp(a, 18), Ui.dp(a, 16), Ui.dp(a, 18), Ui.dp(a, 14));
        panel.setClickable(true); // taps inside do not close it
        panel.setElevation(Ui.dp(a, 12));

        TextView title = Ui.text(a, name, 18, Ui.TEXT);
        title.setTypeface(Typeface.DEFAULT_BOLD);
        panel.addView(title);
        status = Ui.text(a, a.getString(running ? R.string.menu_running : R.string.menu_stopped), 13, running ? Ui.GOOD : Ui.DIM);
        panel.addView(status);

        LinearLayout tiles = new LinearLayout(a);
        tiles.setPadding(0, Ui.dp(a, 14), 0, 0);
        tiles.addView(tile("⌨", a.getString(R.string.menu_keyboard), v -> {
            hide();
            act.keyboard();
        }), tileParams(false));
        tiles.addView(tile("⌘", a.getString(R.string.menu_special_keys), v -> {
            hide();
            act.keyBar();
        }), tileParams(true));
        tiles.addView(tile("☝", touchLabel, v -> {
            hide();
            act.touchMode();
        }), tileParams(true));
        panel.addView(tiles);
        LinearLayout tiles2 = new LinearLayout(a);
        tiles2.setPadding(0, Ui.dp(a, 10), 0, Ui.dp(a, 10));
        tiles2.addView(tile("⤢", a.getString(R.string.menu_fit_screen), v -> {
            hide();
            act.fitScreen();
        }), tileParams(false));
        tiles2.addView(tile("⚙", a.getString(R.string.menu_settings), v -> {
            hide();
            act.settings();
        }), tileParams(true));
        tiles2.addView(tile("⌂", a.getString(R.string.menu_home), v -> {
            hide();
            act.home();
        }), tileParams(true));
        panel.addView(tiles2);

        if (running) {
            LinearLayout rows = Ui.card(a);
            rows.setBackground(Ui.round(0xff25272c, 14, a));
            Ui.addRow(rows, Ui.row(a, a.getString(R.string.menu_shutdown), null, Ui.TEXT, v -> {
                hide();
                act.shutDown();
            }));
            Ui.addRow(rows, Ui.row(a, a.getString(R.string.menu_force_stop), null, Ui.BAD, v -> {
                hide();
                act.forceStop();
            }));
            panel.addView(rows);
            TextView hint = Ui.text(a, a.getString(R.string.menu_shutdown_hint), 12, Ui.FAINT);
            hint.setPadding(Ui.dp(a, 4), Ui.dp(a, 8), Ui.dp(a, 4), 0);
            panel.addView(hint);
        }

        int w = Math.min(Ui.dp(a, 360), root.getWidth() - Ui.dp(a, 24));
        FrameLayout.LayoutParams lp = new FrameLayout.LayoutParams(w, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM | Gravity.END);
        lp.setMargins(Ui.dp(a, 12), Ui.dp(a, 12), Ui.dp(a, 12), Ui.dp(a, 70));
        shade.addView(panel, lp);
        root.addView(shade, new FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));
        if (running) tick(startedAt);
    }

    /** Status once a second: how long it has run, and the frames shown in the last second. */
    private void tick(long startedAt) {
        if (shade == null) return;
        long now = System.currentTimeMillis(), frames = Native.frames();
        long secs = (now - startedAt) / 1000;
        String time = secs >= 3600 ? String.format(java.util.Locale.US, "%d:%02d:%02d", secs / 3600, secs / 60 % 60, secs % 60)
            : String.format(java.util.Locale.US, "%d:%02d", secs / 60, secs % 60);
        String fps = "";
        if (lastFrames >= 0 && now > lastAt) fps = String.format(java.util.Locale.US, " · %.0f fps", (frames - lastFrames) * 1000.0 / (now - lastAt));
        status.setText(a.getString(R.string.menu_status_format, time, fps));
        lastFrames = frames;
        lastAt = now;
        main.postDelayed(() -> tick(startedAt), 1000);
    }

    private View tile(String glyph, String label, View.OnClickListener click) {
        LinearLayout t = new LinearLayout(a);
        t.setOrientation(LinearLayout.VERTICAL);
        t.setGravity(Gravity.CENTER);
        t.setPadding(0, Ui.dp(a, 12), 0, Ui.dp(a, 10));
        android.graphics.drawable.StateListDrawable bg = new android.graphics.drawable.StateListDrawable();
        bg.addState(new int[] {android.R.attr.state_pressed}, Ui.round(0xff3a3d44, 14, a));
        bg.addState(new int[] {}, Ui.round(0xff25272c, 14, a));
        t.setBackground(bg);
        TextView g = Ui.text(a, glyph, 22, Ui.TEXT);
        g.setGravity(Gravity.CENTER);
        t.addView(g);
        TextView l = Ui.text(a, label, 12, Ui.DIM);
        l.setGravity(Gravity.CENTER);
        t.addView(l);
        t.setOnClickListener(click);
        return t;
    }

    private LinearLayout.LayoutParams tileParams(boolean gap) {
        LinearLayout.LayoutParams p = new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1);
        if (gap) p.leftMargin = Ui.dp(a, 10);
        return p;
    }
}
