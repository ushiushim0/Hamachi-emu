package dev.hayate.android;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.widget.LinearLayout;
import android.widget.Switch;

/** Hamachi's settings, from Home: the look, the performance overlay, and About. */
public final class SettingsActivity extends Activity {
    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        Ui.Page page = new Ui.Page(this, getString(R.string.settings_title), null, true);
        LinearLayout col = page.column;

        // Look.
        col.addView(Ui.heading(this, getString(R.string.about_section_look)));
        LinearLayout look = Ui.card(this);
        int choice = Ui.themeChoice(this);
        int[] order = {Ui.THEME_SYSTEM, Ui.THEME_DARK, Ui.THEME_LIGHT};
        int sel = choice == Ui.THEME_DARK ? 1 : choice == Ui.THEME_LIGHT ? 2 : 0;
        Ui.choiceRow(look, getString(R.string.about_theme),
            new String[] {getString(R.string.about_theme_system), getString(R.string.about_theme_dark), getString(R.string.about_theme_light)},
            sel, i -> {
                if (order[i] == Ui.themeChoice(this)) return;
                Ui.setThemeChoice(this, order[i]);
                recreate();
            });
        col.addView(look);

        // The performance overlay.
        col.addView(Ui.heading(this, getString(R.string.settings_section_hud)));
        LinearLayout hud = Ui.card(this);
        Switch show = Ui.toggleRow(hud, getString(R.string.settings_hud), getString(R.string.settings_hud_note), AppSettings.hud(this));
        LinearLayout place = new LinearLayout(this);
        place.setOrientation(LinearLayout.VERTICAL);
        Ui.choiceRow(place, getString(R.string.settings_hud_place),
            new String[] {getString(R.string.hud_top_left), getString(R.string.hud_top_right),
                getString(R.string.hud_bottom_left), getString(R.string.hud_bottom_right)},
            AppSettings.hudPlace(this), i -> AppSettings.setHudPlace(this, i));
        Ui.sliderRow(place, getString(R.string.settings_hud_opacity), 0, 100, 10, AppSettings.hudOpacity(this),
            v -> v + "%", v -> AppSettings.setHudOpacity(this, v));
        Ui.addRow(hud, place);
        Switch[] items = {
            item(hud, AppSettings.HUD_FPS, R.string.hud_fps_item, R.string.hud_fps_note),
            item(hud, AppSettings.HUD_CPU, R.string.hud_cpu_item, 0),
            item(hud, AppSettings.HUD_MEM, R.string.hud_mem_item, 0),
            item(hud, AppSettings.HUD_GPU, R.string.hud_gpu_item, 0),
            item(hud, AppSettings.HUD_TEMP, R.string.hud_temp_item, 0),
            item(hud, AppSettings.HUD_GRAPH, R.string.hud_graph_item, 0),
        };
        // The items are greyed out while the overlay is off.
        Runnable shade = () -> {
            boolean on = show.isChecked();
            for (Switch s : items) {
                s.setEnabled(on);
                ((android.view.View) s.getParent()).setAlpha(on ? 1f : 0.4f);
            }
            enable(place, on);
            place.setAlpha(on ? 1f : 0.4f);
        };
        show.setOnCheckedChangeListener((b, on) -> {
            AppSettings.setHud(this, on);
            shade.run();
        });
        shade.run();
        col.addView(hud);

        // About.
        col.addView(Ui.heading(this, getString(R.string.settings_section_about)));
        LinearLayout about = Ui.card(this);
        Ui.addRow(about, Ui.iconRow(this, 0, getString(R.string.about_title), versionName(), Ui.TEXT, true,
            v -> startActivity(new Intent(this, AboutActivity.class))));
        col.addView(about);
    }

    @Override
    protected void onResume() {
        super.onResume();
        Ui.styleWindow(this, Ui.PAGE);
    }

    private static void enable(android.view.View v, boolean on) {
        v.setEnabled(on);
        if (!(v instanceof android.view.ViewGroup)) return;
        android.view.ViewGroup g = (android.view.ViewGroup) v;
        for (int i = 0; i < g.getChildCount(); i++) enable(g.getChildAt(i), on);
    }

    private Switch item(LinearLayout card, int bit, int title, int note) {
        Switch s = Ui.toggleRow(card, getString(title), note != 0 ? getString(note) : null, (AppSettings.hudItems(this) & bit) != 0);
        s.setOnCheckedChangeListener((b, on) -> AppSettings.setHudItem(this, bit, on));
        return s;
    }

    private String versionName() {
        try {
            String v = getPackageManager().getPackageInfo(getPackageName(), 0).versionName;
            return v != null ? v : "";
        } catch (Exception e) {
            return "";
        }
    }
}
