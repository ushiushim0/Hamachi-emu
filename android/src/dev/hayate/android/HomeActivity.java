package dev.hayate.android;

import android.app.Activity;
import android.content.Intent;
import android.graphics.Typeface;
import android.os.Bundle;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.TextView;

import java.io.File;
import java.util.List;

/**
 * The home screen: flat hairline-separated virtual Macs with concise specs, disk bar, and
 * sharp Start/Open + Settings actions. One Mac runs at a time (in the ":vm" process).
 */
public final class HomeActivity extends Activity {
    private LinearLayout list;
    private TextView newMac;
    private File installing;
    /** The palette this screen was built with: a theme change (Settings, or Android's) rebuilds it. */
    private boolean builtDark;

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        Ui.Page page = new Ui.Page(this, getString(R.string.app_name), null, false);
        builtDark = Ui.dark;
        // The title, with Settings (look, performance overlay, About) on its right.
        LinearLayout top = new LinearLayout(this);
        top.setGravity(Gravity.CENTER_VERTICAL);
        int at = page.column.indexOfChild(page.titleView);
        page.column.removeView(page.titleView);
        top.addView(page.titleView, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        android.widget.FrameLayout about = new android.widget.FrameLayout(this);
        about.setBackground(Ui.rippleRound(Ui.SURFACE, Ui.RIPPLE_LIGHT, Ui.PILL));
        about.setContentDescription(getString(R.string.settings_title));
        about.addView(Ui.icon(this, R.drawable.ic_settings, 20, Ui.TEXT),
            new android.widget.FrameLayout.LayoutParams(Ui.dp(this, 20), Ui.dp(this, 20), Gravity.CENTER));
        about.setOnClickListener(v -> startActivity(new Intent(this, SettingsActivity.class)));
        LinearLayout.LayoutParams ap = new LinearLayout.LayoutParams(Ui.dp(this, 44), Ui.dp(this, 44));
        ap.topMargin = Ui.dp(this, 4); // beside the title, whose padding is 8 dp more above than below
        top.addView(about, ap);
        page.column.addView(top, at);

        page.column.addView(Ui.heading(this, getString(R.string.home_section_macs)));
        list = new LinearLayout(this);
        list.setOrientation(LinearLayout.VERTICAL);
        page.column.addView(list);

        newMac = Ui.button(this, R.drawable.ic_add, getString(R.string.home_new_mac), Ui.SURFACE, v -> {
            if (Machines.installing(this) == null && Machines.running(this) == null) Machines.endIdleVm(this);
            startActivity(new Intent(this, NewMacActivity.class));
        });
        LinearLayout.LayoutParams nmp = new LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        nmp.topMargin = Ui.dp(this, 16);
        page.column.addView(newMac, nmp);
        if ((getApplicationInfo().flags & android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE) != 0) debugOpen(getIntent());
    }

    @Override
    protected void onNewIntent(Intent in) {
        super.onNewIntent(in);
        if ((getApplicationInfo().flags & android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE) != 0) {
            debugOpen(in);
            if (in.getStringExtra("debug_open") != null && in.getStringExtra("debug_open").startsWith("theme=")) recreate();
        }
    }

    /** Debug builds only, for screenshots from adb (no taps there):
        am start -n dev.hayate.android/.HomeActivity --es debug_open new|settings|app_settings|gpu|about|theme=0..2|diagnose|install=BUILD [--es name N --es env "K=V;K=V"] */
    private void debugOpen(Intent in) {
        String what = in != null ? in.getStringExtra("debug_open") : null;
        if (what == null) return;
        List<Machines.Mac> macs = Machines.all(this);
        if (what.equals("new")) startActivity(new Intent(this, NewMacActivity.class));
        else if (what.equals("gpu") && !macs.isEmpty())
            startActivity(new Intent(this, GpuDriversActivity.class).putExtra("dir", macs.get(0).dir.getAbsolutePath()));
        else if (what.equals("app_settings")) startActivity(new Intent(this, SettingsActivity.class));
        else if (what.equals("about")) startActivity(new Intent(this, AboutActivity.class));
        else if (what.equals("diagnose")) startActivity(new Intent(this, AboutActivity.class).putExtra("debug_diagnose", true));
        else if (what.startsWith("install="))
            startActivity(new Intent(this, NewMacActivity.class).putExtra("debug_install", what.substring(8))
                .putExtra("name", in.getStringExtra("name")).putExtra("env", in.getStringExtra("env")));
        else if (what.startsWith("theme=")) Ui.setThemeChoice(this, Integer.parseInt(what.substring(6)));
        else if (what.equals("settings") && !macs.isEmpty())
            startActivity(new Intent(this, MacSettingsActivity.class).putExtra("dir", macs.get(0).dir.getAbsolutePath()));
    }

