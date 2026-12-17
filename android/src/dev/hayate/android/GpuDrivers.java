package dev.hayate.android;

import android.content.Context;
import android.database.Cursor;
import android.net.Uri;
import android.provider.OpenableColumns;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.BufferedInputStream;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Comparator;
import java.util.List;
import java.util.Locale;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;
import java.util.regex.Matcher;
import java.util.regex.Pattern;
import java.util.zip.ZipEntry;
import java.util.zip.ZipInputStream;

/**
 * Manages external Vulkan GPU drivers (AdrenoTools .zip packages such as Mesa Turnip / Qualcomm
 * drivers, and standalone .so files), GPU hardware detection, and online GitHub release discovery.
 */
final class GpuDrivers {
    enum GpuFamily {
        ADRENO_8XX,
        ADRENO_7XX,
        ADRENO_6XX,
        ADRENO_OTHER,
        NON_ADRENO
    }

    static final class GpuInfo {
        final String deviceName;
        final String vendorId;
        final String apiVersion;
        final GpuFamily family;
        final int adrenoModel;

        GpuInfo(String deviceName, String vendorId, String apiVersion, GpuFamily family, int adrenoModel) {
            this.deviceName = deviceName;
            this.vendorId = vendorId;
            this.apiVersion = apiVersion;
            this.family = family;
            this.adrenoModel = adrenoModel;
        }
    }

    static final class InstalledDriver {
        final String id;
        final String name;
        final String version;
        final String author;
        final String description;
        final String libraryName;
        final String source;
        final File dir;

        InstalledDriver(String id, String name, String version, String author, String description,
                        String libraryName, String source, File dir) {
            this.id = id;
            this.name = name;
            this.version = version;
            this.author = author;
            this.description = description;
            this.libraryName = libraryName;
            this.source = source;
            this.dir = dir;
        }

        String displayTitle() {
            if (version != null && !version.isEmpty() && !name.contains(version)) {
                return name + " (" + version + ")";
            }
            return name;
        }
    }

    static final class OnlineDriver {
        final String id;
        final String repo;
        final String title;
        final String assetName;
        final String version;
        final String downloadUrl;
        final long sizeBytes;
        final boolean recommended;
        final String notes;
        /** The SHA-256 GitHub lists for the file (hex), or "" for files uploaded before it listed them. */
        final String sha256;

        OnlineDriver(String id, String repo, String title, String assetName, String version,
                     String downloadUrl, long sizeBytes, boolean recommended, String notes, String sha256) {
            this.id = id;
            this.repo = repo;
            this.title = title;
            this.assetName = assetName;
            this.version = version;
            this.downloadUrl = downloadUrl;
            this.sizeBytes = sizeBytes;
            this.recommended = recommended;
            this.notes = notes;
            this.sha256 = sha256;
        }
    }

    interface ProgressCallback {
        void onProgress(int percent);
    }

    private static volatile GpuInfo cachedGpu;

    private GpuDrivers() {}

    /** Detects the device's Vulkan GPU via libhayate's Native.gpuInfo(). */
    static GpuInfo detectGpu() {
        GpuInfo g = cachedGpu;
        if (g != null) return g;
        String raw = "";
        try {
            raw = Native.gpuInfo();
        } catch (Throwable ignored) {
        }
        String name = "Unknown GPU", vendor = "", api = "1.0";
        if (raw != null && !raw.isEmpty()) {
            String[] parts = raw.split("\\|");
            if (parts.length >= 1 && !parts[0].isEmpty()) name = parts[0];
            if (parts.length >= 2) vendor = parts[1];
            if (parts.length >= 3) api = parts[2];
        }
        GpuFamily family = GpuFamily.NON_ADRENO;
        int model = 0;
        boolean isQualcomm = "0x5143".equalsIgnoreCase(vendor) || name.toLowerCase(Locale.US).contains("adreno");
        if (isQualcomm) {
            Matcher m = Pattern.compile("(\\d{3})").matcher(name);
            if (m.find()) {
                try {
                    model = Integer.parseInt(m.group(1));
                } catch (NumberFormatException ignored) {
                }
            }
            if (model >= 800 && model < 900) family = GpuFamily.ADRENO_8XX;
            else if (model >= 700 && model < 800) family = GpuFamily.ADRENO_7XX;
            else if (model >= 600 && model < 700) family = GpuFamily.ADRENO_6XX;
            else family = GpuFamily.ADRENO_OTHER;
        }
        // For testing the warning on a phone whose driver is new enough: a file in the app's own
        // folder (only `run-as` on a debug build can put it there) names the version to act as.
        File fake = new File("/data/data/dev.hayate.android/files/debug-vk-api");
        if (fake.isFile()) {
            try {
                api = new String(java.nio.file.Files.readAllBytes(fake.toPath()), java.nio.charset.StandardCharsets.UTF_8).trim();
            } catch (IOException ignored) {
            }
        }
        g = new GpuInfo(name, vendor, api, family, model);
        cachedGpu = g;
        return g;
    }

