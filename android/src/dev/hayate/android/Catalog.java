package dev.hayate.android;

import android.content.Context;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.InputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * The macOS versions a new Mac can have: every restore image Apple publishes for virtual Macs
 * (VirtualMac2,1, macOS 12 and later), grouped by series (macOS 26 Tahoe, 15 Sequoia...). The list
 * ships with the app (res/raw/macos_releases.json) and is refreshed from ipsw.me's public catalog
 * of Apple's download links, kept in the app's files for the next time.
 */
final class Catalog {
    /** Builds Hamachi is tested with. */
    private static final String[] TESTED = {"25G83", "26B123"};
    private static final String SOURCE = "https://api.ipsw.me/v4/device/VirtualMac2,1?type=ipsw";

    static final int TESTED_OK = 0, SUPPORTED = 1, UNTESTED = 2;

    static final class Release {
        final String version, build, url;
        final long bytes;
        final int major;

        Release(String version, String build, String url, long bytes) {
            this.version = version;
            this.build = build;
            this.url = url;
            this.bytes = bytes;
            int m = 0;
            try {
                m = Integer.parseInt(version.split("\\.")[0]);
            } catch (NumberFormatException ignored) {
            }
            this.major = m;
        }

        /** "macOS Tahoe 26.6.2", "macOS 27.2". */
        String name() {
            String series = seriesName(major);
            return series != null ? "macOS " + series + " " + version : "macOS " + version;
        }

        /** {@link #TESTED_OK}, {@link #SUPPORTED} (the GPU is built for macOS 26 and later) or {@link #UNTESTED}. */
        int status() {
            for (String t : TESTED) if (t.equals(build)) return TESTED_OK;
            return major >= 26 ? SUPPORTED : UNTESTED;
        }

        /** Where its download goes in the app's storage. */
        File file(Context c) {
            File d = new File(c.getFilesDir(), "restore-images");
            d.mkdirs();
            return new File(d, build + ".ipsw");
        }

        /** Its whole image on this phone (an earlier download, or one adb put in /data/local/tmp/hayate), or null. */
        File local(Context c) {
            File f = file(c);
            if (f.length() > bytes / 2) return f;
            File shell = new File("/data/local/tmp/hayate", build + ".ipsw");
            return shell.canRead() && shell.length() > bytes / 2 ? shell : null;
        }
    }

    /** A series: its major version and its releases, newest first. */
    static final class Series {
        final int major;
        final List<Release> releases = new ArrayList<>();

        Series(int major) {
            this.major = major;
        }

        String name() {
            String n = seriesName(major);
            return n != null ? "macOS " + n : "macOS " + major;
        }

        /** The release to offer first: a tested one, else the newest. */
        Release preferred() {
            for (Release r : releases) if (r.status() == TESTED_OK) return r;
            return releases.get(0);
        }
    }

    /** Apple's names for its macOS series (macOS 27's name is not known here: it shows as its number). */
    static String seriesName(int major) {
        switch (major) {
            case 26: return "Tahoe";
            case 15: return "Sequoia";
            case 14: return "Sonoma";
            case 13: return "Ventura";
            case 12: return "Monterey";
            case 11: return "Big Sur";
            default: return null;
        }
    }

    /** The series major of an installed Mac's macOS name ("macOS Tahoe 26.6.2"), or 0. */
    static int majorOf(String name) {
        if (name == null) return 0;
        java.util.regex.Matcher m = java.util.regex.Pattern.compile("(\\d{2})(?:\\.\\d+)*\\s*$").matcher(name.trim());
        if (m.find()) return Integer.parseInt(m.group(1));
        for (int k = 11; k <= 26; k++) {
            String s = seriesName(k);
            if (s != null && name.contains(s)) return k;
        }
        return 0;
    }

    private static File cache(Context c) {
        return new File(c.getFilesDir(), "macos-releases.json");
    }

    /** The series, newest first: from the last refresh, else the list the app shipped with. */
    static List<Series> load(Context c) {
        List<Release> all = null;
        try {
            File f = cache(c);
            if (f.length() > 100) all = parse(new String(Files.readAllBytes(f.toPath()), StandardCharsets.UTF_8));
        } catch (Exception ignored) {
        }
        if (all == null || all.isEmpty()) {
            try (InputStream in = c.getResources().openRawResource(R.raw.macos_releases)) {
                all = parse(new String(readAll(in), StandardCharsets.UTF_8));
            } catch (Exception e) {
                all = new ArrayList<>();
            }
        }
        return group(all);
    }

    /** Fetches the current list (on a worker thread): true when it changed what {@link #load} gives. */
    static boolean refresh(Context c) {
        try {
            HttpURLConnection h = (HttpURLConnection) new URL(SOURCE).openConnection();
            h.setConnectTimeout(10_000);
            h.setReadTimeout(15_000);
            h.setRequestProperty("Accept", "application/json");
            if (h.getResponseCode() != 200) return false;
            String body;
            try (InputStream in = h.getInputStream()) {
                body = new String(readAll(in), StandardCharsets.UTF_8);
            } finally {
                h.disconnect();
            }
            JSONArray fw = new JSONObject(body).getJSONArray("firmwares");
            JSONArray out = new JSONArray();
            for (int i = 0; i < fw.length(); i++) {
                JSONObject f = fw.getJSONObject(i);
                String url = f.optString("url");
                if (!url.startsWith("https://updates.cdn-apple.com/") && !url.startsWith("https://updates-http.cdn-apple.com/")) continue;
                out.put(new JSONObject().put("version", f.getString("version")).put("build", f.getString("buildid"))
                    .put("url", url).put("size", f.optLong("filesize")));
            }
            if (out.length() == 0) return false;
            String s = out.toString();
            File f = cache(c);
            String old = f.exists() ? new String(Files.readAllBytes(f.toPath()), StandardCharsets.UTF_8) : "";
            if (s.equals(old)) return false;
            Files.write(f.toPath(), s.getBytes(StandardCharsets.UTF_8));
            return true;
        } catch (Exception e) {
            return false;
        }
    }

    private static List<Release> parse(String json) throws Exception {
        JSONArray a = new JSONArray(json);
        List<Release> out = new ArrayList<>();
        for (int i = 0; i < a.length(); i++) {
            JSONObject o = a.getJSONObject(i);
            Release r = new Release(o.getString("version"), o.getString("build"), o.getString("url"), o.optLong("size"));
            if (r.major >= 12 && r.bytes > 0) out.add(r);
        }
        return out;
    }

    private static List<Series> group(List<Release> all) {
        all.sort((a, b) -> compareVersions(b.version, a.version));
        Map<Integer, Series> by = new LinkedHashMap<>();
        for (Release r : all) {
            Series s = by.get(r.major);
            if (s == null) by.put(r.major, s = new Series(r.major));
            s.releases.add(r);
        }
        return new ArrayList<>(by.values());
    }

    static int compareVersions(String a, String b) {
        String[] x = a.split("\\."), y = b.split("\\.");
        for (int i = 0; i < Math.max(x.length, y.length); i++) {
            int p = i < x.length ? num(x[i]) : 0, q = i < y.length ? num(y[i]) : 0;
            if (p != q) return Integer.compare(p, q);
        }
        return 0;
    }

    private static int num(String s) {
        try {
            return Integer.parseInt(s);
        } catch (NumberFormatException e) {
            return 0;
        }
    }

    private static byte[] readAll(InputStream in) throws java.io.IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        byte[] buf = new byte[16384];
        int n;
        while ((n = in.read(buf)) > 0) out.write(buf, 0, n);
        return out.toByteArray();
    }

    private Catalog() {}
}
