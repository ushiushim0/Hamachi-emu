package dev.hayate.android;

import android.content.Context;
import android.view.Gravity;
import android.view.HapticFeedbackConstants;
import android.widget.HorizontalScrollView;
import android.widget.LinearLayout;
import android.widget.TextView;

import java.util.ArrayList;
import java.util.List;

/**
 * The special keys a phone's keyboard lacks, as a strip: ⌘ ⌥ ⌃ ⇧ held for the next key (tap again
 * to let go), Esc, Tab, arrows, Delete, and common chords (Spotlight, app switcher, copy, paste...).
 */
final class KeyBar extends HorizontalScrollView {
    private final List<TextView> mods = new ArrayList<>();
    private final List<Integer> modCodes = new ArrayList<>();

    KeyBar(Context c) {
        super(c);
        setHorizontalScrollBarEnabled(false);
        setBackgroundColor(0xe6141518);
        LinearLayout row = new LinearLayout(c);
        row.setGravity(Gravity.CENTER_VERTICAL);
        row.setPadding(Ui.dp(c, 6), Ui.dp(c, 5), Ui.dp(c, 6), Ui.dp(c, 5));
        addView(row);
        mod(row, "⌘", Keys.META);
        mod(row, "⌥", Keys.ALT);
        mod(row, "⌃", Keys.CTRL);
        mod(row, "⇧", Keys.SHIFT);
        key(row, "esc", () -> Keys.tap(Keys.ESC, false));
        key(row, "tab", () -> Keys.tap(Keys.TAB, false));
        key(row, "←", () -> Keys.tap(Keys.LEFT, false));
        key(row, "↑", () -> Keys.tap(Keys.UP, false));
        key(row, "↓", () -> Keys.tap(Keys.DOWN, false));
        key(row, "→", () -> Keys.tap(Keys.RIGHT, false));
        key(row, "⌦", () -> Keys.tap(111, false));
        key(row, "Spotlight", () -> Keys.chord(Keys.META, Keys.SPACE));
        key(row, "⌘Tab", () -> Keys.chord(Keys.META, Keys.TAB));
        key(row, c.getString(R.string.key_copy), () -> Keys.chord(Keys.META, 46));
        key(row, c.getString(R.string.key_paste), () -> Keys.chord(Keys.META, 47));
        key(row, c.getString(R.string.key_undo), () -> Keys.chord(Keys.META, 44));
        key(row, "⌘Q", () -> Keys.chord(Keys.META, 16));
        key(row, "⌘W", () -> Keys.chord(Keys.META, 17));
        key(row, c.getString(R.string.key_lang2), () -> Keys.tap(123 /* KEY_HANJA: HID Lang2 */, false));
        key(row, c.getString(R.string.key_lang1), () -> Keys.tap(122 /* KEY_HANGEUL: HID Lang1 */, false));
        Keys.stickyChanged = this::paint;
        paint();
    }

    private TextView button(LinearLayout row, String label) {
        Context c = getContext();
        TextView t = Ui.text(c, label, 15, Ui.TEXT);
        t.setGravity(Gravity.CENTER);
        t.setMinWidth(Ui.dp(c, 44));
        t.setPadding(Ui.dp(c, 12), Ui.dp(c, 8), Ui.dp(c, 12), Ui.dp(c, 8));
        t.setBackground(keyBackground(c, false));
        t.setFocusable(false);
        LinearLayout.LayoutParams p = new LinearLayout.LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT);
        p.rightMargin = Ui.dp(c, 6);
        row.addView(t, p);
        return t;
    }

    private void key(LinearLayout row, String label, Runnable r) {
        TextView t = button(row, label);
        t.setOnClickListener(v -> {
            v.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP);
            flash(v);
            r.run();
        });
    }

    /** A key's background: lighter while a finger is on it (the accent when {@code on}: a held modifier). */
    private static android.graphics.drawable.Drawable keyBackground(Context c, boolean on) {
        android.graphics.drawable.StateListDrawable s = new android.graphics.drawable.StateListDrawable();
        s.addState(new int[] {android.R.attr.state_pressed}, Ui.round(on ? 0xff7aa9ff : 0xff4a4e58, 9, c));
        s.addState(new int[] {}, Ui.round(on ? Ui.ACCENT : 0xff2a2c32, 9, c));
        return s;
    }

    /**
     * A tap seen: the key lights up in the accent colour and gives a little, then comes back, so a
     * quick tap shows it was taken even though the key went down and up at once.
     */
    static void flash(android.view.View v) {
        v.setBackgroundTintList(android.content.res.ColorStateList.valueOf(Ui.ACCENT));
        v.setBackgroundTintMode(android.graphics.PorterDuff.Mode.SRC_IN);
        v.animate().cancel();
        v.setScaleX(0.9f);
        v.setScaleY(0.9f);
        v.animate().scaleX(1f).scaleY(1f).setDuration(160).start();
        v.removeCallbacks((Runnable) v.getTag(R.id.flash_end));
        Runnable end = () -> v.setBackgroundTintList(null);
        v.setTag(R.id.flash_end, end);
        v.postDelayed(end, 180);
    }

    private void mod(LinearLayout row, String label, int code) {
        TextView t = button(row, label);
        mods.add(t);
        modCodes.add(code);
        t.setOnClickListener(v -> {
            v.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP);
            if (!Keys.sticky.remove(code)) Keys.sticky.add(code);
            flash(v);
            paint();
        });
    }

    private void paint() {
        Context c = getContext();
        for (int i = 0; i < mods.size(); i++) {
            boolean on = Keys.sticky.contains(modCodes.get(i));
            mods.get(i).setBackground(keyBackground(c, on));
            mods.get(i).setTextColor(on ? 0xffffffff : Ui.TEXT);
        }
    }
}
