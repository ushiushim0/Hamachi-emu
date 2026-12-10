package dev.hayate.android;

import android.os.Handler;
import android.os.Looper;
import android.util.SparseIntArray;
import android.view.KeyCharacterMap;
import android.view.KeyEvent;

/** Android keys and typed characters as the Linux input codes the engine takes (a US layout). */
final class Keys {
    static final int SHIFT = 42, CTRL = 29, ALT = 56, META = 125, ENTER = 28, BACKSPACE = 14, TAB = 15, ESC = 1, SPACE = 57;
    static final int UP = 103, DOWN = 108, LEFT = 105, RIGHT = 106;

    private static final SparseIntArray CODES = new SparseIntArray();

    private static void put(int android, int linux) {
        CODES.put(android, linux);
    }

    static {
        int[] letters = {30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44};
        for (int i = 0; i < 26; i++) put(KeyEvent.KEYCODE_A + i, letters[i]);
        put(KeyEvent.KEYCODE_0, 11);
        for (int i = 1; i <= 9; i++) put(KeyEvent.KEYCODE_0 + i, 1 + i);
        put(KeyEvent.KEYCODE_ENTER, ENTER);
        put(KeyEvent.KEYCODE_NUMPAD_ENTER, ENTER);
        put(KeyEvent.KEYCODE_DEL, BACKSPACE);
        put(KeyEvent.KEYCODE_FORWARD_DEL, 111);
        put(KeyEvent.KEYCODE_TAB, TAB);
        put(KeyEvent.KEYCODE_SPACE, SPACE);
        put(KeyEvent.KEYCODE_ESCAPE, ESC);
        put(KeyEvent.KEYCODE_MINUS, 12);
        put(KeyEvent.KEYCODE_EQUALS, 13);
        put(KeyEvent.KEYCODE_LEFT_BRACKET, 26);
        put(KeyEvent.KEYCODE_RIGHT_BRACKET, 27);
        put(KeyEvent.KEYCODE_BACKSLASH, 43);
        put(KeyEvent.KEYCODE_SEMICOLON, 39);
        put(KeyEvent.KEYCODE_APOSTROPHE, 40);
        put(KeyEvent.KEYCODE_GRAVE, 41);
        put(KeyEvent.KEYCODE_COMMA, 51);
        put(KeyEvent.KEYCODE_PERIOD, 52);
        put(KeyEvent.KEYCODE_SLASH, 53);
        put(KeyEvent.KEYCODE_SHIFT_LEFT, SHIFT);
        put(KeyEvent.KEYCODE_SHIFT_RIGHT, 54);
        put(KeyEvent.KEYCODE_CTRL_LEFT, CTRL);
        put(KeyEvent.KEYCODE_CTRL_RIGHT, 97);
        put(KeyEvent.KEYCODE_ALT_LEFT, ALT); // Option
        put(KeyEvent.KEYCODE_ALT_RIGHT, 100);
        put(KeyEvent.KEYCODE_META_LEFT, META); // Command
        put(KeyEvent.KEYCODE_META_RIGHT, 126);
        put(KeyEvent.KEYCODE_CAPS_LOCK, 58);
        put(KeyEvent.KEYCODE_DPAD_UP, UP);
        put(KeyEvent.KEYCODE_DPAD_DOWN, DOWN);
        put(KeyEvent.KEYCODE_DPAD_LEFT, LEFT);
        put(KeyEvent.KEYCODE_DPAD_RIGHT, RIGHT);
        put(KeyEvent.KEYCODE_MOVE_HOME, 102);
        put(KeyEvent.KEYCODE_MOVE_END, 107);
        put(KeyEvent.KEYCODE_PAGE_UP, 104);
        put(KeyEvent.KEYCODE_PAGE_DOWN, 109);
        int[] f = {59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 87, 88};
        for (int i = 0; i < 12; i++) put(KeyEvent.KEYCODE_F1 + i, f[i]);
    }

    /** The Linux code of an Android key, or 0. */
    static int code(int androidKey) {
        return CODES.get(androidKey, 0);
    }

