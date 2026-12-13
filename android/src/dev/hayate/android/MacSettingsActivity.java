package dev.hayate.android;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.text.Editable;
import android.text.TextWatcher;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.Switch;
import android.widget.TextView;

import java.io.File;

/** One Mac's settings: name, memory, screen, GPU driver, input and startup, and storage. Saved as they change. */
public final class MacSettingsActivity extends Activity {
    private Machines.Mac mac;
    private TextView gpuDriverValue;

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        getWindow().setStatusBarColor(Ui.PAGE);
        getWindow().setNavigationBarColor(Ui.PAGE);
        String dir = getIntent().getStringExtra("dir");
        if (dir == null) {
            finish();
            return;
        }
        mac = Machines.load(this, new File(dir));
        boolean running = getIntent().getBooleanExtra("running", false);
        Ui.Page page = new Ui.Page(this, mac.name, mac.osName());
        LinearLayout col = page.column;
        if (running) note(col, getString(R.string.settings_running_note));

        col.addView(Ui.heading(this, getString(R.string.settings_section_name)));
        LinearLayout nameCard = Ui.card(this);
        EditText name = Ui.field(this, mac.name, getString(R.string.settings_name_hint));
        name.addTextChangedListener(new TextWatcher() {
            @Override
            public void beforeTextChanged(CharSequence s, int a, int b, int c) {}

            @Override
            public void onTextChanged(CharSequence s, int a, int b, int c) {}

            @Override
            public void afterTextChanged(Editable e) {
                String n = e.toString().trim();
                mac.name = n.isEmpty() ? "Mac" : n;
                save();
            }
        });
        nameCard.addView(name);
        col.addView(nameCard);

        col.addView(Ui.heading(this, getString(R.string.settings_section_memory)));
        LinearLayout hw = Ui.card(this);
        Ui.memoryRow(hw, getString(R.string.settings_macos_memory), mac.ramMb - mac.ramMb % 512, v -> {
            mac.ramMb = v;
            save();
        });
        Ui.sliderRow(hw, getString(R.string.settings_macos_cpus), 1, Machines.maxCpus(), 1, mac.cpus,
            v -> getString(R.string.settings_cpus_value, v), v -> {
                mac.cpus = v;
                save();
            });
        TextView cpuNote = Ui.text(this, getString(R.string.settings_cpus_note, Machines.defaultCpus()), 13, Ui.DIM);
        cpuNote.setPadding(Ui.dp(this, 16), 0, Ui.dp(this, 16), Ui.dp(this, 12));
        hw.addView(cpuNote);
        col.addView(hw);

        col.addView(Ui.heading(this, getString(R.string.settings_section_display)));
        LinearLayout scr = Ui.card(this);
        TextView scrNote = Ui.text(this, "", 13, Ui.DIM);
        Runnable describe = () -> {
            int[] s = Machines.screenSize(this, mac.screen, mac.adaptiveDisplay);
            StringBuilder sb = new StringBuilder();
            sb.append(getString(R.string.settings_display_note_base, s[0], s[1], s[2] > 0 ? " (HiDPI)" : ""));
            sb.append(getString(mac.adaptiveDisplay && mac.screen != Machines.SCREEN_WIDE
                ? R.string.settings_display_note_adaptive : R.string.settings_display_note_next_boot));
            if (mac.screen == Machines.SCREEN_SHARP) sb.append(getString(R.string.settings_display_note_sharp));
            if (mac.screen == Machines.SCREEN_STANDARD) sb.append(getString(R.string.settings_display_note_standard));
            scrNote.setText(sb.toString());
        };
        Ui.choiceRow(scr, getString(R.string.settings_resolution),
            new String[] {getString(R.string.settings_res_standard), getString(R.string.settings_res_sharp), getString(R.string.settings_res_wide)},
            mac.screen, v -> {
                mac.screen = v;
                save();
                describe.run();
            });
        Switch adaptive = Ui.toggleRow(scr, getString(R.string.settings_adaptive_title),
            getString(R.string.settings_adaptive_note), mac.adaptiveDisplay);
        adaptive.setOnCheckedChangeListener((b, on) -> {
            mac.adaptiveDisplay = on;
            save();
            describe.run();
        });
        col.addView(scr);
        describe.run();
        scrNote.setPadding(Ui.dp(this, 6), Ui.dp(this, 7), Ui.dp(this, 6), 0);
        col.addView(scrNote);

