package dev.hayate.android;

import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.BlurMaskFilter;
import android.graphics.Canvas;
import android.graphics.LinearGradient;
import android.graphics.Paint;
import android.graphics.RadialGradient;
import android.graphics.Shader;
import android.graphics.Typeface;
import android.view.View;

/**
 * A macOS series' badge, Hamachi's own (nothing of Apple's or of other apps'): a sea at dusk in the
 * series' two colours, ripples spreading from a corner, and the series number in plain white. A tile
 * (square, for lists) or a screen (16:10, for the chosen version, with a "macOS" caption).
 */
final class SeriesArt extends View {
    /** major, light, deep. */
    private static final int[][] COLORS = {
        {27, 0xffffb08c, 0xff6c2a68},
        {26, 0xff8fd6f2, 0xff24388a},
        {15, 0xff9fe3c8, 0xff1d5868},
        {14, 0xffffc3a6, 0xff86305c},
        {13, 0xffffd68a, 0xff9c3f2a},
        {12, 0xffb9c7ff, 0xff2b3390},
        {11, 0xffa8dbff, 0xff1e4a8c},
    };
    private static final int[][] LATER = {
        {0xffcdb6ff, 0xff38298a},
        {0xffa6efd6, 0xff1c5a64},
        {0xffffcfa0, 0xff883838},
    };
    private static final int[] NONE = {0xffd5d9e3, 0xff4b5266};

    private int major;
    private final boolean screen;
    private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private Bitmap cache;
    private int cacheW, cacheH, cacheMajor = Integer.MIN_VALUE;

    /** {@code screen}: the 16:10 picture; else a square tile. */
    SeriesArt(Context c, int major, boolean screen) {
        super(c);
        this.major = major;
        this.screen = screen;
    }

    private void dropCache() {
        if (cache != null) {
            cache.recycle();
            cache = null;
        }
        cacheW = 0;
        cacheH = 0;
        cacheMajor = Integer.MIN_VALUE;
    }

    @Override
    protected void onDetachedFromWindow() {
        dropCache();
        super.onDetachedFromWindow();
    }

    void setMajor(int major) {
        if (this.major != major) {
            this.major = major;
            dropCache();
            invalidate();
        }
    }

    /** The series' light and deep colours. */
    static int[] colors(int major) {
        if (major <= 0) return NONE;
        for (int[] c : COLORS) if (c[0] == major) return new int[] {c[1], c[2]};
        if (major > COLORS[0][0]) return LATER[(major - COLORS[0][0] - 1) % LATER.length];
        int[] oldest = COLORS[COLORS.length - 1];
        return new int[] {oldest[1], oldest[2]};
    }

    @Override
    protected void onMeasure(int wSpec, int hSpec) {
        int w = MeasureSpec.getSize(wSpec);
        int h = screen ? w * 10 / 16 : w;
        if (MeasureSpec.getMode(hSpec) == MeasureSpec.EXACTLY) h = MeasureSpec.getSize(hSpec);
        setMeasuredDimension(w, h);
    }

    @Override
    protected void onDraw(Canvas out) {
        int iw = getWidth(), ih = getHeight();
        if (iw <= 0 || ih <= 0) return;
        if (cache == null || cacheW != iw || cacheH != ih || cacheMajor != major) {
            dropCache();
            cache = Bitmap.createBitmap(iw, ih, Bitmap.Config.ARGB_8888);
            cacheW = iw;
            cacheH = ih;
            cacheMajor = major;
            renderInto(new Canvas(cache), iw, ih);
        }
        out.drawBitmap(cache, 0, 0, null);
    }

    private static int mix(int a, int b, float t) {
        int r = 0;
        for (int s = 0; s < 32; s += 8) {
            int ca = a >>> s & 0xff, cb = b >>> s & 0xff;
            r |= Math.round(ca + (cb - ca) * t) << s;
        }
        return r;
    }

    private void renderInto(Canvas canvas, float w, float h) {
        int[] c = colors(major);
        int light = c[0], deep = c[1], mid = mix(light, deep, 0.5f);
        float m = Math.max(w, h), unit = Math.min(w, h) / 100f;
        paint.reset();
        paint.setAntiAlias(true);

        // The sky and sea: light at the top left, deep at the bottom right.
        paint.setShader(new LinearGradient(0, 0, w * 0.6f, h, new int[] {light, mid, deep}, new float[] {0, 0.45f, 1}, Shader.TileMode.CLAMP));
        canvas.drawRect(0, 0, w, h, paint);
        // A low sun's glow, top right.
        paint.setShader(new RadialGradient(w * 0.82f, h * 0.18f, m * 0.42f, 0x66ffffff, 0x00ffffff, Shader.TileMode.CLAMP));
        canvas.drawRect(0, 0, w, h, paint);
        paint.setShader(null);

        // Ripples spreading from the bottom left, each fainter than the last.
        paint.setStyle(Paint.Style.STROKE);
        float cx = w * 0.08f, cy = h * 1.02f;
        float[] radii = {0.30f, 0.52f, 0.76f, 1.02f};
        for (int i = 0; i < radii.length; i++) {
            paint.setStrokeWidth(Math.max(1f, (2.4f - i * 0.4f) * unit));
            paint.setColor(((int) (0x55 - i * 0x10) << 24) | 0xffffff);
            canvas.drawCircle(cx, cy, m * radii[i], paint);
        }
        paint.setStyle(Paint.Style.FILL);
        // A deeper band of sea along the bottom.
        paint.setShader(new LinearGradient(0, h * 0.62f, 0, h, deep & 0x00ffffff, (deep & 0x00ffffff) | 0x8c000000, Shader.TileMode.CLAMP));
        canvas.drawRect(0, h * 0.62f, w, h, paint);
        paint.setShader(null);

        // The number, solid white over a soft shadow; on the screen, "macOS" above it.
        String text = major > 0 ? String.valueOf(major) : "?";
        float ts = (screen ? 46 : text.length() > 2 ? 40 : 54) * unit;
        paint.setTypeface(Typeface.create(Typeface.DEFAULT, 800, false));
        paint.setTextSize(ts);
        paint.setLetterSpacing(-0.05f);
        paint.setTextAlign(screen ? Paint.Align.LEFT : Paint.Align.CENTER);
        Paint.FontMetrics fm = paint.getFontMetrics();
        float x = screen ? w * 0.08f : w / 2, base = screen ? h * 0.84f : h / 2 - (fm.ascent + fm.descent) / 2;
        paint.setColor((deep & 0x00ffffff) | 0x80000000);
        paint.setMaskFilter(new BlurMaskFilter(Math.max(1f, 3f * unit), BlurMaskFilter.Blur.NORMAL));
        canvas.drawText(text, x, base + 1.2f * unit, paint);
        paint.setMaskFilter(null);
        paint.setColor(0xffffffff);
        canvas.drawText(text, x, base, paint);
        if (screen) {
            paint.setTypeface(Typeface.create(Typeface.DEFAULT, 600, false));
            paint.setTextSize(9 * unit);
            paint.setLetterSpacing(0.02f);
            paint.setColor(0xd9ffffff);
            canvas.drawText("macOS", x + 1.5f * unit, base + fm.ascent * 0.86f - 2 * unit, paint);
        }
    }
}
