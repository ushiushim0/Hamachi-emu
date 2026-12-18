package dev.hayate.android;

import android.app.Activity;
import android.content.Context;
import android.view.Gravity;
import android.view.ViewGroup;
import android.widget.LinearLayout;
import android.widget.TextView;

import java.io.File;
import java.io.IOException;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

/**
 * The macOS restore images in the app's storage (12-25 GB each, downloads that did not finish too): listed, with a way
 * to delete them, in a Mac's settings and in About (there also for someone whose install failed and who has no Mac).
 */
final class RestoreImages {
    private static final String WHOLE = ".ipsw", PART = ".ipsw.part", AUTO = ".ipsw.auto";

    private static final class Image {
        File file;
        String build, name;
        boolean part;
    }

    private RestoreImages() {}

    private static File dir(Context c) {
        return new File(c.getFilesDir(), "restore-images");
    }

    private static List<Image> all(Context c) {
        List<Image> out = new ArrayList<>();
        File[] files = dir(c).listFiles();
        if (files == null) return out;
        Arrays.sort(files);
        List<Catalog.Series> catalog = null;
        for (File f : files) {
            String n = f.getName();
            Image i = new Image();
            i.part = n.endsWith(PART);
            if (!i.part && !n.endsWith(WHOLE)) continue;
            i.file = f;
            i.build = n.substring(0, n.length() - (i.part ? PART : WHOLE).length());
            i.name = i.build;
            if (catalog == null) catalog = Catalog.load(c);
            for (Catalog.Series s : catalog) for (Catalog.Release r : s.releases) if (r.build.equals(i.build)) i.name = r.name();
            out.add(i);
        }
        return out;
    }

    // ---- The install's side: an image downloaded without "Keep the restore image" goes once a Mac is made from it ----

    private static File auto(Context c, String build) {
        return new File(dir(c), build + AUTO);
    }

    /** Before the download: whether the image is only for this install. An install that fails leaves both the image
        (trying again needs no new download) and this note, so that the install that works in the end deletes it. */
    static void noteDownload(Context c, String build, boolean keep) {
        try {
            if (keep) auto(c, build).delete();
            else auto(c, build).createNewFile();
        } catch (IOException ignored) {
        }
    }

    /** After an install that worked. Images kept on purpose, by an earlier version of the app too, stay. */
    static void installed(Context c, Catalog.Release r, boolean keep) {
        File note = auto(c, r.build);
        if (!keep && note.exists()) r.file(c).delete();
        note.delete();
    }

    // ---- The screens' side ----

    /** Adds the section to a screen. */
    static void addSection(Activity a, LinearLayout col) {
        col.addView(Ui.heading(a, a.getString(R.string.images_section)));
        LinearLayout card = Ui.card(a);
        col.addView(card);
        fill(a, card);
    }

    private static void fill(Activity a, LinearLayout card) {
        card.removeAllViews();
        List<Image> images = all(a);
        for (Image i : images) Ui.addRow(card, row(a, card, i));
        TextView note = Ui.text(a, a.getString(images.isEmpty() ? R.string.images_none : R.string.images_note), 12, Ui.DIM);
        note.setPadding(0, Ui.dp(a, images.isEmpty() ? 14 : 2), 0, Ui.dp(a, 12));
        card.addView(note);
    }

    /** The image's name over its size, and the button: the row itself does nothing, so a stray touch cannot delete. */
    private static LinearLayout row(Activity a, LinearLayout card, Image i) {
        LinearLayout row = new LinearLayout(a);
        row.setGravity(Gravity.CENTER_VERTICAL);
        row.setPadding(0, Ui.dp(a, 10), 0, Ui.dp(a, 10));
        LinearLayout texts = new LinearLayout(a);
        texts.setOrientation(LinearLayout.VERTICAL);
        texts.addView(Ui.text(a, i.name, 15, Ui.TEXT));
        String size = Ui.bytes(i.file.length());
        texts.addView(Ui.text(a, i.part ? a.getString(R.string.images_unfinished, size) : size, 13, Ui.DIM));
        row.addView(texts, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        TextView delete = Ui.pill(a, a.getString(R.string.dialog_delete), false, v -> confirm(a, card, i));
        delete.setTextColor(Ui.BAD);
        delete.setContentDescription(a.getString(R.string.images_delete_title, i.name));
        row.addView(delete);
        return row;
    }

    private static void confirm(Activity a, LinearLayout card, Image i) {
        // The install reads the image to its end.
        if (Machines.installingFile(a).exists() && Machines.vmAlive(a)) {
            android.widget.Toast.makeText(a, R.string.images_busy, android.widget.Toast.LENGTH_LONG).show();
            return;
        }
        Ui.dialog(a, a.getString(R.string.images_delete_title, i.name),
            a.getString(R.string.images_delete_message, Ui.bytes(i.file.length())),
            a.getString(R.string.dialog_delete), Ui.BAD, () -> {
                if (i.file.delete()) auto(a, i.build).delete();
                fill(a, card);
            },
            a.getString(R.string.dialog_cancel));
    }
}
