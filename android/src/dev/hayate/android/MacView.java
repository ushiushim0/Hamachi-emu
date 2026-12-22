package dev.hayate.android;

import android.content.Context;
import android.text.InputType;
import android.view.HapticFeedbackConstants;
import android.view.InputDevice;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.SurfaceView;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputMethodManager;

/**
 * The Mac's display, and everything that reaches the Mac through it.
 *
 * <p>Direct touch ({@link Machines#TOUCH_DIRECT}): the pointer goes where a finger lands; a tap
 * clicks there, moving drags (the button held), a long press right-clicks, two fingers scroll, a
 * two-finger tap right-clicks and a three-finger tap shows or hides the keyboard.
 *
 * <p>Native touch ({@link Machines#TOUCH_NATIVE}): sends up to 10-finger USB HID Multi-Touch
 * Digitizer reports directly to macOS without moving the mouse cursor.
 *
 * <p>Trackpad ({@link Machines#TOUCH_TRACKPAD}): one finger moves the pointer, a tap clicks, a long
 * press then moving drags, two fingers scroll, a two-finger tap right-clicks, a three-finger tap
 * shows the keyboard. A gesture that has had two fingers never moves the pointer, and one finger's
 * first {@link #SETTLE_MS} ms of movement wait in case a second lands.
 *
 * <p>A mouse is captured on click (and hovered when uncaptured): its movement, buttons and wheel
 * go to the Mac. A stylus hovers and drags directly, with barrel-button right-click. A hardware
 * keyboard's keys go to the Mac before Android's own handling; the soft keyboard types US-layout
 * characters.
 */
final class MacView extends SurfaceView {
    private static final long SETTLE_MS = 70, LONG_PRESS_MS = 450, TAP_MS = 300, DOUBLE_TAP_MS = 450;
    private static final float SCROLL_STEP_DP = 14;

    /** The Mac's screen in pixels: touches map onto it. */
    int macW = 1920, macH = 1080;
    int mode = Machines.TOUCH_DIRECT;
    boolean reverseScroll;
    float speed = 1f;
    /** Called for a three-finger tap. */
    Runnable onKeyboard;

    private float lastX, lastY, startX, startY, scrollX, scrollY;
    private float heldX, heldY, smoothX, smoothY, residueX, residueY;
    private long downAt, lastAt;
    private int maxFingers;
    private boolean moved, dragging, longPressed;
    private int mouseButtons;
    private float mouseResidueX, mouseResidueY, wheelY, wheelX;
    /** Active stylus press button (-1 when up, 0 left, 1 right). */
    private int stylusButton = -1;
    /** Reusable buffers for native multi-touch HID digitizer frames (zero per-event allocation). */
    private final int[] touchIds = new int[10], touchXs = new int[10], touchYs = new int[10], touchStates = new int[10];
    /** The last tap (direct touch), so a double tap clicks twice at the same point. */
    private long lastTapAt;
    private int lastTapMacX, lastTapMacY;
    private float lastTapX, lastTapY;

    private final Runnable longPress = () -> {
        if (moved || maxFingers != 1) return;
        longPressed = true;
        performHapticFeedback(HapticFeedbackConstants.LONG_PRESS);
        if (mode == Machines.TOUCH_DIRECT) {
            click(1);
        } else {
            dragging = true;
            Keys.mouseButton(0, true);
        }
    };

    MacView(Context c) {
        super(c);
        setFocusable(true);
        setFocusableInTouchMode(true);
        setDefaultFocusHighlightEnabled(false);
    }

    /** Hardware keys, before Android's own handling (it would take the first arrow or Tab to leave touch mode). */
    @Override
    public boolean onKeyPreIme(int keyCode, KeyEvent e) {
        return MainActivity.macKey(e) || super.onKeyPreIme(keyCode, e);
    }

    private int macX(float x) {
        return Math.max(0, Math.min(macW - 1, Math.round(x * macW / Math.max(1, getWidth()))));
    }

    private int macY(float y) {
        return Math.max(0, Math.min(macH - 1, Math.round(y * macH / Math.max(1, getHeight()))));
    }

    private float dp(float v) {
        return v * getResources().getDisplayMetrics().density;
    }

