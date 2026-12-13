package dev.hayate.android;

import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.BlurMaskFilter;
import android.graphics.Canvas;
import android.graphics.LinearGradient;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.Shader;
import android.graphics.Typeface;
import android.view.View;

/**
 * A macOS series' badge, drawn (nothing of Apple's): its own colour gradient with soft waves, and the
 * series number in glass over it. The look follows Reims-Go's version art: a tile (square, for lists)
 * or a screen (16:10, for the chosen version).
 */
final class SeriesArt extends View {
    private static final int[][] COLORS = {
        {26, 0xfff6e8cf, 0xffebc8b4, 0xffa597d8, 0xff5450b4},
        {15, 0xffddf2e8, 0xff86ccb8, 0xff3f8ea3, 0xff22446e},
        {14, 0xffffe5d2, 0xfff5a48d, 0xffd6688f, 0xff6a3f8e},
        {13, 0xfffff1cc, 0xfff7b95e, 0xffdf7140, 0xff83372b},
        {12, 0xffe4ecff, 0xff91b1f4, 0xff5b70df, 0xff2f3592},
        {11, 0xffe5f5ff, 0xff88c9ee, 0xff3f86d0, 0xff233f88},
    };
    private static final int[][] LATER = {
        {0xfff3e9ff, 0xffc6a8f0, 0xff7d6ad8, 0xff3c348f},
        {0xffe8f7f0, 0xff9fd8c0, 0xff4f9fa6, 0xff2a4f73},
        {0xfffff0e0, 0xfff3b98d, 0xffd77a74, 0xff6e3f72},
    };
    private static final int[] NONE = {0xffeef0f4, 0xffc9ceda, 0xff8d95a9, 0xff4b5266};

    private int major;
    private final boolean screen;
    private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Path hi = new Path(), band = new Path(), shade = new Path(), line = new Path();
    private Bitmap cache;
    private int cacheW, cacheH, cacheMajor = Integer.MIN_VALUE;

