package dev.hayate.android;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.Context;
import android.content.Intent;
import android.graphics.Typeface;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.StatFs;
import android.text.Editable;
import android.text.TextWatcher;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowManager;
import android.widget.EditText;
import android.widget.HorizontalScrollView;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.Switch;
import android.widget.TextView;

import java.io.File;
import java.io.InputStream;
import java.io.RandomAccessFile;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.StandardCopyOption;
import java.util.List;

/**
 * A new Mac: choose a macOS (a series, then its version), name the Mac and size it; then the restore
 * image is downloaded from Apple (resuming), the boot ROM fetched, the Mac's files made, and macOS
 * restored on it: its ROM boots in DFU mode and the restore runs over its USB port, as
 * Virtualization framework's installer does (Henge's installer, linked into libhayate.so).
 *
 * <p>Runs in the Macs' own process (":vm"): an install is a machine run, and the engine holds one per
 * process. It opens in the app's own task, over Home. The install itself is a {@link Job} of the
 * process, so the screen can be left and opened again (from Home or the notification) while it works.
 */
public final class NewMacActivity extends Activity {
    /** The stages shown while installing, in order. */
    static final int ST_DOWNLOAD = 0, ST_PREPARE = 1, ST_WRITE = 2, ST_FINISH = 3, STAGES = 4;
    /** Rough minutes for each stage on a phone like the Fold7 (the download's comes from its size). */
    private static final int[] MINUTES = {0, 5, 30, 10};

    /** An install in this process: its thread writes, the screen reads twice a second. */
    static final class Job {
        final Catalog.Release release;
        final String name;
        final boolean local;
        volatile int stage = ST_DOWNLOAD;
        volatile double fraction = -1;
        volatile String detail = "";
        volatile int minutesLeft = -1;
        volatile boolean cancelled, finished, ok;
        volatile String message = "";
        final long[] stageStart = new long[STAGES];

        Job(Catalog.Release release, String name, boolean local) {
            this.release = release;
            this.name = name;
            this.local = local;
        }

        void at(int stage, double fraction, String detail, int minutesLeft) {
            if (stage != this.stage || stageStart[stage] == 0) stageStart[stage] = System.currentTimeMillis();
            this.stage = stage;
            this.fraction = fraction;
            this.detail = detail;
            this.minutesLeft = minutesLeft;
        }
    }

    static volatile Job job;

    private final Handler main = new Handler(Looper.getMainLooper());
    private List<Catalog.Series> series;
    private Catalog.Series chosenSeries;
    private Catalog.Release chosen;
    private String nameValue;
    private int ramMb, diskIndex = 1;
    private boolean keepImage;
    private boolean onChooser;