    /** The Vulkan version the Mac's screen needs: the GPU (pvg-vk) asks for 1.2. */
    static final int NEED_MAJOR = 1, NEED_MINOR = 2;

    /**
     * Whether the phone's own Vulkan driver is too old to draw the Mac (it offers less than 1.2).
     * False when the GPU could not be read: then nothing is known, and no warning is shown.
     * Call it off the main thread the first time (it creates a Vulkan instance).
     */
    static boolean systemDriverTooOld() {
        GpuInfo g = detectGpu();
        if (g.vendorId.isEmpty()) return false;
        String[] p = g.apiVersion.split("\\.");
        try {
            int major = Integer.parseInt(p[0]), minor = p.length > 1 ? Integer.parseInt(p[1]) : 0;
            return major < NEED_MAJOR || (major == NEED_MAJOR && minor < NEED_MINOR);
        } catch (NumberFormatException e) {
            return false;
        }
    }

    /** systemDriverTooOld() once the GPU has been read; false before (for the main thread). */
    static boolean cachedTooOld() {
        return cachedGpu != null && systemDriverTooOld();
    }

    /** "1.1" from "1.1.128": the version as the warning names it. */
    static String shortApi(GpuInfo g) {
        String[] p = g.apiVersion.split("\\.");
        return p.length >= 2 ? p[0] + "." + p[1] : g.apiVersion;
    }

    /** Whether this Mac will draw with the phone's own driver, and that driver is too old. */
    static boolean macCannotDraw(Context c, Machines.Mac mac) {
        boolean custom = mac.gpuDriverId != null && !mac.gpuDriverId.isEmpty() && envForDriver(c, mac.gpuDriverId) != null;
        return !custom && systemDriverTooOld();
    }

    /** The warning's text: what is wrong, and on Adreno the fix (Turnip). */
    static String tooOldMessage(Context c) {
        GpuInfo g = detectGpu();
        boolean adreno = g.family != GpuFamily.NON_ADRENO;
        return c.getString(adreno ? R.string.vk_old_body_adreno : R.string.vk_old_body_other, shortApi(g));
    }

    /** A card with the warning: a title in the warning color, then the text. */
    static android.widget.LinearLayout warningCard(Context c, String body) {
        android.widget.LinearLayout card = Ui.card(c);
        card.setPadding(Ui.dp(c, 16), Ui.dp(c, 14), Ui.dp(c, 16), Ui.dp(c, 14));
        android.widget.TextView t = Ui.text(c, c.getString(R.string.vk_old_title), 15, Ui.WARN);
        t.setTypeface(android.graphics.Typeface.DEFAULT_BOLD);
        card.addView(t);
        android.widget.TextView b = Ui.text(c, body, 13.5f, Ui.DIM);
        b.setPadding(0, Ui.dp(c, 6), 0, 0);
        card.addView(b);
        return card;
    }

    static File driversRoot(Context c) {
        File d = new File(c.getFilesDir(), "gpu-drivers");
        if (!d.exists()) d.mkdirs();
        return d;
    }

    /** Lists all installed custom GPU drivers. */
    static List<InstalledDriver> listInstalled(Context c) {
        List<InstalledDriver> out = new ArrayList<>();
        File[] dirs = driversRoot(c).listFiles(File::isDirectory);
        if (dirs == null) return out;
        java.util.Arrays.sort(dirs, Comparator.comparing(File::getName));
        for (File d : dirs) {
            InstalledDriver drv = readDriver(d);
            if (drv != null) out.add(drv);
        }
        return out;
    }