    /**
     * Trackpad: the pointer moved by a finger's movement {@code dx, dy} (view pixels) over {@code dt}
     * ms. Slow movement is averaged over a few samples (touch positions wobble by about a pixel) and
     * moves the pointer at the screens' ratio; fast movement accelerates to 2.4 times it.
     */
    private void movePointer(float dx, float dy, long dt) {
        float ratio = getWidth() > 0 ? (float) macW / getWidth() : 1f;
        float v = (float) Math.hypot(dx, dy) / Math.max(dt, 1); // view px per ms
        float follow = v < 0.25f ? 0.35f : v < 0.8f ? 0.65f : 1f;
        smoothX += follow * (dx - smoothX);
        smoothY += follow * (dy - smoothY);
        float gain = speed * ratio * (1f + 1.4f * Math.min(1f, Math.max(0f, (v - 0.15f) / 1.2f)));
        float mx = smoothX * gain + residueX, my = smoothY * gain + residueY;
        int ix = (int) mx, iy = (int) my;
        residueX = mx - ix;
        residueY = my - iy;
        if (ix != 0 || iy != 0) pointerBy(ix, iy);
    }

    private static boolean isStylus(MotionEvent e) {
        if (e.getPointerCount() <= 0) return false;
        int t = e.getToolType(0);
        return t == MotionEvent.TOOL_TYPE_STYLUS || t == MotionEvent.TOOL_TYPE_ERASER;
    }

    private void sendNativeTouch(MotionEvent e) {
        int action = e.getActionMasked();
        int liftedIndex = action == MotionEvent.ACTION_POINTER_UP ? e.getActionIndex() : -1;
        int n = Math.min(e.getPointerCount(), touchIds.length);
        float w = Math.max(1, getWidth() - 1);
        float h = Math.max(1, getHeight() - 1);
        for (int i = 0; i < n; i++) {
            touchIds[i] = e.getPointerId(i) & 0xff;
            touchXs[i] = Math.max(0, Math.min(32767, Math.round(e.getX(i) * 32767f / w)));
            touchYs[i] = Math.max(0, Math.min(32767, Math.round(e.getY(i) * 32767f / h)));
            if (action == MotionEvent.ACTION_CANCEL) {
                touchStates[i] = 0; // tip=0, inRange=0, confidence=0 (palm/system cancel)
            } else if (action == MotionEvent.ACTION_UP || i == liftedIndex) {
                touchStates[i] = 4; // tip=0, inRange=0, confidence=1 (clean lift)
            } else {
                touchStates[i] = 7; // tip=1, inRange=1, confidence=1 (active contact)
            }
        }
        Native.touchFrame(touchIds, touchXs, touchYs, touchStates, n);
    }

    private boolean handleStylusTouch(MotionEvent e) {
        int action = e.getActionMasked();
        int x = macX(e.getX()), y = macY(e.getY());
        switch (action) {
            case MotionEvent.ACTION_DOWN:
                pointerTo(x, y);
                stylusButton = (e.getButtonState() & MotionEvent.BUTTON_STYLUS_PRIMARY) != 0 ? 1 : 0;
                Keys.mouseButton(stylusButton, true);
                break;
            case MotionEvent.ACTION_MOVE:
                pointerTo(x, y);
                break;
            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_CANCEL:
                pointerTo(x, y);
                if (stylusButton >= 0) {
                    Keys.mouseButton(stylusButton, false);
                    stylusButton = -1;
                }
                break;
        }
        return true;
    }

    @Override
    public boolean onHoverEvent(MotionEvent e) {
        if (!Native.running()) return super.onHoverEvent(e);
        if ((e.isFromSource(InputDevice.SOURCE_MOUSE) && !hasPointerCapture()) || isStylus(e)) {
            int action = e.getActionMasked();
            if (action == MotionEvent.ACTION_HOVER_MOVE || action == MotionEvent.ACTION_HOVER_ENTER) {
                pointerTo(macX(e.getX()), macY(e.getY()));
            }
            return true;
        }
        return super.onHoverEvent(e);
    }

