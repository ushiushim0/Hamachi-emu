package dev.hayate.android;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.Intent;
import android.graphics.Typeface;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.widget.LinearLayout;
import android.widget.TextView;
import android.widget.Toast;

import java.io.File;
import java.util.List;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/**
 * Manages external Vulkan GPU drivers (Mesa Turnip, AdrenoTools .zip packages, standalone .so
 * drivers) for a Mac: detects device GPU, lists installed drivers, imports local .zip/.so files,
 * and fetches + downloads recommended drivers directly from GitHub Releases.
 */
public final class GpuDriversActivity extends Activity {
    private static final int REQ_IMPORT = 4001;

    private final Handler main = new Handler(Looper.getMainLooper());
    private final ExecutorService io = Executors.newCachedThreadPool();

    private Machines.Mac mac;
    private GpuDrivers.GpuInfo gpu;
    private LinearLayout installedCard;
    private LinearLayout onlineCard;
    private TextView onlineStatus;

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
        gpu = GpuDrivers.detectGpu();

        String sub = getString(R.string.settings_gpu_detected, gpu.deviceName, gpu.apiVersion);
        Ui.Page page = new Ui.Page(this, getString(R.string.gpu_title), sub);
        LinearLayout col = page.column;

        // Hardware GPU card
        col.addView(Ui.heading(this, getString(R.string.gpu_section_hardware)));
        LinearLayout hwCard = Ui.card(this);
        LinearLayout hwBox = new LinearLayout(this);
        hwBox.setOrientation(LinearLayout.VERTICAL);
        hwBox.setPadding(Ui.dp(this, 16), Ui.dp(this, 14), Ui.dp(this, 16), Ui.dp(this, 14));
        TextView gpuTitle = Ui.text(this, gpu.deviceName + " (Vulkan " + gpu.apiVersion + ")", 16, Ui.TEXT);
        gpuTitle.setTypeface(Typeface.DEFAULT_BOLD);
        hwBox.addView(gpuTitle);
        TextView gpuNote = Ui.text(this, familyDescription(gpu.family), 13,
            gpu.family == GpuDrivers.GpuFamily.NON_ADRENO ? Ui.DIM : Ui.GOOD);
        gpuNote.setPadding(0, Ui.dp(this, 4), 0, 0);
        hwBox.addView(gpuNote);
        Ui.addRow(hwCard, hwBox);
        col.addView(hwCard);