    static InstalledDriver findInstalled(Context c, String id) {
        if (id == null || id.isEmpty()) return null;
        File dir = new File(driversRoot(c), sanitizeId(id));
        return dir.isDirectory() ? readDriver(dir) : null;
    }

    private static InstalledDriver readDriver(File dir) {
        File meta = new File(dir, "driver.json");
        if (!meta.isFile()) return null;
        try {
            String txt = new String(Files.readAllBytes(meta.toPath()), StandardCharsets.UTF_8);
            JSONObject o = new JSONObject(txt);
            String lib = o.optString("libraryName", "");
            if (lib.isEmpty() || !new File(dir, lib).isFile()) return null;
            return new InstalledDriver(
                o.optString("id", dir.getName()),
                o.optString("name", dir.getName()),
                o.optString("version", ""),
                o.optString("author", ""),
                o.optString("description", ""),
                lib,
                o.optString("source", "local"),
                dir
            );
        } catch (Exception e) {
            return null;
        }
    }

    static boolean deleteDriver(Context c, String id) {
        if (id == null || id.isEmpty()) return false;
        File dir = new File(driversRoot(c), sanitizeId(id));
        return deleteRecursive(dir);
    }

    private static boolean deleteRecursive(File f) {
        if (f == null || !f.exists()) return false;
        if (f.isDirectory()) {
            File[] children = f.listFiles();
            if (children != null) {
                for (File ch : children) deleteRecursive(ch);
            }
        }
        return f.delete();
    }

    /**
     * Builds the Native.setEnv string to activate the selected custom GPU driver, or null for
     * System Default (or if the driver/shim is missing).
     */
    static String envForDriver(Context c, String driverId) {
        if (driverId == null || driverId.isEmpty()) return null;
        InstalledDriver drv = findInstalled(c, driverId);
        if (drv == null) return null;
        String nativeDir = c.getApplicationInfo().nativeLibraryDir;
        File shim = new File(nativeDir, "libhayate_vk_shim.so");
        if (!shim.exists()) return null;
        File tmpDir = new File(c.getCacheDir(), "hayate-tmp");
        tmpDir.mkdirs();
        return "HV_PVG_VK_LOADER=" + shim.getAbsolutePath()
            + ";HAYATE_VK_HOOK_DIR=" + nativeDir
            + ";HAYATE_VK_DRIVER_DIR=" + drv.dir.getAbsolutePath() + "/"
            + ";HAYATE_VK_DRIVER_LIB=" + drv.libraryName
            + ";HAYATE_VK_TMP_DIR=" + tmpDir.getAbsolutePath();
    }

    /** Imports either an AdrenoTools .zip package or a standalone .so library from a content Uri. */
    static InstalledDriver importFromUri(Context c, Uri uri) throws IOException {
        String filename = queryDisplayName(c, uri);
        if (filename == null || filename.isEmpty()) filename = "custom_driver.zip";
        String lower = filename.toLowerCase(Locale.US);
        try (InputStream raw = c.getContentResolver().openInputStream(uri)) {
            if (raw == null) throw new IOException("Cannot open selected file");
            BufferedInputStream in = new BufferedInputStream(raw);
            in.mark(4);
            byte[] magic = new byte[4];
            int n = in.read(magic);
            in.reset();
            boolean isZip = n >= 2 && magic[0] == 'P' && magic[1] == 'K';
            boolean isElf = n >= 4 && magic[0] == 0x7f && magic[1] == 'E' && magic[2] == 'L' && magic[3] == 'F';
            if (isZip || lower.endsWith(".zip")) {
                return installFromZipStream(c, in, null, stripExt(filename), "import");
            } else if (isElf || lower.endsWith(".so")) {
                return installFromSoStream(c, in, filename);
            } else {
                throw new IOException("Unsupported file format (expected .zip or .so)");
            }
        }
    }

    static InstalledDriver installFromSoStream(Context c, InputStream in, String filename) throws IOException {
        String cleanName = new File(filename).getName();
        if (!cleanName.endsWith(".so")) cleanName = cleanName + ".so";
        String id = uniqueId(c, sanitizeId(stripExt(cleanName)));
        File dir = new File(driversRoot(c), id);
        if (!dir.mkdirs() && !dir.isDirectory()) throw new IOException("Cannot create driver dir");
        try {
            File target = new File(dir, cleanName);
            copyStream(in, target);
            target.setReadable(true, false);
            target.setExecutable(true, false);
            writeDriverJson(dir, id, stripExt(cleanName), "custom", "Imported .so", cleanName, cleanName, "local");
            return readDriver(dir);
        } catch (IOException e) {
            deleteRecursive(dir);
            throw e;
        }
    }