    @Override
    public boolean onTouchEvent(MotionEvent e) {
        if (!Native.running()) return true;
        // Every movement as it comes, not once a screen refresh: Android otherwise keeps them for up to a frame.
        if (e.getActionMasked() == MotionEvent.ACTION_DOWN) requestUnbufferedDispatch(e);
        if (e.isFromSource(InputDevice.SOURCE_MOUSE)) {
            capture();
            mouseButtons(e.getButtonState());
            return true;
        }
        if (isStylus(e)) {
            return handleStylusTouch(e);
        }
        if (mode == Machines.TOUCH_NATIVE) {
            sendNativeTouch(e);
            return true;
        }
        int n = e.getPointerCount();
        long now = e.getEventTime();
        boolean direct = mode == Machines.TOUCH_DIRECT;
        switch (e.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
                lastX = startX = e.getX();
                lastY = startY = e.getY();
                downAt = lastAt = now;
                maxFingers = 1;
                moved = dragging = longPressed = false;
                scrollX = scrollY = heldX = heldY = smoothX = smoothY = 0;
                if (direct) {
                    // A second tap close to the first: the same point, so macOS sees a double click.
                    if (now - lastTapAt < DOUBLE_TAP_MS && Math.hypot(startX - lastTapX, startY - lastTapY) < dp(24)) {
                        pointerTo(lastTapMacX, lastTapMacY);
                    } else {
                        pointerTo(macX(startX), macY(startY));
                    }
                }
                postDelayed(longPress, LONG_PRESS_MS);
                break;
            case MotionEvent.ACTION_POINTER_DOWN:
                maxFingers = Math.max(maxFingers, n);
                removeCallbacks(longPress);
                heldX = heldY = 0; // a scroll after all: the first finger's movement is dropped
                lastX = average(e, true, -1);
                lastY = average(e, false, -1);
                if (!moved) {
                    startX = lastX;
                    startY = lastY;
                }
                lastAt = now;
                if (dragging) {
                    // A second finger ends a drag; the gesture scrolls from here.
                    Keys.mouseButton(0, false);
                    dragging = false;
                }
                if (direct) pointerTo(macX(lastX), macY(lastY)); // scroll what is under the fingers
                break;
            case MotionEvent.ACTION_MOVE: {
                float x = n > 1 ? average(e, true, -1) : e.getX(), y = n > 1 ? average(e, false, -1) : e.getY();
                float dx = x - lastX, dy = y - lastY;
                if (!moved && Math.hypot(x - startX, y - startY) > dp(8)) {
                    moved = true;
                    removeCallbacks(longPress);
                }
                if (maxFingers == 1) {
                    if (direct) {
                        if (moved && !dragging && !longPressed) {
                            // A drag: the button goes down where the finger landed.
                            dragging = true;
                            Keys.mouseButton(0, true);
                        }
                        if (dragging) pointerTo(macX(x), macY(y));
                    } else if (now - downAt < SETTLE_MS && !dragging) {
                        heldX += dx;
                        heldY += dy;
                    } else {
                        movePointer(dx + heldX, dy + heldY, now - lastAt);
                        heldX = heldY = 0;
                    }
                } else if (n == 2) {
                    // Natural scrolling: content follows the fingers.
                    float step = dp(SCROLL_STEP_DP);
                    scrollX += dx;
                    scrollY += dy;
                    int sy = (int) (scrollY / step), sx = (int) (scrollX / step);
                    if (sy != 0 || sx != 0) {
                        if (reverseScroll) Keys.wheel(-sy, sx);
                        else Keys.wheel(sy, -sx);
                        scrollY -= sy * step;
                        scrollX -= sx * step;
                    }
                }
                lastX = x;
                lastY = y;
                lastAt = now;
                break;
            }
            case MotionEvent.ACTION_POINTER_UP:
                lastX = average(e, true, e.getActionIndex());
                lastY = average(e, false, e.getActionIndex());
                break;
            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_CANCEL:
                removeCallbacks(longPress);
                if (!direct && maxFingers == 1 && (heldX != 0 || heldY != 0) && moved) movePointer(heldX, heldY, now - lastAt);
                long held = now - downAt;
                if (dragging) {
                    if (direct) pointerTo(macX(e.getX()), macY(e.getY()));
                    Keys.mouseButton(0, false);
                } else if (!moved && !longPressed && held < TAP_MS && e.getActionMasked() == MotionEvent.ACTION_UP) {
                    if (maxFingers == 1) {
                        click(0);
                        if (direct) {
                            if (now - lastTapAt >= DOUBLE_TAP_MS || Math.hypot(startX - lastTapX, startY - lastTapY) >= dp(24)) {
                                lastTapMacX = macX(startX);
                                lastTapMacY = macY(startY);
                                lastTapX = startX;
                                lastTapY = startY;
                            }
                            lastTapAt = now;
                        }
                    } else if (maxFingers == 2) {
                        click(1);
                    } else if (onKeyboard != null) {
                        onKeyboard.run();
                    }
                }
                dragging = false;
                break;
        }
        return true;
    }

    /** The pointers' average x (or y), leaving out pointer {@code skip} (-1: none). */
    private static float average(MotionEvent e, boolean x, int skip) {
        float s = 0;
        int k = 0;
        for (int i = 0; i < e.getPointerCount(); i++) {
            if (i == skip) continue;
            s += x ? e.getX(i) : e.getY(i);
            k++;
        }
        return k > 0 ? s / k : 0;
    }

    private void click(int button) {
        Keys.mouseButton(button, true);
        postDelayed(() -> Keys.mouseButton(button, false), 30);
    }

    // ---- A mouse ----

    private void capture() {
        if (!hasPointerCapture() && hasWindowFocus()) {
            requestFocus();
            requestPointerCapture();
        }
    }

