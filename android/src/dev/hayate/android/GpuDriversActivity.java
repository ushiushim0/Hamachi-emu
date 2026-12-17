package dev.hayate.android;

import android.app.Activity;
import android.content.Intent;
import android.graphics.Typeface;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.widget.FrameLayout;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.TextView;
import android.widget.Toast;

import java.io.File;
import java.util.List;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/**
 * Manages external Vulkan GPU drivers (Mesa Turnip, AdrenoTools .zip packages, standalone .so
 * drivers) in a flat hairline-separated list with sharp controls.
 */
public final class GpuDriversActivity extends Activity {
    private static final int REQ_IMPORT = 4001;

    private final Handler main = new Handler(Looper.getMainLooper());
    private final ExecutorService io = Executors.newCachedThreadPool();

    private Machines.Mac mac;
    private GpuDrivers.GpuInfo gpu;
    private Ui.Page page;
    private LinearLayout installedSec;
    private LinearLayout onlineSec;
    private TextView onlineStatus;
    private TextView refreshBtn;
    private LinearLayout warnBox;

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        String dir = getIntent().getStringExtra("dir");
        if (dir == null) {
            finish();
            return;
        }
        mac = Machines.load(this, new File(dir));

        page = new Ui.Page(this, getString(R.string.gpu_title), getString(R.string.gpu_subtitle_unknown), true);
        LinearLayout col = page.column;

        warnBox = new LinearLayout(this);
        warnBox.setOrientation(LinearLayout.VERTICAL);
        col.addView(warnBox);

        // Installed drivers section
        LinearLayout instHead = sectionHeader(getString(R.string.gpu_section_installed));
        TextView importBtn = Ui.pill(this, R.drawable.ic_import, getString(R.string.gpu_import_btn), false, v -> pickFile());
        importBtn.setTextSize(12.5f);
        importBtn.setPadding(Ui.dp(this, 10), Ui.dp(this, 6), Ui.dp(this, 12), Ui.dp(this, 6));
        instHead.addView(importBtn);
        col.addView(instHead);

        installedSec = Ui.card(this);
        col.addView(installedSec);

        // Online drivers section
        LinearLayout onlineHead = sectionHeader(getString(R.string.gpu_section_online));
        refreshBtn = Ui.pill(this, R.drawable.ic_refresh, getString(R.string.gpu_refresh), false, v -> loadOnline(true));
        refreshBtn.setTextSize(12.5f);
        refreshBtn.setPadding(Ui.dp(this, 10), Ui.dp(this, 6), Ui.dp(this, 12), Ui.dp(this, 6));
        onlineHead.addView(refreshBtn);
        col.addView(onlineHead);

        onlineSec = Ui.card(this);
        col.addView(onlineSec);
        onlineStatus = Ui.text(this, getString(R.string.gpu_loading), 12.5f, Ui.DIM);
        onlineStatus.setPadding(0, Ui.dp(this, 12), 0, 0);
        col.addView(onlineStatus);

