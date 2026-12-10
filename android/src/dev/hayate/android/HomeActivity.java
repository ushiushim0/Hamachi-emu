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
 * The home screen: the Macs, each a card with its settings in short, what its disk holds, and a
 * Start (or Open) button and Settings. One Mac runs at a time (in the ":vm" process).
 */
public final class HomeActivity extends Activity {
    private LinearLayout list;
    private TextView newMac;
    private File installing;

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        getWindow().setStatusBarColor(Ui.PAGE);
        getWindow().setNavigationBarColor(Ui.PAGE);
        Ui.Page page = new Ui.Page(this, null, null);

        LinearLayout titles = new LinearLayout(this);
        titles.setOrientation(LinearLayout.VERTICAL);
        TextView title = Ui.text(this, getString(R.string.app_name), 32, Ui.TEXT);
        title.setTypeface(Typeface.DEFAULT_BOLD);
        titles.addView(title);
        titles.addView(Ui.text(this, getString(R.string.home_subtitle, android.os.Build.MODEL), 14, Ui.DIM));
        page.column.addView(titles);

        page.column.addView(Ui.heading(this, getString(R.string.home_section_macs)));
        list = new LinearLayout(this);
        list.setOrientation(LinearLayout.VERTICAL);
        page.column.addView(list);
        newMac = Ui.button(this, getString(R.string.home_new_mac), Ui.ACCENT, v -> {
            // The Macs' process may be left from a Mac that has stopped: the installer needs a fresh one.
            if (Machines.installing(this) == null && Machines.running(this) == null) Machines.endIdleVm(this);
            startActivity(new Intent(this, NewMacActivity.class));
        });
        page.column.addView(newMac, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
    }

    @Override
    protected void onResume() {
        super.onResume();
        refresh();
    }

    private void refresh() {
        list.removeAllViews();
        installing = Machines.installing(this);
        List<Machines.Mac> macs = Machines.all(this);
        File running = Machines.running(this);
        // One Mac per process: no install while a Mac runs, and none beside another install.
        boolean free = running == null && installing == null;
        newMac.setEnabled(free || installing != null);
        newMac.setAlpha(free || installing != null ? 1f : 0.4f);
        newMac.setText(getString(installing != null ? R.string.home_installing_open : R.string.home_new_mac));
        if (macs.isEmpty()) {
            LinearLayout empty = Ui.card(this);
            TextView t = Ui.text(this, getString(R.string.home_empty), 15, Ui.DIM);
            t.setPadding(Ui.dp(this, 16), Ui.dp(this, 16), Ui.dp(this, 16), Ui.dp(this, 16));
            empty.addView(t);
            list.addView(empty);
        }
        for (Machines.Mac m : macs) {
            if (installing != null && installing.getAbsolutePath().equals(m.dir.getAbsolutePath())) continue;
            boolean isRunning = running != null && running.getAbsolutePath().equals(m.dir.getAbsolutePath());
            LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            lp.bottomMargin = Ui.dp(this, 12);
            list.addView(card(m, isRunning, running), lp);
        }
    }

    private View card(Machines.Mac m, boolean isRunning, File running) {
        LinearLayout c = Ui.card(this);
        c.setPadding(Ui.dp(this, 18), Ui.dp(this, 16), Ui.dp(this, 18), Ui.dp(this, 16));

        LinearLayout head = new LinearLayout(this);
        head.setGravity(Gravity.CENTER_VERTICAL);
        SeriesArt icon = new SeriesArt(this, Catalog.majorOf(m.osName()), false);
        LinearLayout.LayoutParams ip = new LinearLayout.LayoutParams(Ui.dp(this, 48), Ui.dp(this, 48));
        ip.rightMargin = Ui.dp(this, 14);
        head.addView(icon, ip);
        LinearLayout names = new LinearLayout(this);
        names.setOrientation(LinearLayout.VERTICAL);
        TextView name = Ui.text(this, m.name, 19, Ui.TEXT);
        name.setTypeface(Typeface.DEFAULT_BOLD);
        names.addView(name);
        String os = m.osName();
        names.addView(Ui.text(this, os != null ? os : "macOS", 14, Ui.DIM));
        head.addView(names, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        if (isRunning) head.addView(Ui.text(this, getString(R.string.home_running_badge), 13, Ui.GOOD));
        c.addView(head);

        Ui.spacer(c, 12);
        c.addView(Ui.text(this, m.summary(this), 14, Ui.DIM));
        long used = m.bytesUsed(), size = m.diskBytes();
        if (size > 0) {
            Ui.spacer(c, 8);
            ProgressBar bar = Ui.bar(this);
            bar.setProgress((int) Math.min(1000, used * 1000 / size));
            c.addView(bar);
            c.addView(Ui.text(this, getString(R.string.home_disk_usage, Ui.bytes(used), Ui.bytes(size)), 12, Ui.FAINT));
        }
        String problem = m.problem(this);
        if (problem != null) {
            Ui.spacer(c, 6);
            c.addView(Ui.text(this, getString(R.string.home_cannot_start, problem), 13, Ui.BAD));
        } else if (running != null && !isRunning) {
            Ui.spacer(c, 6);
            c.addView(Ui.text(this, getString(R.string.home_another_running), 13, Ui.DIM));
        }

        LinearLayout row = new LinearLayout(this);
        row.setPadding(0, Ui.dp(this, 14), 0, 0);
        TextView go = Ui.pill(this, getString(isRunning ? R.string.home_open : R.string.home_start), true, v -> startActivity(
            new Intent(this, MainActivity.class).putExtra("dir", m.dir.getAbsolutePath())));
        boolean can = problem == null && installing == null && (running == null || isRunning);
        go.setEnabled(can);
        go.setAlpha(can ? 1f : 0.4f);
        row.addView(go);
        TextView settings = Ui.pill(this, getString(R.string.home_settings), false, v -> startActivity(
            new Intent(this, MacSettingsActivity.class).putExtra("dir", m.dir.getAbsolutePath()).putExtra("running", isRunning)));
        LinearLayout.LayoutParams sp = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        sp.leftMargin = Ui.dp(this, 10);
        row.addView(settings, sp);
        c.addView(row);
        return c;
    }
}