    /** Extracts an AdrenoTools .zip package into files/gpu-drivers/<id>/ and registers it. */
    static InstalledDriver installFromZipStream(Context c, InputStream in, String preferredId,
                                                String fallbackName, String source) throws IOException {
        String id = preferredId != null && !preferredId.isEmpty()
            ? sanitizeId(preferredId)
            : uniqueId(c, sanitizeId(fallbackName));
        File dir = new File(driversRoot(c), id);
        if (dir.exists()) deleteRecursive(dir);
        if (!dir.mkdirs()) throw new IOException("Cannot create driver dir");

        String metaJson = null;
        String firstSo = null;
        String adrenoSo = null;
        try (ZipInputStream zis = new ZipInputStream(new BufferedInputStream(in))) {
            ZipEntry entry;
            while ((entry = zis.getNextEntry()) != null) {
                if (entry.isDirectory()) continue;
                String baseName = new File(entry.getName()).getName();
                if (baseName.isEmpty() || baseName.equals(".") || baseName.equals("..")) continue;
                if (baseName.equalsIgnoreCase("meta.json")) {
                    metaJson = readStreamToString(zis, 128 * 1024);
                    continue;
                }
                if (baseName.endsWith(".so") || baseName.contains(".so.")) {
                    File outFile = new File(dir, baseName);
                    String canonDir = dir.getCanonicalPath() + File.separator;
                    if (!outFile.getCanonicalPath().startsWith(canonDir)) continue;
                    copyStream(zis, outFile);
                    outFile.setReadable(true, false);
                    outFile.setExecutable(true, false);
                    if (firstSo == null) firstSo = baseName;
                    if (baseName.toLowerCase(Locale.US).contains("vulkan")) adrenoSo = baseName;
                }
            }
        } catch (IOException e) {
            deleteRecursive(dir);
            throw e;
        }

        String name = fallbackName;
        String version = "";
        String author = "";
        String desc = "";
        String libName = adrenoSo != null ? adrenoSo : firstSo;
        if (metaJson != null) {
            try {
                JSONObject m = new JSONObject(metaJson);
                if (!m.optString("name", "").isEmpty()) name = m.optString("name");
                version = m.optString("driverVersion", m.optString("version", ""));
                author = m.optString("author", "");
                desc = m.optString("description", "");
                String ml = m.optString("libraryName", "");
                if (!ml.isEmpty() && new File(dir, ml).isFile()) libName = ml;
            } catch (Exception ignored) {
            }
        }
        if (libName == null || !new File(dir, libName).isFile()) {
            deleteRecursive(dir);
            throw new IOException("No .so Vulkan driver library found inside zip");
        }
        writeDriverJson(dir, id, name, version, author, desc, libName, source);
        return readDriver(dir);
    }

    /** Downloads an online driver .zip with progress updates and installs it. */
    static InstalledDriver downloadAndInstall(Context c, OnlineDriver drv, ProgressCallback progress) throws IOException {
        HttpURLConnection conn = openGet(drv.downloadUrl);
        File tmp = new File(c.getCacheDir(), "drv_dl_" + System.currentTimeMillis() + ".zip");
        try {
            int code = conn.getResponseCode();
            if (code != 200) throw new IOException("HTTP " + code);
            long total = conn.getContentLengthLong();
            if (total <= 0) total = drv.sizeBytes;
            MessageDigest sha;
            try {
                sha = MessageDigest.getInstance("SHA-256");
            } catch (NoSuchAlgorithmException e) {
                throw new IOException(e);
            }
            long got = 0;
            try (InputStream in = conn.getInputStream(); FileOutputStream out = new FileOutputStream(tmp)) {
                byte[] buf = new byte[32768];
                long done = 0;
                int lastPct = -1, r;
                while ((r = in.read(buf)) != -1) {
                    out.write(buf, 0, r);
                    sha.update(buf, 0, r);
                    got += r;
                    done += r;
                    if (total > 0 && progress != null) {
                        int pct = (int) Math.min(99, done * 100 / total);
                        if (pct != lastPct) {
                            lastPct = pct;
                            progress.onProgress(pct);
                        }
                    }
                }
            }
            /* The file must be the one GitHub lists, byte for byte: a driver runs inside the Mac's process. */
            if (drv.sizeBytes > 0 && got != drv.sizeBytes) throw new IOException("The download is incomplete (" + got + " of " + drv.sizeBytes + " bytes).");
            String hex = hex(sha.digest());
            if (!drv.sha256.isEmpty() && !drv.sha256.equalsIgnoreCase(hex))
                throw new IOException("The download does not match the SHA-256 GitHub lists for it; it was not installed.");
            try (FileInputStream fis = new FileInputStream(tmp)) {
                InstalledDriver installed = installFromZipStream(c, fis, drv.id, drv.title, drv.repo);
                if (progress != null) progress.onProgress(100);
                return installed;
            }
        } finally {
            tmp.delete();
            conn.disconnect();
        }
    }

