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
}