        // GPU Driver section
        col.addView(Ui.heading(this, getString(R.string.settings_section_gpu)));
        LinearLayout gpuCard = Ui.card(this);
        LinearLayout gpuRow = Ui.row(this, getString(R.string.settings_gpu_driver), currentDriverLabel() + "  ›", Ui.TEXT, v ->
            startActivity(new Intent(this, GpuDriversActivity.class).putExtra("dir", mac.dir.getAbsolutePath())));
        gpuDriverValue = (TextView) gpuRow.getChildAt(1);
        Ui.addRow(gpuCard, gpuRow);
        col.addView(gpuCard);
        GpuDrivers.GpuInfo info = GpuDrivers.detectGpu();
        note(col, getString(R.string.settings_gpu_detected, info.deviceName, info.apiVersion) + "\n"
            + getString(R.string.settings_gpu_note));

        col.addView(Ui.heading(this, getString(R.string.settings_section_input)));
        LinearLayout input = Ui.card(this);
        Ui.choiceRow(input, getString(R.string.settings_touch_mode),
            new String[] {getString(R.string.touch_direct), getString(R.string.touch_trackpad)}, mac.touch, v -> {
                mac.touch = v;
                save();
            });
        Ui.sliderRow(input, getString(R.string.settings_trackpad_speed), 50, 250, 10, mac.trackpadPercent, v -> v + "%", v -> {
            mac.trackpadPercent = v;
            save();
        });
        Switch reverse = Ui.toggleRow(input, getString(R.string.settings_reverse_scroll),
            getString(R.string.settings_reverse_scroll_note), mac.reverseScroll);
        reverse.setOnCheckedChangeListener((b, on) -> {
            mac.reverseScroll = on;
            save();
        });
        col.addView(input);
        note(col, getString(R.string.settings_input_note));

        col.addView(Ui.heading(this, getString(R.string.settings_section_startup)));
        LinearLayout other = Ui.card(this);
        Switch verbose = Ui.toggleRow(other, getString(R.string.settings_verbose_boot),
            getString(R.string.settings_verbose_boot_note), mac.verboseBoot);
        verbose.setOnCheckedChangeListener((b, on) -> {
            mac.verboseBoot = on;
            save();
        });
        col.addView(other);

        col.addView(Ui.heading(this, getString(R.string.settings_section_storage)));
        LinearLayout storage = Ui.card(this);
        LinearLayout st = new LinearLayout(this);
        st.setOrientation(LinearLayout.VERTICAL);
        st.setPadding(Ui.dp(this, 16), Ui.dp(this, 14), Ui.dp(this, 16), Ui.dp(this, 14));
        long used = mac.bytesUsed(), size = mac.diskBytes();
        st.addView(Ui.text(this, getString(R.string.settings_storage_usage, Ui.bytes(used), Ui.bytes(size)), 16, Ui.TEXT));
        ProgressBar bar = Ui.bar(this);
        bar.setProgress(size > 0 ? (int) Math.min(1000, used * 1000 / size) : 0);
        st.addView(bar);
        st.addView(Ui.text(this, mac.dir.getAbsolutePath(), 12, Ui.FAINT));
        Ui.addRow(storage, st);
        col.addView(storage);
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (mac != null) {
            mac = Machines.load(this, mac.dir);
            if (gpuDriverValue != null) gpuDriverValue.setText(currentDriverLabel() + "  ›");
        }
    }

    private String currentDriverLabel() {
        if (mac.gpuDriverId != null && !mac.gpuDriverId.isEmpty()) {
            GpuDrivers.InstalledDriver d = GpuDrivers.findInstalled(this, mac.gpuDriverId);
            if (d != null) return d.displayTitle();
        }
        return getString(R.string.settings_gpu_system_default);
    }

    private void note(LinearLayout col, String s) {
        TextView t = Ui.text(this, s, 13, Ui.DIM);
        t.setPadding(Ui.dp(this, 6), Ui.dp(this, 7), Ui.dp(this, 6), 0);
        col.addView(t);
    }

    private void save() {
        Machines.save(this, mac);
    }
}