        // Installed drivers section
        LinearLayout instHead = new LinearLayout(this);
        instHead.setGravity(Gravity.CENTER_VERTICAL);
        instHead.addView(Ui.heading(this, getString(R.string.gpu_section_installed)),
            new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        TextView importBtn = Ui.pill(this, getString(R.string.gpu_import_btn), false, v -> pickFile());
        LinearLayout.LayoutParams ibp = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        ibp.topMargin = Ui.dp(this, 14);
        instHead.addView(importBtn, ibp);
        col.addView(instHead);

        installedCard = Ui.card(this);
        col.addView(installedCard);

        TextView hint = Ui.text(this, getString(R.string.gpu_restart_hint), 13, Ui.DIM);
        hint.setPadding(Ui.dp(this, 6), Ui.dp(this, 7), Ui.dp(this, 6), 0);
        col.addView(hint);

        // Online drivers section
        LinearLayout onlineHead = new LinearLayout(this);
        onlineHead.setGravity(Gravity.CENTER_VERTICAL);
        onlineHead.addView(Ui.heading(this, getString(R.string.gpu_section_online)),
            new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        TextView refreshBtn = Ui.pill(this, getString(R.string.gpu_refresh), false, v -> loadOnline());
        LinearLayout.LayoutParams rbp = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        rbp.topMargin = Ui.dp(this, 14);
        onlineHead.addView(refreshBtn, rbp);
        col.addView(onlineHead);

        onlineCard = Ui.card(this);
        col.addView(onlineCard);
        onlineStatus = Ui.text(this, "", 13, Ui.DIM);
        onlineStatus.setPadding(Ui.dp(this, 6), Ui.dp(this, 7), Ui.dp(this, 6), 0);
        col.addView(onlineStatus);

        refreshInstalled();
        loadOnline();
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        io.shutdownNow();
    }

    private String familyDescription(GpuDrivers.GpuFamily f) {
        switch (f) {
            case ADRENO_8XX: return getString(R.string.gpu_hw_adreno_8xx);
            case ADRENO_7XX: return getString(R.string.gpu_hw_adreno_7xx);
            case ADRENO_6XX: return getString(R.string.gpu_hw_adreno_6xx);
            case ADRENO_OTHER: return getString(R.string.gpu_hw_adreno_other);
            default: return getString(R.string.gpu_hw_non_adreno);
        }
    }

    private void refreshInstalled() {
        installedCard.removeAllViews();
        boolean defaultActive = mac.gpuDriverId == null || mac.gpuDriverId.isEmpty();
        Ui.addRow(installedCard, driverRow(
            getString(R.string.settings_gpu_system_default),
            gpu.deviceName,
            defaultActive,
            false,
            v -> selectDriver(""),
            null
        ));

        List<GpuDrivers.InstalledDriver> list = GpuDrivers.listInstalled(this);
        for (GpuDrivers.InstalledDriver d : list) {
            boolean active = d.id.equals(mac.gpuDriverId);
            String sub = d.libraryName + (d.author != null && !d.author.isEmpty() ? " · " + d.author : "");
            Ui.addRow(installedCard, driverRow(
                d.displayTitle(),
                sub,
                active,
                true,
                v -> selectDriver(d.id),
                v -> confirmDelete(d)
            ));
        }
    }

    private View driverRow(String title, String sub, boolean active, boolean canDelete,
                           View.OnClickListener onUse, View.OnClickListener onDelete) {
        LinearLayout row = new LinearLayout(this);
        row.setGravity(Gravity.CENTER_VERTICAL);
        row.setPadding(Ui.dp(this, 16), Ui.dp(this, 12), Ui.dp(this, 14), Ui.dp(this, 12));
        row.setBackground(Ui.pressable(this));
        row.setOnClickListener(onUse);

        LinearLayout info = new LinearLayout(this);
        info.setOrientation(LinearLayout.VERTICAL);
        TextView t = Ui.text(this, title, 15, Ui.TEXT);
        if (active) t.setTypeface(Typeface.DEFAULT_BOLD);
        info.addView(t);
        if (sub != null && !sub.isEmpty()) {
            info.addView(Ui.text(this, sub, 12, Ui.DIM));
        }
        row.addView(info, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));

        if (active) {
            TextView badge = Ui.text(this, "✓ " + getString(R.string.gpu_active_badge), 13, Ui.GOOD);
            badge.setTypeface(Typeface.DEFAULT_BOLD);
            badge.setPadding(Ui.dp(this, 8), 0, Ui.dp(this, 4), 0);
            row.addView(badge);
        } else {
            TextView use = Ui.pill(this, getString(R.string.gpu_use), false, onUse);
            use.setPadding(Ui.dp(this, 14), Ui.dp(this, 6), Ui.dp(this, 14), Ui.dp(this, 6));
            use.setTextSize(13);
            row.addView(use);
        }

        if (canDelete && onDelete != null) {
            TextView del = Ui.text(this, "✕", 16, Ui.BAD);
            del.setPadding(Ui.dp(this, 12), Ui.dp(this, 6), Ui.dp(this, 4), Ui.dp(this, 6));
            del.setContentDescription(getString(R.string.gpu_delete));
            del.setOnClickListener(onDelete);
            row.addView(del);
        }
        return row;
    }

    private void selectDriver(String id) {
        mac.gpuDriverId = id;
        Machines.save(this, mac);
        refreshInstalled();
    }

    private void confirmDelete(GpuDrivers.InstalledDriver d) {
        new AlertDialog.Builder(this, android.R.style.Theme_DeviceDefault_Dialog_Alert)
            .setMessage(getString(R.string.gpu_delete_confirm, d.displayTitle()))
            .setPositiveButton(R.string.gpu_delete, (dlg, w) -> {
                if (d.id.equals(mac.gpuDriverId)) {
                    mac.gpuDriverId = "";
                    Machines.save(this, mac);
                }
                GpuDrivers.deleteDriver(this, d.id);
                refreshInstalled();
            })
            .setNegativeButton(R.string.dialog_cancel, null)
            .show();
    }