    // The progress screen's views, one row per stage.
    private TextView[] stageBadge, stageTitle, stageNote, stageDetail;
    private ProgressBar[] stageBar;
    private LinearLayout[] stageRow;
    private TextView headline;
    private LinearLayout doneBox;

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        getWindow().setStatusBarColor(Ui.PAGE);
        getWindow().setNavigationBarColor(Ui.PAGE);
        if (job != null) {
            progress();
            return;
        }
        if (Native.state() != Native.NOT_STARTED) {
            // This process ran a Mac that has stopped, and the engine takes one machine per process:
            // open again in a fresh one (in this same task, over Home).
            startActivity(new Intent(this, NewMacActivity.class));
            finish();
            android.os.Process.killProcess(android.os.Process.myPid());
            return;
        }
        series = Catalog.load(this);
        ramMb = Machines.defaultRamMb(this);
        nameValue = uniqueName();
        chooser();
        Context app = getApplicationContext();
        new Thread(() -> {
            if (Catalog.refresh(app)) {
                List<Catalog.Series> fresh = Catalog.load(app);
                main.post(() -> {
                    if (!onChooser || isFinishing()) return;
                    series = fresh;
                    chooser();
                });
            }
        }, "hamachi-catalog").start();
    }

    // ---- What to install ----

    private String statusNote(Catalog.Release r) {
        switch (r.status()) {
            case Catalog.TESTED_OK: return getString(R.string.new_note_recommended);
            case Catalog.SUPPORTED: return getString(R.string.new_note_supported);
            default: return getString(R.string.new_note_untested_old);
        }
    }

    private int statusColor(Catalog.Release r) {
        return r.status() == Catalog.TESTED_OK ? Ui.ZONE_GREEN : r.status() == Catalog.SUPPORTED ? Ui.ACCENT : Ui.ZONE_YELLOW;
    }

    private void chooser() {
        onChooser = true;
        if (series.isEmpty()) {
            Ui.Page page = new Ui.Page(this, getString(R.string.new_title), getString(R.string.new_subtitle));
            page.column.addView(Ui.text(this, getString(R.string.err_no_catalog), 15, Ui.BAD));
            return;
        }
        if (chosenSeries == null || !series.contains(chosenSeries)) {
            // First time: the series of a tested release; after the list is refreshed: the same series and build.
            Catalog.Series pick = null;
            for (Catalog.Series s : series) {
                if (chosenSeries != null ? s.major == chosenSeries.major : s.preferred().status() == Catalog.TESTED_OK) {
                    pick = s;
                    break;
                }
            }
            String build = chosen != null ? chosen.build : null;
            chosenSeries = pick != null ? pick : series.get(0);
            chosen = null;
            for (Catalog.Release r : chosenSeries.releases) if (r.build.equals(build)) chosen = r;
            if (chosen == null) chosen = chosenSeries.preferred();
        }
        Ui.Page page = new Ui.Page(this, getString(R.string.new_title), getString(R.string.new_subtitle));
        LinearLayout col = page.column;

        // The series, as Reims-Go-style tiles in a row.
        col.addView(Ui.heading(this, getString(R.string.new_section_macos)));
        HorizontalScrollView strip = new HorizontalScrollView(this);
        strip.setHorizontalScrollBarEnabled(false);
        LinearLayout tiles = new LinearLayout(this);
        tiles.setPadding(0, 0, 0, Ui.dp(this, 4));
        strip.addView(tiles);
        for (Catalog.Series s : series) {
            LinearLayout t = new LinearLayout(this);
            t.setOrientation(LinearLayout.VERTICAL);
            t.setGravity(Gravity.CENTER_HORIZONTAL);
            t.setPadding(Ui.dp(this, 8), Ui.dp(this, 8), Ui.dp(this, 8), Ui.dp(this, 8));
            boolean on = s == chosenSeries;
            android.graphics.drawable.GradientDrawable bg = Ui.round(on ? Ui.CARD_PRESSED : Ui.CARD, 18, this);
            bg.setStroke(Ui.dp(this, 2), on ? Ui.ACCENT : Ui.CARD);
            t.setBackground(bg);
            SeriesArt art = new SeriesArt(this, s.major, false);
            t.addView(art, new LinearLayout.LayoutParams(Ui.dp(this, 64), Ui.dp(this, 64)));
            String sn = Catalog.seriesName(s.major);
            TextView label = Ui.text(this, sn != null ? sn : "macOS " + s.major, 13, on ? Ui.TEXT : Ui.DIM);
            label.setGravity(Gravity.CENTER);
            label.setPadding(0, Ui.dp(this, 6), 0, 0);
            if (on) label.setTypeface(Typeface.DEFAULT_BOLD);
            t.addView(label, new LinearLayout.LayoutParams(Ui.dp(this, 76), ViewGroup.LayoutParams.WRAP_CONTENT));
            t.setOnClickListener(v -> {
                chosenSeries = s;
                chosen = s.preferred();
                chooser();
            });
            LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            lp.rightMargin = Ui.dp(this, 10);
            tiles.addView(t, lp);
        }
        col.addView(strip);

        // The chosen series: its picture, name, versions and what the chosen one means here.
        LinearLayout card = Ui.card(this);
        card.setPadding(Ui.dp(this, 16), Ui.dp(this, 16), Ui.dp(this, 16), Ui.dp(this, 14));
        LinearLayout head = new LinearLayout(this);
        head.setGravity(Gravity.CENTER_VERTICAL);
        head.addView(new SeriesArt(this, chosenSeries.major, true), new LinearLayout.LayoutParams(Ui.dp(this, 112), Ui.dp(this, 70)));
        LinearLayout names = new LinearLayout(this);
        names.setOrientation(LinearLayout.VERTICAL);
        names.setPadding(Ui.dp(this, 14), 0, 0, 0);
        TextView sname = Ui.text(this, chosenSeries.name(), 20, Ui.TEXT);
        sname.setTypeface(Typeface.DEFAULT_BOLD);
        names.addView(sname);
        names.addView(Ui.text(this, getString(R.string.new_versions_count, chosenSeries.releases.size()), 13, Ui.DIM));
        head.addView(names, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        card.addView(head);

        TextView vlabel = Ui.text(this, getString(R.string.new_version), 13, Ui.DIM);
        vlabel.setPadding(0, Ui.dp(this, 14), 0, Ui.dp(this, 6));
        card.addView(vlabel);
        HorizontalScrollView vs = new HorizontalScrollView(this);
        vs.setHorizontalScrollBarEnabled(false);
        LinearLayout chips = new LinearLayout(this);
        vs.addView(chips);
        for (Catalog.Release r : chosenSeries.releases) {
            boolean on = r == chosen;
            TextView chip = Ui.text(this, r.version + (r.status() == Catalog.TESTED_OK ? "  ✓" : ""), 14, on ? 0xffffffff : Ui.TEXT);
            chip.setPadding(Ui.dp(this, 14), Ui.dp(this, 8), Ui.dp(this, 14), Ui.dp(this, 8));
            chip.setBackground(Ui.round(on ? Ui.ACCENT : 0xff2a2c32, 16, this));
            if (on) chip.setTypeface(Typeface.DEFAULT_BOLD);
            chip.setOnClickListener(v -> {
                chosen = r;
                chooser();
            });
            LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            lp.rightMargin = Ui.dp(this, 8);
            chips.addView(chip, lp);
        }
        card.addView(vs);

        TextView detail = Ui.text(this, chosen.name() + " (" + chosen.build + ") · "
            + (chosen.local(this) != null ? getString(R.string.new_on_phone_short) : getString(R.string.new_download_short, Ui.bytes(chosen.bytes))), 14, Ui.TEXT);
        detail.setPadding(0, Ui.dp(this, 12), 0, 0);
        card.addView(detail);
        TextView status = Ui.text(this, statusNote(chosen), 13, statusColor(chosen));
        status.setPadding(0, Ui.dp(this, 4), 0, 0);
        card.addView(status);
        LinearLayout.LayoutParams cp = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        cp.topMargin = Ui.dp(this, 12);
        col.addView(card, cp);

        // The Mac: name, memory (coloured by this phone's RAM), disk, keeping the image.
        col.addView(Ui.heading(this, getString(R.string.new_section_mac)));
        LinearLayout form = Ui.card(this);
        EditText name = Ui.field(this, nameValue, getString(R.string.settings_name_hint));
        name.addTextChangedListener(new TextWatcher() {
            @Override
            public void beforeTextChanged(CharSequence s, int a, int b, int c) {}

            @Override
            public void onTextChanged(CharSequence s, int a, int b, int c) {}

            @Override
            public void afterTextChanged(Editable e) {
                nameValue = e.toString();
            }
        });
        form.addView(name);
        Ui.memoryRow(form, getString(R.string.settings_macos_memory), ramMb, v -> ramMb = v);
        int[] sizes = {48, 64, 96, 128};
        Ui.choiceRow(form, getString(R.string.new_disk), new String[] {"48 GB", "64 GB", "96 GB", "128 GB"}, diskIndex, i -> diskIndex = i);
        Switch keep = Ui.toggleRow(form, getString(R.string.new_keep_image), getString(R.string.new_keep_image_note), keepImage);
        keep.setOnCheckedChangeListener((b, on) -> keepImage = on);
        col.addView(form);
        TextView note = Ui.text(this, getString(R.string.new_note), 13, Ui.DIM);
        note.setPadding(Ui.dp(this, 6), Ui.dp(this, 7), Ui.dp(this, 6), 0);
        col.addView(note);

        Ui.spacer(col, 20);
        TextView go = Ui.button(this, getString(R.string.new_install_named, chosen.name()), Ui.ACCENT, v -> {
            String n = nameValue.trim();
            start(n.isEmpty() ? "Mac" : n, ramMb, sizes[diskIndex], keepImage);
        });
        col.addView(go, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
    }

    private String uniqueName() {
        java.util.Set<String> names = new java.util.HashSet<>();
        for (Machines.Mac m : Machines.all(this)) names.add(m.name);
        String n = "Mac";
        for (int i = 2; names.contains(n); i++) n = "Mac " + i;
        return n;
    }

    // ---- Installing ----

    private void start(String name, int ram, int diskGb, boolean keep) {
        if (Native.state() != Native.NOT_STARTED || job != null) {
            alert(getString(R.string.new_busy_title), getString(R.string.new_busy));
            return;
        }
        Catalog.Release r = chosen;
        boolean local = r.local(this) != null;
        long need = (local ? 0 : r.bytes) + (24L << 30);
        long free = new StatFs(getFilesDir().getPath()).getAvailableBytes();
        if (free < need) {
            alert(getString(R.string.new_no_space_title), getString(R.string.new_no_space, r.name(), Ui.bytes(need), Ui.bytes(free)));
            return;
        }
        onChooser = false;
        Job j = new Job(r, name, local);
        j.stageStart[local ? ST_PREPARE : ST_DOWNLOAD] = System.currentTimeMillis();
        if (local) j.stage = ST_PREPARE;
        job = j;
        MacService.startInstall(this, name);
        progress();
        Context app = getApplicationContext();
        new Thread(() -> install(app, j, ram, diskGb, keep), "hamachi-install").start();
    }

    private void alert(String title, String message) {
        new AlertDialog.Builder(this, android.R.style.Theme_DeviceDefault_Dialog_Alert)
            .setTitle(title)
            .setMessage(message)
            .setPositiveButton(android.R.string.ok, null)
            .show();
    }

    private static int downloadMinutes(Catalog.Release r) {
        return (int) Math.max(1, Math.round(r.bytes / (25.0 * (1 << 20)) / 60)); // at about 25 MB/s
    }

    /** The stages, all of them listed, the current one large. */
    private void progress() {
        onChooser = false;
        Job j = job;
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        Ui.Page page = new Ui.Page(this, getString(R.string.inst_title), getString(R.string.inst_subtitle, j.release.name(), j.name));
        LinearLayout col = page.column;
        LinearLayout top = new LinearLayout(this);
        top.setGravity(Gravity.CENTER_VERTICAL);
        top.setPadding(0, Ui.dp(this, 16), 0, Ui.dp(this, 4));
        top.addView(new SeriesArt(this, j.release.major, false), new LinearLayout.LayoutParams(Ui.dp(this, 44), Ui.dp(this, 44)));
        headline = Ui.text(this, "", 15, Ui.DIM);
        headline.setPadding(Ui.dp(this, 12), 0, 0, 0);
        top.addView(headline, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        col.addView(top);

        String[] titles = {getString(R.string.stage_download), getString(R.string.stage_prepare), getString(R.string.stage_write),
            getString(R.string.stage_finish)};
        stageBadge = new TextView[STAGES];
        stageTitle = new TextView[STAGES];
        stageNote = new TextView[STAGES];
        stageDetail = new TextView[STAGES];
        stageBar = new ProgressBar[STAGES];
        stageRow = new LinearLayout[STAGES];
        for (int i = 0; i < STAGES; i++) {
            LinearLayout row = Ui.card(this);
            row.setPadding(Ui.dp(this, 16), Ui.dp(this, 12), Ui.dp(this, 16), Ui.dp(this, 12));
            LinearLayout line = new LinearLayout(this);
            line.setGravity(Gravity.CENTER_VERTICAL);
            TextView badge = Ui.text(this, String.valueOf(i + 1), 14, Ui.TEXT);
            badge.setGravity(Gravity.CENTER);
            badge.setTypeface(Typeface.DEFAULT_BOLD);
            line.addView(badge, new LinearLayout.LayoutParams(Ui.dp(this, 28), Ui.dp(this, 28)));
            LinearLayout texts = new LinearLayout(this);
            texts.setOrientation(LinearLayout.VERTICAL);
            texts.setPadding(Ui.dp(this, 12), 0, 0, 0);
            TextView title = Ui.text(this, titles[i], 15, Ui.TEXT);
            texts.addView(title);
            String est = i == ST_DOWNLOAD
                ? (j.local ? getString(R.string.stage_on_phone) : getString(R.string.stage_about_net, downloadMinutes(j.release), Ui.bytes(j.release.bytes)))
                : getString(R.string.stage_about, MINUTES[i]);
            TextView note = Ui.text(this, est, 12, Ui.FAINT);
            texts.addView(note);
            line.addView(texts, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
            row.addView(line);
            ProgressBar bar = Ui.bar(this);
            LinearLayout.LayoutParams bp = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            bp.topMargin = Ui.dp(this, 12);
            row.addView(bar, bp);
            TextView detail = Ui.text(this, "", 13, Ui.DIM);
            detail.setPadding(0, Ui.dp(this, 4), 0, 0);
            row.addView(detail);
            stageBadge[i] = badge;
            stageTitle[i] = title;
            stageNote[i] = note;
            stageDetail[i] = detail;
            stageBar[i] = bar;
            stageRow[i] = row;
            LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            lp.topMargin = Ui.dp(this, 10);
            col.addView(row, lp);
        }
        doneBox = new LinearLayout(this);
        doneBox.setOrientation(LinearLayout.VERTICAL);
        col.addView(doneBox);
        TextView keep = Ui.text(this, getString(R.string.inst_keep_open), 13, Ui.DIM);
        keep.setPadding(Ui.dp(this, 6), Ui.dp(this, 12), 0, 0);
        col.addView(keep);
        render();
    }

    private final Runnable tick = this::render;
    private boolean doneShown;

    private void render() {
        Job j = job;
        if (j == null || stageRow == null) return;
        int cur = j.finished && j.ok ? STAGES : j.stage;
        for (int i = 0; i < STAGES; i++) {
            boolean done = i < cur || (i == ST_DOWNLOAD && j.local), now = i == cur && !j.finished;
            boolean failedHere = j.finished && !j.ok && i == j.stage;
            stageBadge[i].setText(done ? "✓" : failedHere ? "!" : String.valueOf(i + 1));
            stageBadge[i].setTextColor(done || now || failedHere ? 0xffffffff : Ui.DIM);
            stageBadge[i].setBackground(Ui.round(done ? Ui.GOOD : failedHere ? Ui.BAD : now ? Ui.ACCENT : 0xff2a2c32, 14, this));
            stageTitle[i].setTextSize(now ? 20 : 15);
            stageTitle[i].setTypeface(now ? Typeface.DEFAULT_BOLD : Typeface.DEFAULT);
            stageTitle[i].setTextColor(now || failedHere ? Ui.TEXT : done ? Ui.DIM : Ui.FAINT);
            android.graphics.drawable.GradientDrawable bg = Ui.round(now ? Ui.CARD_PRESSED : Ui.CARD, 16, this);
            if (now) bg.setStroke(Ui.dp(this, 2), Ui.ACCENT);
            stageRow[i].setBackground(bg);
            stageBar[i].setVisibility(now ? View.VISIBLE : View.GONE);
            stageDetail[i].setVisibility(now && !j.detail.isEmpty() ? View.VISIBLE : View.GONE);
            if (now) {
                stageBar[i].setIndeterminate(j.fraction < 0);
                if (j.fraction >= 0) stageBar[i].setProgress((int) (j.fraction * 1000));
                stageDetail[i].setText(j.detail);
                if (j.minutesLeft >= 0) stageNote[i].setText(getString(R.string.stage_left, j.minutesLeft));
            }
        }
        // Minutes left in all: this stage's, then the estimates of those after it.
        if (!j.finished) {
            int left = j.minutesLeft >= 0 ? j.minutesLeft : MINUTES[Math.min(j.stage, STAGES - 1)];
            if (j.stage == ST_DOWNLOAD && j.minutesLeft < 0) left = downloadMinutes(j.release);
            for (int i = j.stage + 1; i < STAGES; i++) left += MINUTES[i];
            headline.setText(getString(R.string.inst_headline, j.stage + 1, STAGES, left));
            main.removeCallbacks(tick);
            main.postDelayed(tick, 500);
        } else if (!doneShown) {
            doneShown = true;
            getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            headline.setText(getString(j.ok ? R.string.inst_done : R.string.inst_failed));
            headline.setTextColor(j.ok ? Ui.GOOD : Ui.BAD);
            LinearLayout box = Ui.card(this);
            box.setPadding(Ui.dp(this, 18), Ui.dp(this, 16), Ui.dp(this, 18), Ui.dp(this, 16));
            TextView t = Ui.text(this, getString(j.ok ? R.string.inst_done : R.string.inst_failed), 20, j.ok ? Ui.GOOD : Ui.BAD);
            t.setTypeface(Typeface.DEFAULT_BOLD);
            box.addView(t);
            box.addView(Ui.text(this, j.message, 14, Ui.DIM));
            Ui.spacer(box, 14);
            TextView home = Ui.button(this, getString(R.string.inst_home), Ui.ACCENT, v -> home());
            box.addView(home, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
            LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            lp.topMargin = Ui.dp(this, 16);
            doneBox.addView(box, lp);
        }
    }

    @Override
    protected void onDestroy() {
        main.removeCallbacksAndMessages(null);
        super.onDestroy();
    }

    private static int stageOf(int step) {
        if (step <= 1) return ST_PREPARE; // finding the Mac, starting the restore (unpacking what it sends)
        if (step <= 3) return ST_WRITE; // writing macOS, checking it
        return ST_FINISH; // firmware, system files
    }

    private static String stepName(Context c, int step) {
        switch (step) {
            case 0: return c.getString(R.string.inst_step_finding);
            case 1: return c.getString(R.string.inst_step_starting);
            case 2: return c.getString(R.string.inst_step_writing);
            case 3: return c.getString(R.string.inst_step_checking);
            case 4: return c.getString(R.string.inst_step_firmware);
            case 6:
            case 7: return c.getString(R.string.inst_step_system);
            default: return c.getString(R.string.inst_step_other);
        }
    }

    private static void install(Context c, Job j, int ramMb, int diskGb, boolean keepImage) {
        File dir = null;
        try {
            // The Mac's folder and the marker first: Home leaves it out and starts no Mac while this works.
            dir = Machines.newDir(c, j.name);
            Files.write(Machines.installingFile(c).toPath(), dir.getAbsolutePath().getBytes(StandardCharsets.UTF_8));
            File ipsw = j.release.local(c);
            boolean downloaded = ipsw == null;
            if (ipsw == null) ipsw = download(c, j);
            if (j.cancelled) throw new Exception(c.getString(R.string.err_cancelled));
            j.at(ST_PREPARE, -1, c.getString(R.string.inst_rom_detail), -1);
            File rom = rom(c);
            j.at(ST_PREPARE, -1, c.getString(R.string.inst_preparing), -1);
            String err = Native.makeMachine(dir.getPath(), diskGb);
            if (err != null) throw new Exception(err);
            Files.copy(rom.toPath(), new File(dir, Machines.ROM).toPath(), StandardCopyOption.REPLACE_EXISTING);
            Machines.Mac mac = Machines.load(c, dir);
            mac.name = j.name;
            mac.ramMb = ramMb;
            Machines.save(c, mac);
            File log = new File(c.getFilesDir(), "install.log");
            // The restore needs 2 GB and gets at most 4: it caches all it writes in the memory it is given.
            int restoreRam = Math.min(Math.max(ramMb, 2048), 4096);
            int cpus = Math.max(1, Math.min(4, Runtime.getRuntime().availableProcessors()));
            err = Native.install(dir.getPath(), ipsw.getPath(), new File(dir, "restore").getPath(), restoreRam, cpus, log.getPath());
            if (err != null) throw new Exception(err);
            int done = Native.installDone(), failed = Native.installFailed();
            while (true) {
                Thread.sleep(1000);
                int step = Native.installStep();
                double p = Native.installProgress();
                if (step == done) break;
                if (step == failed) throw new Exception(c.getString(R.string.err_restore_failed));
                if (j.cancelled) throw new Exception(c.getString(R.string.err_cancelled));
                if (Native.state() != Native.RUNNING) {
                    // The restore ends with the machine restarting, and the restore tools finish a little after.
                    for (int i = 0; i < 90 && Native.installStep() != done; i++) Thread.sleep(1000);
                    if (Native.installStep() == done) break;
                    throw new Exception(c.getString(R.string.err_stopped));
                }
                int stage = stageOf(Math.max(0, step));
                boolean measured = step >= 2 && p > 0.01 && p < 1;
                int left = -1;
                if (stage != j.stage) j.at(stage, -1, "", -1);
                long since = System.currentTimeMillis() - j.stageStart[stage];
                if (measured && step == 2) left = (int) Math.ceil(since * (1 - p) / p / 60000.0);
                int min = (int) (since / 60000);
                j.at(stage, step >= 2 ? p : -1, stepName(c, step)
                    + (step >= 2 ? " · " + c.getString(R.string.inst_progress_detail, (int) (p * 100), min) : " · " + c.getString(R.string.inst_minutes, min)), left);
            }
            Files.write(new File(dir, Machines.INSTALLED).toPath(), j.release.name().getBytes(StandardCharsets.UTF_8));
            Machines.deleteTree(new File(dir, "restore"));
            Machines.installingFile(c).delete();
            Native.stop();
            if (!keepImage && downloaded) ipsw.delete();
            j.message = c.getString(R.string.inst_done_msg, j.release.name(), j.name);
            j.ok = true;
        } catch (Exception e) {
            // A half-installed Mac is no use, and its disk can be many gigabytes; the download stays.
            if (Native.running()) Native.stop();
            if (dir != null) Machines.forget(c, dir);
            Machines.installingFile(c).delete();
            j.message = e.getMessage() != null ? e.getMessage() : e.toString();
            j.ok = false;
        }
        j.finished = true;
        c.stopService(new Intent(c, MacService.class));
    }

    /** The boot ROM: the app's copy, another Mac's, or else fetched from Apple (a few MB of a restore image). */
    private static File rom(Context c) throws Exception {
        File own = new File(c.getFilesDir(), Machines.ROM);
        if (own.length() > 100_000) return own;
        for (Machines.Mac m : Machines.all(c)) {
            File r = new File(m.dir, Machines.ROM);
            if (r.canRead() && r.length() > 100_000) {
                Files.copy(r.toPath(), own.toPath(), StandardCopyOption.REPLACE_EXISTING);
                return own;
            }
        }
        if (!Native.fetchRom(own.getPath())) throw new Exception(c.getString(R.string.err_rom));
        return own;
    }

    /** The restore image, downloaded (resuming what an earlier try left) into the app's storage. */
    private static File download(Context c, Job j) throws Exception {
        File dest = j.release.file(c), part = new File(dest.getPath() + ".part");
        for (int attempt = 1; attempt <= 20 && !j.cancelled; attempt++) {
            try {
                if (fetch(c, j, part)) {
                    if (!part.renameTo(dest)) throw new Exception(c.getString(R.string.err_keep_download));
                    return dest;
                }
            } catch (java.io.IOException e) {
                j.at(ST_DOWNLOAD, -1, c.getString(R.string.inst_resuming, e.getMessage()), -1);
                Thread.sleep(3000);
            }
        }
        if (j.cancelled) throw new Exception(c.getString(R.string.err_cancelled));
        throw new Exception(c.getString(R.string.err_download_failed));
    }

    /** One try: continues from what part holds. True when it is all there. */
    private static boolean fetch(Context c, Job j, File part) throws Exception {
        long have = part.length();
        HttpURLConnection h = (HttpURLConnection) new URL(j.release.url).openConnection();
        h.setConnectTimeout(30_000);
        h.setReadTimeout(120_000);
        if (have > 0) h.setRequestProperty("Range", "bytes=" + have + "-");
        int code = h.getResponseCode();
        if (code == 416) return true; // nothing left
        if (code != 200 && code != 206) throw new Exception(c.getString(R.string.err_server, code));
        if (code == 200) have = 0; // no resuming: from the start
        long total = code == 206 ? have + h.getContentLengthLong() : h.getContentLengthLong();
        if (total <= 0) total = j.release.bytes;
        try (InputStream in = h.getInputStream(); RandomAccessFile out = new RandomAccessFile(part, "rw")) {
            out.setLength(have);
            out.seek(have);
            byte[] buf = new byte[1 << 20];
            long last = 0, startBytes = have, t0 = System.currentTimeMillis();
            int n;
            while ((n = in.read(buf)) > 0) {
                if (j.cancelled) return false;
                out.write(buf, 0, n);
                have += n;
                long now = System.currentTimeMillis();
                if (now - last > 400) {
                    double mbps = (have - startBytes) / 1048576.0 / Math.max(0.001, (now - t0) / 1000.0);
                    int left = (int) Math.ceil((total - have) / 1048576.0 / Math.max(0.1, mbps) / 60);
                    j.at(ST_DOWNLOAD, have / (double) total, c.getString(R.string.inst_download_detail, Ui.bytes(have), Ui.bytes(total),
                        String.format(java.util.Locale.US, "%.1f", mbps)), left);
                    last = now;
                }
            }
        } finally {
            h.disconnect();
        }
        return have >= total;
    }

    /** Home (under this screen in the task), ending this process when the engine ran in it. */
    private void home() {
        boolean used = Native.state() != Native.NOT_STARTED;
        job = null;
        finish();
        if (used) android.os.Process.killProcess(android.os.Process.myPid());
    }

    @Override
    public void onBackPressed() {
        Job j = job;
        if (j == null) {
            super.onBackPressed();
            return;
        }
        if (j.finished) {
            home();
            return;
        }
        new AlertDialog.Builder(this, android.R.style.Theme_DeviceDefault_Dialog_Alert)
            .setTitle(R.string.inst_stop_title)
            .setMessage(R.string.inst_stop_msg)
            .setPositiveButton(R.string.inst_stop, (d, w) -> {
                j.cancelled = true;
                if (Native.running()) Native.stop();
            })
            .setNegativeButton(R.string.inst_keep_going, null)
            .show();
    }
}
