package dev.hayate.android;

import android.app.Activity;
import android.content.Intent;
import android.content.pm.PackageInfo;
import android.graphics.Typeface;
import android.net.Uri;
import android.os.Bundle;
import android.view.Gravity;
import android.view.ViewGroup;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.TextView;

/** About Hamachi: its version and who makes it, the look (system, dark or light), source and licenses. */
public final class AboutActivity extends Activity {
    private static final String REPO = "https://github.com/ushiushim0/Hamachi-emu";

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        Ui.Page page = new Ui.Page(this, getString(R.string.about_title), null, true);
        LinearLayout col = page.column;

        // The app: icon, name, version.
        LinearLayout head = new LinearLayout(this);
        head.setOrientation(LinearLayout.VERTICAL);
        head.setGravity(Gravity.CENTER_HORIZONTAL);
        head.setPadding(0, Ui.dp(this, 18), 0, Ui.dp(this, 6));
        ImageView icon = new ImageView(this);
        icon.setImageResource(R.mipmap.ic_launcher);
        head.addView(icon, new LinearLayout.LayoutParams(Ui.dp(this, 88), Ui.dp(this, 88)));
        TextView name = Ui.text(this, getString(R.string.app_name), 26, Ui.TEXT);
        name.setTypeface(Typeface.DEFAULT_BOLD);
        name.setPadding(0, Ui.dp(this, 10), 0, 0);
        head.addView(name);
        TextView version = Ui.tnum(Ui.text(this, getString(R.string.about_version, versionName(), versionCode()), 14, Ui.DIM));
        head.addView(version);
        TextView tag = Ui.text(this, getString(R.string.about_tagline), 14, Ui.DIM);
        tag.setGravity(Gravity.CENTER);
        tag.setPadding(Ui.dp(this, 12), Ui.dp(this, 10), Ui.dp(this, 12), 0);
        head.addView(tag);
        col.addView(head, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));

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

        RestoreImages.addSection(this, col);

        // Who makes it, and where its source is.
        col.addView(Ui.heading(this, getString(R.string.about_section_info)));
        LinearLayout info = Ui.card(this);
        Ui.addRow(info, Ui.row(this, getString(R.string.about_developer), "ushiushim0", Ui.TEXT, null));
        Ui.addRow(info, link(R.string.about_source, REPO));
        Ui.addRow(info, link(R.string.about_report, REPO + "/issues"));
        Ui.addRow(info, link(R.string.about_releases, REPO + "/releases"));
        col.addView(info);

        // For a problem report: what this phone offers the engine, with the logs.
        LinearLayout check = Ui.card(this);
        Ui.addRow(check, Ui.iconRow(this, 0, getString(R.string.about_diagnose), null, Ui.TEXT, true, v -> diagnose()));
        TextView note = Ui.text(this, getString(R.string.about_diagnose_note), 12, Ui.DIM);
        note.setPadding(0, 0, 0, Ui.dp(this, 12));
        check.addView(note);
        LinearLayout.LayoutParams cp = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        cp.topMargin = Ui.dp(this, 12);
        col.addView(check, cp);

        col.addView(Ui.heading(this, getString(R.string.about_section_parts)));
        LinearLayout parts = Ui.card(this);
        Ui.addRow(parts, link(R.string.about_engine, "https://github.com/ushiushim0/hamachi-engine/tree/hamachi"));
        Ui.addRow(parts, link(R.string.about_gpu, "https://github.com/ushiushim0/metal2vulkan/tree/hamachi"));
        Ui.addRow(parts, link(R.string.about_license, REPO + "/blob/main/LICENSE"));
        Ui.addRow(parts, link(R.string.about_notices, REPO + "/blob/main/THIRD_PARTY_NOTICES.md"));
        col.addView(parts);

        // Debug builds: adb can run the check without the share sheet (am start ... --ez debug_diagnose true).
        if ((getApplicationInfo().flags & android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE) != 0
            && getIntent().getBooleanExtra("debug_diagnose", false)) {
            shareAfter = false;
            diagnose();
        }

        TextView legal = Ui.text(this, getString(R.string.about_legal), 12, Ui.FAINT);
        legal.setPadding(Ui.dp(this, 6), Ui.dp(this, 18), Ui.dp(this, 6), 0);
        col.addView(legal);
    }

    @Override
    protected void onResume() {
        super.onResume();
        Ui.styleWindow(this, Ui.PAGE);
    }

    /** Checks this phone (Native.diagnose, a few seconds) and shares the report with the logs there are. */
    private boolean diagnosing, shareAfter = true;
    private void diagnose() {
        if (diagnosing) return;
        diagnosing = true;
        android.widget.Toast.makeText(this, R.string.about_diagnose_running, android.widget.Toast.LENGTH_SHORT).show();
        android.content.Context app = getApplicationContext();
        new Thread(() -> {
            String report;
            try {
                report = Native.diagnose(app.getFilesDir().getPath());
            } catch (Throwable t) {
                report = "diagnostics failed: " + t + "\n";
            }
            try (java.io.FileOutputStream out = new java.io.FileOutputStream(new java.io.File(app.getFilesDir(), "diagnostics.txt"))) {
                out.write(report.getBytes(java.nio.charset.StandardCharsets.UTF_8));
            } catch (Exception ignored) {
            }
            runOnUiThread(() -> {
                diagnosing = false;
                if (isFinishing() || isDestroyed() || !shareAfter) return;
                LogShare.share(this, "diagnostics.txt", "install.log", "hayate-err.log", "hayate-serial.log");
            });
        }, "hamachi-diagnose").start();
    }

    private LinearLayout link(int title, String url) {
        LinearLayout r = Ui.iconRow(this, 0, getString(title), null, Ui.TEXT, false, v -> {
            try {
                startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse(url)));
            } catch (Exception ignored) {
            }
        });
        ImageView open = Ui.icon(this, R.drawable.ic_open, 16, Ui.FAINT);
        r.addView(open, open.getLayoutParams());
        return r;
    }

    private PackageInfo info() {
        try {
            return getPackageManager().getPackageInfo(getPackageName(), 0);
        } catch (Exception e) {
            return null;
        }
    }

    private String versionName() {
        PackageInfo p = info();
        return p != null && p.versionName != null ? p.versionName : "?";
    }

    private long versionCode() {
        PackageInfo p = info();
        return p != null ? p.getLongVersionCode() : 0;
    }
}
