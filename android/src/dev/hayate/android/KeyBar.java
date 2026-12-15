package dev.hayate.android;

import android.content.Context;
import android.graphics.drawable.Drawable;
import android.view.Gravity;
import android.view.HapticFeedbackConstants;
import android.widget.HorizontalScrollView;
import android.widget.LinearLayout;
import android.widget.TextView;

import java.util.ArrayList;
import java.util.List;

/**
 * Flat sharp modifier & shortcut key strip above the soft keyboard.
 */
final class KeyBar extends HorizontalScrollView {
    private final List<TextView> mods = new ArrayList<>();
    private final List<Integer> modCodes = new ArrayList<>();
    /** Called on every touch (the session screen brings its faded controls back). */
    Runnable wake;

    @Override
    public boolean dispatchTouchEvent(android.view.MotionEvent e) {
        if (wake != null) wake.run();
        return super.dispatchTouchEvent(e);
    }

    KeyBar(Context c) {
        super(c);
        setHorizontalScrollBarEnabled(false);
        setBackground(Ui.topHairline(0xb30a0d16, 0x40ffffff));

        LinearLayout row = new LinearLayout(c);
        row.setGravity(Gravity.CENTER_VERTICAL);
        row.setPadding(Ui.dp(c, 6), Ui.dp(c, 6), Ui.dp(c, 6), Ui.dp(c, 6));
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
        TextView t = Ui.text(c, label, 13.5f, Ui.TEXT);
        t.setTypeface(Ui.medium());
        t.setGravity(Gravity.CENTER);
        t.setMinWidth(Ui.dp(c, 40));
        t.setPadding(Ui.dp(c, 11), Ui.dp(c, 8), Ui.dp(c, 11), Ui.dp(c, 8));
        t.setBackground(keyBackground(false));
        t.setFocusable(false);
        LinearLayout.LayoutParams p = new LinearLayout.LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT);
        p.rightMargin = Ui.dp(c, 3);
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

    private static Drawable keyBackground(boolean on) {
        if (on) return Ui.rippleFlat(Ui.PRIMARY_BG, Ui.RIPPLE_DARK);
        return Ui.rippleFlat(Ui.CARD_ALT, Ui.RIPPLE_LIGHT);
    }

    static void flash(android.view.View v) {
        v.setBackgroundTintList(android.content.res.ColorStateList.valueOf(Ui.PRIMARY_BG));
        v.setBackgroundTintMode(android.graphics.PorterDuff.Mode.SRC_IN);
        v.removeCallbacks((Runnable) v.getTag(R.id.flash_end));
        Runnable end = () -> v.setBackgroundTintList(null);
        v.setTag(R.id.flash_end, end);
        v.postDelayed(end, 110);
    }

    private void mod(LinearLayout row, String label, int code) {
        TextView t = button(row, label);
        mods.add(t);
        modCodes.add(code);
        t.setOnClickListener(v -> {
            v.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP);
            if (!Keys.sticky.remove(code)) Keys.sticky.add(code);
            paint();
        });
    }

    private void paint() {
        for (int i = 0; i < mods.size(); i++) {
            boolean on = Keys.sticky.contains(modCodes.get(i));
            mods.get(i).setBackground(keyBackground(on));
            mods.get(i).setTextColor(on ? Ui.PRIMARY_FG : Ui.TEXT);
        }
    }
}