    private static final long CATALOG_CACHE_TTL_MS = 10 * 60 * 1000L;

    static List<OnlineDriver> fetchOnlineCatalog(GpuInfo gpu) throws IOException {
        return fetchOnlineCatalog(null, gpu, true);
    }

    /**
     * Fetches the latest AdrenoTools/Turnip driver releases concurrently from curated GitHub
     * repositories, with a 10-minute on-disk cache. Returns empty immediately on non-Adreno GPUs.
     */
    static List<OnlineDriver> fetchOnlineCatalog(Context c, GpuInfo gpu, boolean forceRefresh) throws IOException {
        if (gpu == null || gpu.family == GpuFamily.NON_ADRENO) {
            return Collections.emptyList();
        }
        File cacheFile = c != null
            ? new File(c.getCacheDir(), "gpu_catalog_" + gpu.family.name().toLowerCase(Locale.US) + "_" + gpu.adrenoModel + ".json")
            : null;
        if (!forceRefresh && cacheFile != null && cacheFile.isFile()
            && (System.currentTimeMillis() - cacheFile.lastModified()) < CATALOG_CACHE_TTL_MS) {
            List<OnlineDriver> cached = readCatalogCache(cacheFile);
            if (cached != null) return cached;
        }

        // Curated open-source & AdrenoTools driver feeds
        final String[][] feeds = new String[][] {
            {"The412Banner/Banners-Turnip", "2"},
            {"whitebelyash/AdrenoToolsDrivers", "2"},
            {"Weab-chan/freedreno_turnip-CI", "2"},
            {"K11MCH1/AdrenoToolsDrivers", "3"}
        };

        ExecutorService pool = Executors.newFixedThreadPool(feeds.length);
        List<Future<List<OnlineDriver>>> futures = new ArrayList<>();
        try {
            for (final String[] feed : feeds) {
                futures.add(pool.submit(() -> fetchFeed(gpu, feed[0], Integer.parseInt(feed[1]))));
            }
            List<OnlineDriver> out = new ArrayList<>();
            IOException lastErr = null;
            long deadline = System.currentTimeMillis() + 14_000L;
            for (Future<List<OnlineDriver>> f : futures) {
                long rem = Math.max(250L, deadline - System.currentTimeMillis());
                try {
                    out.addAll(f.get(rem, TimeUnit.MILLISECONDS));
                } catch (Exception e) {
                    Throwable cause = e.getCause();
                    lastErr = cause instanceof IOException ? (IOException) cause : new IOException(e.getMessage(), e);
                }
            }
            if (out.isEmpty() && lastErr != null) throw lastErr;

            Collections.sort(out, (a, b) -> {
                if (a.recommended != b.recommended) return a.recommended ? -1 : 1;
                return a.title.compareToIgnoreCase(b.title);
            });
            if (cacheFile != null && !out.isEmpty()) writeCatalogCache(cacheFile, out);
            return out;
        } finally {
            pool.shutdownNow();
        }
    }

