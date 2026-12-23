package dev.hayate.android;

/** libhayate.so: Henge's native ARM64 JIT engine + Hayate Vulkan GPU replayer, one Mac per process (":vm"). */
final class Native {
    static {
        System.loadLibrary("hayate");
    }

    private Native() {}

    /**
     * Boots the Mac in {@code dir} with a display of {@code width} x {@code height} pixels;
     * {@code widthMm}/{@code heightMm}: the panel's size for HiDPI, 0 for standard density.
     * 0 started, -1 already running, -2 files missing.
     */
    static native int start(String dir, int ramMb, String bootArgs, String gpuLib, int width, int height, int widthMm, int heightMm);

    /** A report of what this phone offers the engine (CPU per core, emulated instructions checked against real
     *  hardware, memory, mappings, the JIT), as text. Starts nothing. {@code dir}: where to try a file mapping. */
    static native String diagnose(String dir);

    /** Engine settings, "NAME=value;NAME=value", before {@link #start}. */
    static native void setEnv(String words);

    /** Sets an engine knob (HV_SWITCH_FLUSH...) while the Mac runs: 1 if the name is known. Test builds only use it. */
    static native int knob(String name, int value);

    static native void setSurface(Object surface);

    /** Dynamically resizes the guest display at runtime and notifies macOS. */
    static native void resizeDisplay(int width, int height, int widthMm, int heightMm);

    /** Queries system Vulkan GPU info: "deviceName|vendorId|apiVersion|driverVersion" or "". */
    static native String gpuInfo();

    /** A key by its Linux input code (KEY_A = 30). */
    static native void key(int evdevCode, boolean down);

    /** The pointer to a point of the Mac's screen, in its pixels (the touch screen). */
    static native void pointerTo(int x, int y);

    /** The pointer moved by {@code dx, dy} of the Mac's pixels (the trackpad, a mouse). */
    static native void pointerBy(int dx, int dy);

    /** 0 left, 1 right, 2 middle. */
    static native void mouseButton(int button, boolean down);

    /** Wheel steps: up and right positive. */
    static native void wheel(int vertical, int horizontal);

    /**
     * Multi-touch digitizer frame (USB HID Usage Page 0x0D / Usage 0x04 Touch Screen, up to 10 contacts).
     * {@code xs}/{@code ys} are 0..32767 across the display; {@code states} bit 0 = tip, bit 1 = in range, bit 2 = confidence.
     */
    static native void touchFrame(int[] ids, int[] xs, int[] ys, int[] states, int count);

    /** Forwards Android ComponentCallbacks2 memory trim level to the guest virtio-balloon controller. */
    static native void trimMemory(int level);

    /** Whether something on the Mac has started to record; and that the app may use the microphone now. */
    static native boolean micWanted();

    static native void micAllowed();

    /** The Mac's power button, pressed briefly: macOS asks whether to shut down, restart or sleep. */
    static native void powerButton();

    static final int NOT_STARTED = 0, RUNNING = 1, STOPPED = 2, RESET = 3, SHUT_DOWN = 4,
        RESUMING = 5, SUSPENDING = 6, SUSPENDED = 7;

    /** One of the states above. */
    static native int state();

    /**
     * Saves the whole running Mac beside its disk (Machines.STATE) and stops it: SUSPENDING, some seconds, then
     * SUSPENDED (end the process), or RUNNING again when it could not be saved. The next {@link #start} uses it up:
     * RESUMING, then RUNNING. False: not running.
     */
    static native boolean suspend();

    /** 0 started as usual, 1 went on where it was suspended, 2 could not and was started as usual, 3 neither. */
    static native int resumed();

    /** Why the Mac stopped, in a few words ("" while it runs). */
    static native String stopReason();

    /** Frames shown so far. */
    static native long frames();

    /** GPU-composited frames shown by pvg so far. */
    static native long gpuFrames();

    /** Early boot framebuffer (converted BGRA -> RGBA8 into a direct buffer) before the GPU starts. */
    static native boolean bootFrame(int[] wh, java.nio.ByteBuffer rgba);

    /** The serial console's last lines. */
    static native String console(int lines);

    static boolean running() {
        return state() == RUNNING;
    }

    // ---- A new Mac (NewMacActivity) ----

    /** A new Mac's files in dir (a sparse disk of diskGb, a blank auxiliary storage, machine.json): null, or why not. */
    static native String makeMachine(String dir, int diskGb);

    /** The boot ROM from Apple into path (a few MB out of a restore image): true when it is there and checked. */
    static native boolean fetchRom(String path);

    /**
     * Starts installing macOS from {@code ipsw} on the new Mac in {@code dir} (its ROM in DFU mode, the
     * restore over its USB port): null, or why not. The engine's log goes to {@code log}.
     */
    static native String install(String dir, String ipsw, String workDir, int ramMb, int cpus, String log);

    /** The install's step ({@link #installDone}, {@link #installFailed}, -1 before it started), and its progress, 0 to 1. */
    static native int installStep();

    static native double installProgress();

    static native int installDone();

    static native int installFailed();

    /** Stops the machine at once (its disks flushed): a cancelled install. */
    static native void stop();
}