    /** The Linux code of a key event, or 0: a physical keyboard's scan code already is one. */
    static int code(KeyEvent e) {
        if (e.getDeviceId() != KeyCharacterMap.VIRTUAL_KEYBOARD && e.getScanCode() > 0 && e.getScanCode() < 0x100) return e.getScanCode();
        return code(e.getKeyCode());
    }

    private static final String PLAIN = "abcdefghijklmnopqrstuvwxyz1234567890-=[]\\;',./` ";
    private static final String SHIFTED = "ABCDEFGHIJKLMNOPQRSTUVWXYZ!@#$%^&*()_+{}|:\"<>?~";
    private static final int[] PLAIN_CODES = {
        30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44,
        2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 26, 27, 43, 39, 40, 51, 52, 53, 41, 57};
    private static final int[] SHIFTED_CODES = {
        30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44,
        2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 26, 27, 43, 39, 40, 51, 52, 53, 41};

    /** Types one character: its key, with Shift where the US layout needs it. False if it has none. */
    static boolean type(char c) {
        if (c == '\n') {
            tap(ENTER, false);
            return true;
        }
        int i = PLAIN.indexOf(c);
        if (i >= 0) {
            tap(PLAIN_CODES[i], false);
            return true;
        }
        i = SHIFTED.indexOf(c);
        if (i >= 0) {
            if (sticky.isEmpty()) shifted(SHIFTED_CODES[i]);
            else tap(SHIFTED_CODES[i], true);
            return true;
        }
        return false;
    }

    /*
     * Typed capitals and symbols in a row share one press of Shift: a press for each would be
     * Shift pressed again and again, and macOS turns Sticky Keys on after five (Shift then stays
     * locked). The Shift is let go at the next other key, click or scroll, or after a short pause.
     */
    private static final Handler main = new Handler(Looper.getMainLooper());
    private static boolean shiftRun;
    private static final Runnable endRun = Keys::endShiftRun;

    private static void shifted(int code) {
        if (!shiftRun) {
            Native.key(SHIFT, true);
            shiftRun = true;
        }
        Native.key(code, true);
        Native.key(code, false);
        main.removeCallbacks(endRun);
        main.postDelayed(endRun, 250);
    }

    /** Lets go of the Shift typed capitals hold, before any other input. */
    static void endShiftRun() {
        if (!shiftRun) return;
        shiftRun = false;
        main.removeCallbacks(endRun);
        Native.key(SHIFT, false);
    }

    static void mouseButton(int button, boolean down) {
        endShiftRun();
        Native.mouseButton(button, down);
    }

    static void wheel(int vertical, int horizontal) {
        endShiftRun();
        Native.wheel(vertical, horizontal);
    }

    /** Modifiers held for the next key (the special-key bar's ⌘ ⌥ ⌃ ⇧), as Linux codes; cleared once used. */
    static final java.util.LinkedHashSet<Integer> sticky = new java.util.LinkedHashSet<>();
    /** Told when {@link #sticky} changes (the bar redraws its toggles). */
    static Runnable stickyChanged;

    static void tap(int code, boolean shift) {
        endShiftRun();
        Integer[] mods = sticky.toArray(new Integer[0]);
        for (int m : mods) Native.key(m, true);
        boolean addShift = shift && !sticky.contains(SHIFT);
        if (addShift) Native.key(SHIFT, true);
        Native.key(code, true);
        Native.key(code, false);
        if (addShift) Native.key(SHIFT, false);
        for (int i = mods.length - 1; i >= 0; i--) Native.key(mods[i], false);
        if (mods.length > 0) {
            sticky.clear();
            if (stickyChanged != null) stickyChanged.run();
        }
    }

    /** A chord: the keys down in order, then up in reverse (e.g. Command-Space). */
    static void chord(int... codes) {
        endShiftRun();
        for (int c : codes) Native.key(c, true);
        for (int i = codes.length - 1; i >= 0; i--) Native.key(codes[i], false);
    }

    private Keys() {}
}