    /** {@code screen}: the 16:10 picture; else a square tile. */
    SeriesArt(Context c, int major, boolean screen) {
        super(c);
        this.major = major;
        this.screen = screen;
        // Reims-Go's waves, in a 100 x 100 box stretched over the picture.
        hi.moveTo(-5, 40);
        hi.cubicTo(16, 14, 40, 60, 70, 32);
        hi.cubicTo(100, 4, 104, 8, 105, 6);
        hi.lineTo(105, -5);
        hi.lineTo(-5, -5);
        hi.close();
        band.moveTo(-5, 58);
        band.cubicTo(24, 30, 54, 80, 105, 36);
        band.lineTo(105, 50);
        band.cubicTo(56, 90, 26, 46, -5, 72);
        band.close();
        shade.moveTo(-5, 74);
        shade.cubicTo(22, 50, 52, 94, 80, 64);
        shade.cubicTo(108, 34, 104, 46, 105, 46);
        shade.lineTo(105, 105);
        shade.lineTo(-5, 105);
        shade.close();
        line.moveTo(-5, 58);
        line.cubicTo(24, 30, 54, 80, 105, 36);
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

    static int[] colors(int major) {
        if (major <= 0) return NONE;
        for (int[] c : COLORS) if (c[0] == major) return new int[] {c[1], c[2], c[3], c[4]};
        if (major > 26) return LATER[(major - 27) % LATER.length];
        return new int[] {COLORS[5][1], COLORS[5][2], COLORS[5][3], COLORS[5][4]};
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

    private void renderInto(Canvas canvas, float w, float h) {
        int[] c = colors(major);
        // Reims-Go's two shapes, in their own units (a 64 x 64 tile, a 160 x 100 screen).
        float pw = screen ? 160 : 64, size = screen ? 76 : 38, rim = screen ? 1.1f : 2.2f, shadow = screen ? 2.4f : 1.6f,
            glass = screen ? 1f : 1.6f, shadeA = screen ? 0.36f : 0.7f;
        float unit = w / pw;

        canvas.save();
        canvas.clipRect(0, 0, w, h);
        paint.reset();
        paint.setAntiAlias(true);
        paint.setShader(new LinearGradient(0, 0, w, h, c, new float[] {0, 0.38f, 0.72f, 1}, Shader.TileMode.CLAMP));
        canvas.drawRect(0, 0, w, h, paint);

        canvas.save();
        canvas.scale(w / 100f, h / 100f);
        paint.setShader(new LinearGradient(0, 0, 0, 100, 0x9effffff, 0x00ffffff, Shader.TileMode.CLAMP));
        canvas.drawPath(hi, paint);
        paint.setShader(null);
        paint.setColor(0x33ffffff);
        canvas.drawPath(band, paint);
        paint.setShader(new LinearGradient(0, 0, 100, 100, c[3] & 0x00ffffff, (c[3] & 0x00ffffff) | 0x99000000, Shader.TileMode.CLAMP));
        canvas.drawPath(shade, paint);
        canvas.restore();
        // The wave's edge, a hairline whatever the stretch.
        Path edge = new Path(line);
        android.graphics.Matrix m = new android.graphics.Matrix();
        m.setScale(w / 100f, h / 100f);
        edge.transform(m);
        paint.setShader(null);
        paint.setStyle(Paint.Style.STROKE);
        paint.setStrokeWidth(Math.max(1f, 0.7f * unit));
        paint.setColor(0x8cffffff);
        canvas.drawPath(edge, paint);
        paint.setStyle(Paint.Style.FILL);

        // The number, in glass: a soft shadow, a frosted fill, a bright rim.
        String text = major > 0 ? String.valueOf(major) : "?";
        float ts = (text.length() > 2 ? size * 0.72f : text.length() == 1 ? size * 1.08f : size) * unit;
        paint.setTypeface(Typeface.create(Typeface.DEFAULT, screen ? 600 : 700, false));
        paint.setTextSize(ts);
        paint.setTextAlign(Paint.Align.CENTER);
        paint.setLetterSpacing(text.length() > 1 ? -0.04f : 0f);
        Paint.FontMetrics fm = paint.getFontMetrics();
        float cy = h / 2 + ts * 0.04f;
        float base = cy - (fm.ascent + fm.descent) / 2;
        paint.setColor((c[3] & 0x00ffffff) | ((int) (shadeA * 255) << 24));
        paint.setMaskFilter(new BlurMaskFilter(Math.max(1f, shadow * unit * 1.6f), BlurMaskFilter.Blur.NORMAL));
        canvas.drawText(text, w / 2, base + ts * 0.05f, paint);
        paint.setMaskFilter(null);
        int a0 = (int) (Math.min(1f, 0.62f * glass) * 255), a1 = (int) (Math.min(1f, 0.22f * glass) * 255), a2 = (int) (Math.min(1f, 0.34f * glass) * 255);
        float top = base + fm.ascent, bottom = base + fm.descent;
        paint.setShader(new LinearGradient(w / 2 - ts * 0.2f, top, w / 2 + ts * 0.2f, bottom,
            new int[] {a0 << 24 | 0xffffff, a1 << 24 | 0xffffff, a2 << 24 | 0xffffff}, new float[] {0, 0.55f, 1}, Shader.TileMode.CLAMP));
        canvas.drawText(text, w / 2, base, paint);
        paint.setShader(new LinearGradient(w / 2 - ts * 0.15f, top, w / 2 + ts * 0.15f, bottom,
            new int[] {0xfaffffff, 0x73ffffff, 0xccffffff}, new float[] {0, 0.6f, 1}, Shader.TileMode.CLAMP));
        paint.setStyle(Paint.Style.STROKE);
        paint.setStrokeWidth(Math.max(1f, rim * unit));
        canvas.drawText(text, w / 2, base, paint);
        paint.setStyle(Paint.Style.FILL);
        paint.setShader(null);
        canvas.restore();
    }
}