    private static List<OnlineDriver> fetchFeed(GpuInfo gpu, String repo, int perPage) throws IOException {
        List<OnlineDriver> out = new ArrayList<>();
        String json = httpGetString("https://api.github.com/repos/" + repo + "/releases?per_page=" + perPage);
        try {
            JSONArray arr = new JSONArray(json);
            for (int i = 0; i < arr.length(); i++) {
                JSONObject rel = arr.getJSONObject(i);
                String tag = rel.optString("tag_name", "");
                JSONArray assets = rel.optJSONArray("assets");
                if (assets == null) continue;
                for (int j = 0; j < assets.length(); j++) {
                    JSONObject a = assets.getJSONObject(j);
                    String assetName = a.optString("name", "");
                    String lower = assetName.toLowerCase(Locale.US);
                    if (!lower.endsWith(".zip")) continue;
                    if (lower.contains("-linux") || lower.contains("-wayland")) continue;
                    String url = a.optString("browser_download_url", "");
                    if (url.isEmpty()) continue;
                    long size = a.optLong("size", 0);
                    String digest = a.optString("digest", "");
                    String sha256 = digest.startsWith("sha256:") ? digest.substring(7) : "";

                    boolean rec = isRecommendedFor(gpu, repo, lower);
                    if (!isRelevantFor(gpu, repo, lower)) continue;

                    String id = sanitizeId(repo.replace('/', '_') + "_" + stripExt(assetName));
                    String title = stripExt(assetName).replace('_', ' ');
                    String notes = repo + " · " + Ui.bytes(size);
                    out.add(new OnlineDriver(id, repo, title, assetName, tag, url, size, rec, notes, sha256));
                }
            }
        } catch (Exception e) {
            throw new IOException("Parse error for " + repo, e);
        }
        return out;
    }

    private static List<OnlineDriver> readCatalogCache(File f) {
        try {
            String txt = new String(Files.readAllBytes(f.toPath()), StandardCharsets.UTF_8);
            JSONArray arr = new JSONArray(txt);
            List<OnlineDriver> out = new ArrayList<>(arr.length());
            for (int i = 0; i < arr.length(); i++) {
                JSONObject o = arr.getJSONObject(i);
                out.add(new OnlineDriver(
                    o.getString("id"), o.getString("repo"), o.getString("title"),
                    o.getString("assetName"), o.optString("version", ""),
                    o.getString("downloadUrl"), o.optLong("sizeBytes", 0),
                    o.optBoolean("recommended", false), o.optString("notes", ""), o.optString("sha256", "")
                ));
            }
            return out;
        } catch (Exception ignored) {
            return null;
        }
    }

    private static void writeCatalogCache(File f, List<OnlineDriver> list) {
        try {
            JSONArray arr = new JSONArray();
            for (OnlineDriver d : list) {
                JSONObject o = new JSONObject();
                o.put("id", d.id);
                o.put("repo", d.repo);
                o.put("title", d.title);
                o.put("assetName", d.assetName);
                o.put("version", d.version);
                o.put("downloadUrl", d.downloadUrl);
                o.put("sizeBytes", d.sizeBytes);
                o.put("recommended", d.recommended);
                o.put("notes", d.notes);
                o.put("sha256", d.sha256);
                arr.put(o);
            }
            Files.write(f.toPath(), arr.toString().getBytes(StandardCharsets.UTF_8));
        } catch (Exception ignored) {
        }
    }

    private static boolean isRecommendedFor(GpuInfo gpu, String repo, String lowerAsset) {
        switch (gpu.family) {
            case ADRENO_8XX:
                // Adreno 830 / Gen 8 needs A8xx or Mainline Turnip v30+ builds
                return lowerAsset.contains("a8xx") || lowerAsset.contains("banners-aio")
                    || repo.equals("whitebelyash/AdrenoToolsDrivers");
            case ADRENO_7XX:
                if (lowerAsset.contains("a8xx")) return false;
                if (gpu.adrenoModel == 710 || gpu.adrenoModel == 720) return lowerAsset.contains("710-720") || lowerAsset.contains("banners-aio");
                return lowerAsset.contains("banners-aio")
                    || repo.equals("whitebelyash/AdrenoToolsDrivers")
                    || (repo.equals("Weab-chan/freedreno_turnip-CI") && !lowerAsset.contains("experimental") && !lowerAsset.contains("8g2"));
            case ADRENO_6XX:
                return !lowerAsset.contains("a8xx") && !lowerAsset.contains("710-720") && !lowerAsset.contains("8g2")
                    && (repo.equals("Weab-chan/freedreno_turnip-CI") || lowerAsset.contains("banners-aio"));
            case ADRENO_OTHER:
                return lowerAsset.contains("banners-aio") || repo.equals("whitebelyash/AdrenoToolsDrivers");
            default:
                return false;
        }
    }