    @Override
    protected void onResume() {
        super.onResume();
        Ui.applyTheme(this);
        if (Ui.dark != builtDark) {
            recreate();
            return;
        }
        Ui.styleWindow(this, Ui.PAGE);
        refresh();
    }

    private void refresh() {
        list.removeAllViews();
        installing = Machines.installing(this);
        List<Machines.Mac> macs = Machines.all(this);
        File running = Machines.running(this);

        boolean free = running == null && installing == null;
        boolean emptyList = macs.isEmpty();
        newMac.setEnabled(free || installing != null);
        newMac.setAlpha(free || installing != null ? 1f : 0.4f);
        int btnBg = emptyList ? Ui.PRIMARY_BG : Ui.SURFACE;
        int btnFg = emptyList ? Ui.PRIMARY_FG : Ui.TEXT;
        newMac.setBackground(Ui.rippleFlat(btnBg, emptyList ? Ui.RIPPLE_DARK : Ui.RIPPLE_LIGHT));
        newMac.setTextColor(btnFg);
        Ui.setCenteredIconText(this, newMac,
            installing != null ? R.drawable.ic_download : R.drawable.ic_add,
            getString(installing != null ? R.string.home_installing_open : R.string.home_new_mac),
            17, btnFg);

        if (installing == null && Machines.installStoppedFile(this).exists()) {
            list.addView(installStoppedNote());
            Ui.spacer(list, 12);
        }
        if (emptyList) {
            TextView empty = Ui.text(this, getString(R.string.home_empty), 14, Ui.DIM);
            empty.setPadding(Ui.dp(this, 18), Ui.dp(this, 20), Ui.dp(this, 18), Ui.dp(this, 20));
            empty.setBackground(Ui.round(Ui.SURFACE, Ui.R_CARD));
            list.addView(empty);
            return;
        }
        for (Machines.Mac m : macs) {
            if (installing != null && installing.getAbsolutePath().equals(m.dir.getAbsolutePath())) continue;
            boolean isRunning = running != null && running.getAbsolutePath().equals(m.dir.getAbsolutePath());
            LinearLayout.LayoutParams cp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            if (list.getChildCount() > 0) cp.topMargin = Ui.dp(this, 12);
            list.addView(vmRow(m, isRunning, running), cp);
        }
    }