    @Override
    public boolean onGenericMotionEvent(MotionEvent e) {
        if (Native.running() && e.isFromSource(InputDevice.SOURCE_MOUSE)) {
            capture();
            if (e.getActionMasked() == MotionEvent.ACTION_SCROLL) mouseWheel(e);
            return true;
        }
        return super.onGenericMotionEvent(e);
    }

    /** A captured mouse: relative movement (every batched sample), buttons and wheel. */
    @Override
    public boolean onCapturedPointerEvent(MotionEvent e) {
        if (!Native.running()) return true;
        if (e.getActionMasked() == MotionEvent.ACTION_SCROLL) {
            mouseWheel(e);
            return true;
        }
        float dx = e.getX(), dy = e.getY();
        for (int i = 0; i < e.getHistorySize(); i++) {
            dx += e.getHistoricalX(i);
            dy += e.getHistoricalY(i);
        }
        float mx = dx + mouseResidueX, my = dy + mouseResidueY;
        int ix = (int) mx, iy = (int) my;
        mouseResidueX = mx - ix;
        mouseResidueY = my - iy;
        if (ix != 0 || iy != 0) pointerBy(ix, iy);
        mouseButtons(e.getButtonState());
        return true;
    }

    /** Buttons that changed since the last event: primary, secondary and middle. */
    private void mouseButtons(int state) {
        int[] bits = {MotionEvent.BUTTON_PRIMARY, MotionEvent.BUTTON_SECONDARY, MotionEvent.BUTTON_TERTIARY};
        for (int b = 0; b < bits.length; b++) {
            boolean was = (mouseButtons & bits[b]) != 0, is = (state & bits[b]) != 0;
            if (was != is) Keys.mouseButton(b, is);
        }
        mouseButtons = state;
    }

    /** A wheel: up and right are positive on both sides (a notch is 1). */
    private void mouseWheel(MotionEvent e) {
        wheelY += e.getAxisValue(MotionEvent.AXIS_VSCROLL);
        wheelX += e.getAxisValue(MotionEvent.AXIS_HSCROLL);
        int dy = (int) wheelY, dx = (int) wheelX;
        if (dy != 0 || dx != 0) Keys.wheel(dy, dx);
        wheelY -= dy;
        wheelX -= dx;
    }

    /** Where the Mac's pointer is, as far as moves from here tell (Mac pixels): what the soft keyboard must not cover. */
    int pointerMacX = 960, pointerMacY = 540;

    void pointerAt(int x, int y) {
        pointerTo(Math.max(0, Math.min(macW - 1, x)), Math.max(0, Math.min(macH - 1, y)));
    }

    private void pointerTo(int x, int y) {
        pointerMacX = x;
        pointerMacY = y;
        Native.pointerTo(x, y);
    }

    private void pointerBy(int dx, int dy) {
        pointerMacX = Math.max(0, Math.min(macW - 1, pointerMacX + dx));
        pointerMacY = Math.max(0, Math.min(macH - 1, pointerMacY + dy));
        Native.pointerBy(dx, dy);
    }

    // ---- The soft keyboard ----

    boolean keyboardShown() {
        WindowInsets now = getRootWindowInsets();
        return now != null && now.isVisible(WindowInsets.Type.ime());
    }

    void toggleKeyboard() {
        requestFocus();
        WindowInsetsController c = getWindowInsetsController();
        if (keyboardShown()) {
            if (c != null) c.hide(WindowInsets.Type.ime());
        } else {
            if (c != null) c.show(WindowInsets.Type.ime());
            InputMethodManager imm = getContext().getSystemService(InputMethodManager.class);
            if (imm != null) imm.showSoftInput(this, 0);
        }
    }

    @Override
    public boolean onCheckIsTextEditor() {
        return true;
    }

    /** The soft keyboard types into the Mac: each character as its key, US layout. */
    @Override
    public InputConnection onCreateInputConnection(EditorInfo out) {
        out.inputType = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS | InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD;
        out.imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI | EditorInfo.IME_FLAG_NO_FULLSCREEN | EditorInfo.IME_ACTION_NONE;
        return new BaseInputConnection(this, false) {
            @Override
            public boolean commitText(CharSequence text, int newCursorPosition) {
                for (int i = 0; i < text.length(); i++) Keys.type(text.charAt(i));
                return true;
            }

            @Override
            public boolean deleteSurroundingText(int before, int after) {
                for (int i = 0; i < Math.max(before, 1); i++) Keys.tap(Keys.BACKSPACE, false);
                return true;
            }

            @Override
            public boolean sendKeyEvent(KeyEvent e) {
                return MainActivity.macKey(e);
            }

            @Override
            public boolean performEditorAction(int action) {
                Keys.tap(Keys.ENTER, false);
                return true;
            }
        };
    }
}