    private void pickFile() {
        Intent in = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        in.addCategory(Intent.CATEGORY_OPENABLE);
        in.setType("*/*");
        startActivityForResult(in, REQ_IMPORT);
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == REQ_IMPORT && resultCode == RESULT_OK && data != null && data.getData() != null) {
            Uri uri = data.getData();
            io.execute(() -> {
                try {
                    GpuDrivers.InstalledDriver imported = GpuDrivers.importFromUri(this, uri);
                    main.post(() -> {
                        Toast.makeText(this, getString(R.string.gpu_import_ok, imported.displayTitle()), Toast.LENGTH_SHORT).show();
                        selectDriver(imported.id);
                    });
                } catch (Exception e) {
                    main.post(() -> Toast.makeText(this, getString(R.string.gpu_import_fail, e.getMessage()), Toast.LENGTH_LONG).show());
                }
            });
        }
    }

    private void loadOnline() {
        onlineCard.removeAllViews();
        onlineStatus.setText(R.string.gpu_loading);
        io.execute(() -> {
            try {
                List<GpuDrivers.OnlineDriver> catalog = GpuDrivers.fetchOnlineCatalog(gpu);
                main.post(() -> showOnline(catalog));
            } catch (Exception e) {
                main.post(() -> onlineStatus.setText(getString(R.string.gpu_fetch_error, e.getMessage())));
            }
        });
    }

    private void showOnline(List<GpuDrivers.OnlineDriver> catalog) {
        onlineCard.removeAllViews();
        if (catalog.isEmpty()) {
            onlineStatus.setText(R.string.gpu_no_online);
            return;
        }
        onlineStatus.setText("");
        for (GpuDrivers.OnlineDriver d : catalog) {
            Ui.addRow(onlineCard, onlineRow(d));
        }
    }

    private View onlineRow(GpuDrivers.OnlineDriver d) {
        LinearLayout row = new LinearLayout(this);
        row.setGravity(Gravity.CENTER_VERTICAL);
        row.setPadding(Ui.dp(this, 16), Ui.dp(this, 12), Ui.dp(this, 14), Ui.dp(this, 12));

        LinearLayout info = new LinearLayout(this);
        info.setOrientation(LinearLayout.VERTICAL);
        TextView title = Ui.text(this, d.title, 14, Ui.TEXT);
        title.setTypeface(Typeface.DEFAULT_BOLD);
        info.addView(title);

        String meta = (d.recommended ? getString(R.string.gpu_recommended_badge) + " · " : "") + d.notes;
        info.addView(Ui.text(this, meta, 12, d.recommended ? Ui.GOOD : Ui.DIM));
        row.addView(info, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));

        boolean already = GpuDrivers.findInstalled(this, d.id) != null;
        TextView btn = Ui.pill(this, already ? getString(R.string.gpu_installed_badge) : getString(R.string.gpu_download),
            d.recommended && !already, null);
        btn.setPadding(Ui.dp(this, 14), Ui.dp(this, 7), Ui.dp(this, 14), Ui.dp(this, 7));
        btn.setTextSize(13);
        if (already) btn.setAlpha(0.6f);
        btn.setOnClickListener(v -> {
            btn.setEnabled(false);
            btn.setText(getString(R.string.gpu_downloading, 0));
            io.execute(() -> {
                try {
                    GpuDrivers.InstalledDriver inst = GpuDrivers.downloadAndInstall(this, d, pct ->
                        main.post(() -> btn.setText(getString(R.string.gpu_downloading, pct))));
                    main.post(() -> {
                        btn.setText(R.string.gpu_installed_badge);
                        btn.setAlpha(0.6f);
                        btn.setEnabled(true);
                        Toast.makeText(this, getString(R.string.gpu_download_ok, inst.displayTitle()), Toast.LENGTH_SHORT).show();
                        selectDriver(inst.id);
                    });
                } catch (Exception e) {
                    main.post(() -> {
                        btn.setText(R.string.gpu_download);
                        btn.setEnabled(true);
                        Toast.makeText(this, getString(R.string.gpu_download_fail, e.getMessage()), Toast.LENGTH_LONG).show();
                    });
                }
            });
        });
        LinearLayout.LayoutParams bp = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        bp.leftMargin = Ui.dp(this, 10);
        row.addView(btn, bp);
        return row;
    }
}