    /** The last install's process ended mid-way (a crash): what happened, and its log to share. */
    private View installStoppedNote() {
        LinearLayout c = new LinearLayout(this);
        c.setOrientation(LinearLayout.VERTICAL);
        c.setPadding(Ui.dp(this, 18), Ui.dp(this, 16), Ui.dp(this, 18), Ui.dp(this, 16));
        c.setBackground(Ui.outline(Ui.SURFACE, (Ui.BAD & 0x00ffffff) | 0x66000000, 1.5f, Ui.R_CARD));
        TextView t = Ui.text(this, getString(R.string.home_install_stopped), 16, Ui.BAD);
        t.setTypeface(Typeface.DEFAULT_BOLD);
        c.addView(t);
        String why = "";
        try {
            why = new String(java.nio.file.Files.readAllBytes(Machines.installStoppedFile(this).toPath()), java.nio.charset.StandardCharsets.UTF_8).trim();
        } catch (Exception ignored) {
        }
        TextView b = Ui.text(this, (why.isEmpty() ? "" : why + "\n") + getString(R.string.home_install_stopped_body), 13.5f, Ui.DIM);
        b.setPadding(0, Ui.dp(this, 4), 0, Ui.dp(this, 12));
        c.addView(b);
        c.addView(Ui.button(this, R.drawable.ic_share, getString(R.string.logs_share_install), Ui.CARD_ALT,
            v -> LogShare.share(this, "install.log")),
            new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        Ui.spacer(c, 8);
        c.addView(Ui.button(this, R.drawable.ic_check, getString(R.string.home_install_stopped_dismiss), Ui.CARD_ALT, v -> {
            Machines.installStoppedFile(this).delete();
            refresh();
        }), new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        return c;
    }

    private View vmRow(Machines.Mac m, boolean isRunning, File running) {
        LinearLayout c = new LinearLayout(this);
        c.setOrientation(LinearLayout.VERTICAL);
        c.setPadding(Ui.dp(this, 18), Ui.dp(this, 18), Ui.dp(this, 18), Ui.dp(this, 18));
        c.setBackground(isRunning ? Ui.outline(Ui.SURFACE, (Ui.GOOD & 0x00ffffff) | 0x66000000, 1.5f, Ui.R_CARD)
            : Ui.round(Ui.SURFACE, Ui.R_CARD));

        LinearLayout head = new LinearLayout(this);
        head.setGravity(Gravity.CENTER_VERTICAL);
        SeriesArt icon = new SeriesArt(this, Catalog.majorOf(m.osName()), false);
        icon.setClipToOutline(true);
        icon.setBackground(Ui.round(Ui.CARD_ALT, 12));
        LinearLayout.LayoutParams ip = new LinearLayout.LayoutParams(Ui.dp(this, 48), Ui.dp(this, 48));
        ip.rightMargin = Ui.dp(this, 14);
        head.addView(icon, ip);

        LinearLayout names = new LinearLayout(this);
        names.setOrientation(LinearLayout.VERTICAL);
        TextView name = Ui.text(this, m.name, 18, Ui.TEXT);
        name.setTypeface(Typeface.DEFAULT_BOLD);
        name.setLetterSpacing(-0.01f);
        names.addView(name);
        String os = m.osName();
        names.addView(Ui.text(this, os != null ? os : "macOS", 13, Ui.DIM));
        head.addView(names, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));

        if (isRunning) {
            TextView tag = Ui.statusTag(this, getString(R.string.home_running_badge), Ui.GOOD);
            LinearLayout.LayoutParams bp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            bp.leftMargin = Ui.dp(this, 10);
            head.addView(tag, bp);
        }
        boolean suspended = !isRunning && m.suspended();
        if (suspended) {
            TextView tag = Ui.statusTag(this, getString(R.string.home_suspended_badge), Ui.ACCENT);
            LinearLayout.LayoutParams bp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            bp.leftMargin = Ui.dp(this, 10);
            head.addView(tag, bp);
        }
        c.addView(head);

        Ui.spacer(c, 14);
        c.addView(Ui.tnum(Ui.text(this, m.summary(this), 13, Ui.DIM)));

        long used = m.bytesUsed(), size = m.diskBytes();
        if (size > 0) {
            Ui.spacer(c, 10);
            ProgressBar bar = Ui.bar(this);
            bar.setProgress((int) Math.min(1000, used * 1000 / size));
            c.addView(bar);
            TextView diskLbl = Ui.tnum(Ui.text(this, getString(R.string.home_disk_usage, Ui.bytes(used), Ui.bytes(size)), 12, Ui.FAINT));
            diskLbl.setPadding(0, Ui.dp(this, 5), 0, 0);
            c.addView(diskLbl);
        }

        String problem = m.problem(this);
        if (problem != null) {
            Ui.spacer(c, 8);
            c.addView(Ui.text(this, getString(R.string.home_cannot_start, problem), 13, Ui.BAD));
        } else if (running != null && !isRunning) {
            Ui.spacer(c, 8);
            c.addView(Ui.text(this, getString(R.string.home_another_running), 13, Ui.DIM));
        } else if (suspended) {
            Machines.Suspended s = Machines.Suspended.read(m);
            if (s == null || s.appUpdated != Machines.appUpdated(this)) {
                Ui.spacer(c, 8);
                c.addView(Ui.text(this, getString(R.string.home_suspended_updated), 13, Ui.WARN));
            }
        }

        LinearLayout row = new LinearLayout(this);
        row.setGravity(Gravity.CENTER_VERTICAL);
        row.setPadding(0, Ui.dp(this, 16), 0, 0);
        TextView go = Ui.pill(this, R.drawable.ic_play, getString(isRunning ? R.string.home_open : suspended ? R.string.home_resume : R.string.home_start), true, v ->
            startActivity(new Intent(this, MainActivity.class).putExtra("dir", m.dir.getAbsolutePath())));
        boolean can = problem == null && installing == null && (running == null || isRunning);
        go.setEnabled(can);
        go.setAlpha(can ? 1f : 0.4f);
        row.addView(go);

        TextView settings = Ui.pill(this, R.drawable.ic_settings, getString(R.string.home_settings), false, v ->
            startActivity(new Intent(this, MacSettingsActivity.class)
                .putExtra("dir", m.dir.getAbsolutePath())
                .putExtra("running", isRunning)));
        LinearLayout.LayoutParams sp = new LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        sp.leftMargin = Ui.dp(this, 8);
        row.addView(settings, sp);
        c.addView(row);
        return c;
    }
}