        refreshInstalled();
        io.execute(() -> {
            GpuDrivers.GpuInfo detected = GpuDrivers.detectGpu();
            main.post(() -> {
                if (isFinishing() || isDestroyed()) return;
                gpu = detected;
                if (page.subtitleView != null) {
                    page.subtitleView.setText(gpu.deviceName + " · Vulkan " + gpu.apiVersion);
                }
                refreshInstalled();
                loadOnline(false);
            });
        });
    }

    private LinearLayout sectionHeader(String label) {
        LinearLayout row = new LinearLayout(this);
        row.setOrientation(LinearLayout.HORIZONTAL);
        row.setGravity(Gravity.CENTER_VERTICAL);
        row.setPadding(0, Ui.dp(this, 18), 0, Ui.dp(this, 8));
        TextView h = Ui.heading(this, label);
        h.setPadding(Ui.dp(this, 6), 0, Ui.dp(this, 6), 0);
        row.addView(h, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        return row;
    }

    @Override
    protected void onResume() {
        super.onResume();
        Ui.styleWindow(this, Ui.PAGE);
    }

    @Override
    protected void onDestroy() {
        super.onDestroy();
        io.shutdownNow();
    }

    private void refreshInstalled() {
        installedSec.removeAllViews();
        boolean defaultActive = mac.gpuDriverId == null || mac.gpuDriverId.isEmpty();
        // The warning, while this Mac would draw with the phone's own driver and it is too old.
        warnBox.removeAllViews();
        if (gpu != null && defaultActive && GpuDrivers.systemDriverTooOld()) {
            Ui.spacer(warnBox, 8);
            warnBox.addView(GpuDrivers.warningCard(this, GpuDrivers.tooOldMessage(this)));
        }
        Ui.addRow(installedSec, driverRow(
            getString(R.string.settings_gpu_system_default),
            gpu == null ? "" : GpuDrivers.systemDriverTooOld()
                ? gpu.deviceName + " · " + getString(R.string.vk_old_short, GpuDrivers.shortApi(gpu))
                : gpu.deviceName,
            defaultActive,
            false,
            v -> selectDriver(""),
            null
        ));

        List<GpuDrivers.InstalledDriver> list = GpuDrivers.listInstalled(this);
        for (GpuDrivers.InstalledDriver d : list) {
            boolean active = d.id.equals(mac.gpuDriverId);
            String sub = d.libraryName + (d.author != null && !d.author.isEmpty() ? " · " + d.author : "");
            Ui.addRow(installedSec, driverRow(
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
        row.setPadding(0, Ui.dp(this, 13), 0, Ui.dp(this, 13));
        row.setBackground(Ui.pressable(this));
        row.setOnClickListener(onUse);

        LinearLayout info = new LinearLayout(this);
        info.setOrientation(LinearLayout.VERTICAL);
        TextView t = Ui.text(this, title, 14.5f, Ui.TEXT);
        t.setTypeface(active ? Typeface.DEFAULT_BOLD : Ui.medium());
        info.addView(t);
        if (sub != null && !sub.isEmpty()) {
            TextView s = Ui.text(this, sub, 12, Ui.DIM);
            s.setPadding(0, Ui.dp(this, 2), 0, 0);
            info.addView(s);
        }
        row.addView(info, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));

        if (active) {
            TextView tag = Ui.statusTag(this, getString(R.string.gpu_active_badge), Ui.GOOD);
            LinearLayout.LayoutParams bp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            bp.leftMargin = Ui.dp(this, 10);
            row.addView(tag, bp);
        } else {
            TextView use = Ui.pill(this, getString(R.string.gpu_use), false, onUse);
            use.setPadding(Ui.dp(this, 12), Ui.dp(this, 6), Ui.dp(this, 12), Ui.dp(this, 6));
            use.setTextSize(12.5f);
            LinearLayout.LayoutParams up = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            up.leftMargin = Ui.dp(this, 10);
            row.addView(use, up);
        }

        if (canDelete && onDelete != null) {
            FrameLayout delBtn = new FrameLayout(this);
            int sz = Ui.dp(this, 36);
            LinearLayout.LayoutParams dp = new LinearLayout.LayoutParams(sz, sz);
            dp.leftMargin = Ui.dp(this, 6);
            delBtn.setBackground(Ui.pressable(this));
            delBtn.setContentDescription(getString(R.string.gpu_delete));
            ImageView trash = Ui.icon(this, R.drawable.ic_trash, 17, Ui.BAD);
            delBtn.addView(trash, new FrameLayout.LayoutParams(Ui.dp(this, 17), Ui.dp(this, 17), Gravity.CENTER));
            delBtn.setOnClickListener(onDelete);
            row.addView(delBtn, dp);
        }
        return row;
    }

    private void selectDriver(String id) {
        mac.gpuDriverId = id;
        Machines.save(this, mac);
        refreshInstalled();
    }

    private void confirmDelete(GpuDrivers.InstalledDriver d) {
        Ui.dialog(this,
            getString(R.string.gpu_delete),
            getString(R.string.gpu_delete_confirm, d.displayTitle()),
            getString(R.string.gpu_delete), Ui.BAD, () -> {
                if (d.id.equals(mac.gpuDriverId)) {
                    mac.gpuDriverId = "";
                    Machines.save(this, mac);
                }
                GpuDrivers.deleteDriver(this, d.id);
                refreshInstalled();
            },
            getString(R.string.dialog_cancel));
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

    private void loadOnline(boolean forceRefresh) {
        if (gpu == null) return;
        onlineSec.removeAllViews();
        if (gpu.family == GpuDrivers.GpuFamily.NON_ADRENO) {
            refreshBtn.setVisibility(View.GONE);
            onlineStatus.setText(R.string.gpu_online_non_adreno);
            return;
        }
        onlineStatus.setText(R.string.gpu_loading);
        refreshBtn.setEnabled(false);
        refreshBtn.setAlpha(0.45f);
        io.execute(() -> {
            try {
                List<GpuDrivers.OnlineDriver> catalog = GpuDrivers.fetchOnlineCatalog(this, gpu, forceRefresh);
                main.post(() -> {
                    if (isFinishing() || isDestroyed()) return;
                    refreshBtn.setEnabled(true);
                    refreshBtn.setAlpha(1f);
                    showOnline(catalog);
                });
            } catch (Exception e) {
                main.post(() -> {
                    if (isFinishing() || isDestroyed()) return;
                    refreshBtn.setEnabled(true);
                    refreshBtn.setAlpha(1f);
                    onlineStatus.setText(getString(R.string.gpu_fetch_error, e.getMessage()));
                });
            }
        });
    }

    private void showOnline(List<GpuDrivers.OnlineDriver> catalog) {
        onlineSec.removeAllViews();
        if (catalog.isEmpty()) {
            onlineStatus.setText(R.string.gpu_no_online);
            return;
        }
        onlineStatus.setText("");
        for (GpuDrivers.OnlineDriver d : catalog) {
            Ui.addRow(onlineSec, onlineRow(d));
        }
    }

    private View onlineRow(GpuDrivers.OnlineDriver d) {
        LinearLayout row = new LinearLayout(this);
        row.setGravity(Gravity.CENTER_VERTICAL);
        row.setPadding(0, Ui.dp(this, 13), 0, Ui.dp(this, 13));

        LinearLayout info = new LinearLayout(this);
        info.setOrientation(LinearLayout.VERTICAL);
        TextView title = Ui.text(this, d.title, 14, Ui.TEXT);
        title.setTypeface(Ui.medium());
        info.addView(title);

        LinearLayout metaRow = new LinearLayout(this);
        metaRow.setOrientation(LinearLayout.HORIZONTAL);
        metaRow.setGravity(Gravity.CENTER_VERTICAL);
        metaRow.setPadding(0, Ui.dp(this, 3), 0, 0);
        if (d.recommended) {
            TextView rec = Ui.statusTag(this, getString(R.string.gpu_recommended_badge), Ui.GOOD);
            LinearLayout.LayoutParams rp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            rp.rightMargin = Ui.dp(this, 8);
            metaRow.addView(rec, rp);
        }
        metaRow.addView(Ui.tnum(Ui.text(this, d.notes, 12, Ui.DIM)));
        info.addView(metaRow);
        row.addView(info, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));

        boolean already = GpuDrivers.findInstalled(this, d.id) != null;
        boolean primaryBtn = false; /* one coral action a screen: these are many */
        TextView btn = Ui.pill(this,
            already ? R.drawable.ic_check : R.drawable.ic_download,
            already ? getString(R.string.gpu_installed_badge) : getString(R.string.gpu_download),
            primaryBtn, null);
        btn.setPadding(Ui.dp(this, 10), Ui.dp(this, 7), Ui.dp(this, 12), Ui.dp(this, 7));
        btn.setTextSize(12.5f);
        if (already) btn.setAlpha(0.55f);
        btn.setOnClickListener(v -> {
            btn.setEnabled(false);
            int fg = primaryBtn ? Ui.PRIMARY_FG : Ui.TEXT;
            Ui.setLeadingIcon(this, btn, R.drawable.ic_download, 14, fg, 6);
            btn.setText(getString(R.string.gpu_downloading, 0));
            io.execute(() -> {
                try {
                    GpuDrivers.InstalledDriver inst = GpuDrivers.downloadAndInstall(this, d, pct ->
                        main.post(() -> btn.setText(getString(R.string.gpu_downloading, pct))));
                    main.post(() -> {
                        if (isFinishing() || isDestroyed()) return;
                        btn.setBackground(Ui.rippleFlat(Ui.SURFACE, Ui.RIPPLE_LIGHT));
                        btn.setTextColor(Ui.TEXT);
                        btn.setText(R.string.gpu_installed_badge);
                        Ui.setLeadingIcon(this, btn, R.drawable.ic_check, 14, Ui.TEXT, 6);
                        btn.setAlpha(0.55f);
                        btn.setEnabled(true);
                        Toast.makeText(this, getString(R.string.gpu_download_ok, inst.displayTitle()), Toast.LENGTH_SHORT).show();
                        selectDriver(inst.id);
                    });
                } catch (Exception e) {
                    main.post(() -> {
                        if (isFinishing() || isDestroyed()) return;
                        btn.setText(R.string.gpu_download);
                        btn.setEnabled(true);
                        Toast.makeText(this, getString(R.string.gpu_download_fail, e.getMessage()), Toast.LENGTH_LONG).show();
                    });
                }
            });
        });
        LinearLayout.LayoutParams bp = new LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        bp.leftMargin = Ui.dp(this, 10);
        row.addView(btn, bp);
        return row;
    }
}
