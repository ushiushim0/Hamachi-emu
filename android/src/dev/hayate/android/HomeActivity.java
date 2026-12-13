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

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        Ui.Page page = new Ui.Page(this, getString(R.string.app_name), null, false);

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
    }

    @Override
    protected void onResume() {
        super.onResume();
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

        if (emptyList) {
            TextView empty = Ui.text(this, getString(R.string.home_empty), 14, Ui.DIM);
            empty.setPadding(0, Ui.dp(this, 18), 0, Ui.dp(this, 18));
            list.addView(empty);
            list.addView(Ui.divider(this));
            return;
        }
        for (Machines.Mac m : macs) {
            if (installing != null && installing.getAbsolutePath().equals(m.dir.getAbsolutePath())) continue;
            boolean isRunning = running != null && running.getAbsolutePath().equals(m.dir.getAbsolutePath());
            list.addView(vmRow(m, isRunning, running));
            list.addView(Ui.divider(this));
        }
    }

    private View vmRow(Machines.Mac m, boolean isRunning, File running) {
        LinearLayout c = new LinearLayout(this);
        c.setOrientation(LinearLayout.VERTICAL);
        c.setPadding(0, Ui.dp(this, 18), 0, Ui.dp(this, 18));

        LinearLayout head = new LinearLayout(this);
        head.setGravity(Gravity.CENTER_VERTICAL);
        SeriesArt icon = new SeriesArt(this, Catalog.majorOf(m.osName()), false);
        LinearLayout.LayoutParams ip = new LinearLayout.LayoutParams(Ui.dp(this, 44), Ui.dp(this, 44));
        ip.rightMargin = Ui.dp(this, 14);
        head.addView(icon, ip);

        LinearLayout names = new LinearLayout(this);
        names.setOrientation(LinearLayout.VERTICAL);
        TextView name = Ui.text(this, m.name, 17, Ui.TEXT);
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
        c.addView(head);

        Ui.spacer(c, 10);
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
        }

        LinearLayout row = new LinearLayout(this);
        row.setGravity(Gravity.CENTER_VERTICAL);
        row.setPadding(0, Ui.dp(this, 14), 0, 0);
        TextView go = Ui.pill(this, R.drawable.ic_play, getString(isRunning ? R.string.home_open : R.string.home_start), true, v ->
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
