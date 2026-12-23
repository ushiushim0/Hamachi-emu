package dev.hayate.android;

import android.content.Context;
import android.content.SharedPreferences;

/**
 * The app's own settings (Settings, from Home): the performance overlay. Read in
 * the Macs' process (":vm") too, so the preferences are reloaded each time (MODE_MULTI_PROCESS).
 */
final class AppSettings {
    /** Performance overlay items (bits of "hud_items"). */
    static final int HUD_FPS = 1, HUD_CPU = 2, HUD_MEM = 4, HUD_GPU = 8, HUD_TEMP = 16, HUD_GRAPH = 32;
    static final int HUD_DEFAULT = HUD_FPS | HUD_CPU | HUD_MEM;

    /** The overlay's corner of the Mac's screen ("hud_place"), clear of the menu bar and the Dock. */
    static final int HUD_TOP_LEFT = 0, HUD_TOP_RIGHT = 1, HUD_BOTTOM_LEFT = 2, HUD_BOTTOM_RIGHT = 3;

    private AppSettings() {}

    @SuppressWarnings("deprecation")
    private static SharedPreferences prefs(Context c) {
        return c.getSharedPreferences("app", Context.MODE_MULTI_PROCESS);
    }

    static boolean hud(Context c) {
        return prefs(c).getBoolean("hud", false);
    }

    static void setHud(Context c, boolean on) {
        prefs(c).edit().putBoolean("hud", on).apply();
    }

    static int hudItems(Context c) {
        return prefs(c).getInt("hud_items", HUD_DEFAULT);
    }

    static void setHudItem(Context c, int item, boolean on) {
        int v = hudItems(c);
        prefs(c).edit().putInt("hud_items", on ? v | item : v & ~item).apply();
    }

    static int hudPlace(Context c) {
        return prefs(c).getInt("hud_place", HUD_TOP_LEFT);
    }

    static void setHudPlace(Context c, int place) {
        prefs(c).edit().putInt("hud_place", place).apply();
    }

    /** How solid the overlay's background is, 0 to 100 %. */
    static int hudOpacity(Context c) {
        return prefs(c).getInt("hud_opacity", 70);
    }

    static void setHudOpacity(Context c, int percent) {
        prefs(c).edit().putInt("hud_opacity", percent).apply();
    }
}