    private static boolean isRelevantFor(GpuInfo gpu, String repo, String lowerAsset) {
        // Keep the list clean and focused rather than listing 15 noisy variants per release
        if (repo.equals("The412Banner/Banners-Turnip")) {
            if (gpu.family == GpuFamily.ADRENO_8XX) {
                return lowerAsset.contains("a8xx") || lowerAsset.contains("banners-aio");
            }
            if (gpu.adrenoModel == 710 || gpu.adrenoModel == 720) {
                return lowerAsset.contains("710-720") || lowerAsset.contains("banners-aio");
            }
            return lowerAsset.contains("banners-aio") || lowerAsset.contains("a8xx")
                || (!lowerAsset.contains("710-720") && !lowerAsset.contains("8g2"));
        }
        return true;
    }

    private static String hex(byte[] b) {
        StringBuilder s = new StringBuilder(b.length * 2);
        for (byte x : b) s.append(String.format(Locale.US, "%02x", x & 0xff));
        return s.toString();
    }

    private static HttpURLConnection openGet(String urlStr) throws IOException {
        URL u = new URL(urlStr);
        HttpURLConnection c = (HttpURLConnection) u.openConnection();
        c.setConnectTimeout(10_000);
        c.setReadTimeout(20_000);
        c.setInstanceFollowRedirects(true);
        c.setRequestProperty("User-Agent", "Hamachi-Android/1.0");
        c.setRequestProperty("Accept", "application/vnd.github+json, */*");
        return c;
    }

    private static String httpGetString(String urlStr) throws IOException {
        HttpURLConnection c = openGet(urlStr);
        try {
            int code = c.getResponseCode();
            if (code != 200) throw new IOException("HTTP " + code);
            return readStreamToString(c.getInputStream(), 2 * 1024 * 1024);
        } finally {
            c.disconnect();
        }
    }

    private static String readStreamToString(InputStream in, int maxBytes) throws IOException {
        ByteArrayOutputStream bos = new ByteArrayOutputStream();
        byte[] buf = new byte[8192];
        int total = 0, r;
        while ((r = in.read(buf)) != -1) {
            total += r;
            if (total > maxBytes) break;
            bos.write(buf, 0, r);
        }
        return new String(bos.toByteArray(), StandardCharsets.UTF_8);
    }

    private static void copyStream(InputStream in, File dst) throws IOException {
        try (FileOutputStream out = new FileOutputStream(dst)) {
            byte[] buf = new byte[32768];
            int r;
            while ((r = in.read(buf)) != -1) out.write(buf, 0, r);
        }
    }

    private static void writeDriverJson(File dir, String id, String name, String version, String author,
                                        String desc, String libName, String source) throws IOException {
        try {
            JSONObject o = new JSONObject();
            o.put("id", id);
            o.put("name", name);
            o.put("version", version);
            o.put("author", author);
            o.put("description", desc);
            o.put("libraryName", libName);
            o.put("source", source);
            Files.write(new File(dir, "driver.json").toPath(), o.toString(2).getBytes(StandardCharsets.UTF_8));
        } catch (Exception e) {
            throw new IOException("Failed to write driver metadata", e);
        }
    }

    private static String queryDisplayName(Context c, Uri uri) {
        try (Cursor cur = c.getContentResolver().query(uri, new String[] {OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (cur != null && cur.moveToFirst()) return cur.getString(0);
        } catch (Exception ignored) {
        }
        String last = uri.getLastPathSegment();
        return last != null ? new File(last).getName() : null;
    }

    private static String stripExt(String name) {
        int dot = name.lastIndexOf('.');
        return dot > 0 ? name.substring(0, dot) : name;
    }

    private static String sanitizeId(String s) {
        String clean = s.replaceAll("[^a-zA-Z0-9._-]", "_");
        if (clean.length() > 64) clean = clean.substring(0, 64);
        return clean.isEmpty() ? "driver" : clean;
    }

    private static String uniqueId(Context c, String base) {
        File root = driversRoot(c);
        if (!new File(root, base).exists()) return base;
        for (int i = 2; i < 1000; i++) {
            String cand = base + "_" + i;
            if (!new File(root, cand).exists()) return cand;
        }
        return base + "_" + System.currentTimeMillis();
    }
}
