package dev.hayate.android;

import android.app.Activity;
import android.app.Dialog;
import android.content.Context;
import android.content.res.ColorStateList;
import android.content.res.Resources;
import android.graphics.Canvas;
import android.graphics.ColorFilter;
import android.graphics.Insets;
import android.graphics.Paint;
import android.graphics.PixelFormat;
import android.graphics.Rect;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.ClipDrawable;
import android.graphics.drawable.ColorDrawable;
import android.graphics.drawable.Drawable;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.LayerDrawable;
import android.graphics.drawable.RippleDrawable;
import android.graphics.drawable.StateListDrawable;
import android.text.InputType;
import android.text.SpannableStringBuilder;
import android.text.Spanned;
import android.text.TextUtils;
import android.text.style.ImageSpan;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.ScrollView;
import android.widget.SeekBar;
import android.widget.Switch;
import android.widget.TextView;

/**
 * Hamachi's look, from its icon: an indigo (ai-iro) night behind a yellowtail nigiri. Deep indigo pages,
 * rounded grouped cards (at home beside One UI's settings), warm rice-white text and a coral accent for the
 * one main action on a screen, the sliders and the switches.
 */
final class Ui {
    // The palette: dark (indigo night) or light (rice paper), chosen by applyTheme before a screen is built.
    static int PAGE, SURFACE, CARD, CARD_ALT, CARD_PRESSED, BORDER, HAIRLINE;
    /** A chosen option among several (segments, chips): lighter indigo, not the coral of the main action. */
    static int SELECTED;
    static int TEXT, DIM, FAINT;
    static int PRIMARY_BG, PRIMARY_FG;
    static int ACCENT, GOOD, WARN, BAD, BAD_SOFT;
    /** Ripples on cards and pages (RIPPLE_LIGHT) and on the coral main action (RIPPLE_DARK). */
    static int RIPPLE_LIGHT, RIPPLE_DARK = 0x26000000;
    /** Switch and slider tracks when off, and a switch's thumb when off. */
    static int TRACK, THUMB_OFF;
    static int ZONE_GREEN, ZONE_YELLOW, ZONE_RED;
    static boolean dark = true;

    static final int THEME_SYSTEM = 0, THEME_DARK = 1, THEME_LIGHT = 2;

    static {
        palette(true);
    }

    private static void palette(boolean d) {
        dark = d;
        if (d) {
            PAGE = 0xff0c0f1a; SURFACE = 0xff161b2b; CARD_ALT = 0xff1f2538; CARD_PRESSED = 0xff262e45;
            BORDER = 0xff2b3349; HAIRLINE = 0xff232a3e; SELECTED = 0xff3a4566;
            TEXT = 0xfff3f1ec; DIM = 0xff9ca2b4; FAINT = 0xff6a7189;
            PRIMARY_BG = 0xfff28c7c; PRIMARY_FG = 0xff2a100c;
            ACCENT = 0xff86aefc; GOOD = 0xff4fd18b; WARN = 0xfff5b851; BAD = 0xffff6b63; BAD_SOFT = 0xff35181c;
            RIPPLE_LIGHT = 0x22ffffff; TRACK = 0xff2c3550; THUMB_OFF = 0xffb8bdcc;
        } else {
            PAGE = 0xfff4f3ef; SURFACE = 0xffffffff; CARD_ALT = 0xffecebe6; CARD_PRESSED = 0xffe2e1da;
            BORDER = 0xffdcdbd4; HAIRLINE = 0xffe9e8e2; SELECTED = 0xffd9def0;
            TEXT = 0xff171a26; DIM = 0xff5d6273; FAINT = 0xff8d92a1;
            PRIMARY_BG = 0xffe8705e; PRIMARY_FG = 0xffffffff;
            ACCENT = 0xff2f62d0; GOOD = 0xff1d9655; WARN = 0xffb77708; BAD = 0xffd6362d; BAD_SOFT = 0xfffbe6e4;
            RIPPLE_LIGHT = 0x1a000000; TRACK = 0xffd4d6de; THUMB_OFF = 0xffffffff;
        }
        CARD = SURFACE;
        ZONE_GREEN = GOOD;
        ZONE_YELLOW = WARN;
        ZONE_RED = BAD;
    }

    /** The theme the user chose (Settings, from Home): system, dark or light. */
    static int themeChoice(Context c) {
        return c.getSharedPreferences("app", Context.MODE_PRIVATE).getInt("theme", THEME_SYSTEM);
    }

    static void setThemeChoice(Context c, int t) {
        c.getSharedPreferences("app", Context.MODE_PRIVATE).edit().putInt("theme", t).apply();
    }

    /** The dark palette, for the session screen whatever the theme. */
    static void sessionTheme() {
        palette(true);
    }

    /** Sets the palette for a screen about to be built: the user's choice, or Android's dark mode. */
    static void applyTheme(Context c) {
        int t = themeChoice(c);
        boolean d = t == THEME_DARK || t == THEME_SYSTEM
            && (c.getResources().getConfiguration().uiMode & android.content.res.Configuration.UI_MODE_NIGHT_MASK)
                != android.content.res.Configuration.UI_MODE_NIGHT_NO;
        palette(d);
    }

    /** Corner radii (dp): cards, buttons and tiles, small controls; PILL makes a capsule. */
    static final float R_CARD = 20, R_BUTTON = 14, R_SMALL = 10, PILL = 999;

    private static final Object CARD_TAG = new Object();

    private static final Typeface MEDIUM = Typeface.create("sans-serif-medium", Typeface.NORMAL);

    private Ui() {}

    static int dp(Context c, float v) {
        return (int) (v * c.getResources().getDisplayMetrics().density + 0.5f);
    }

    static Typeface medium() {
        return MEDIUM;
    }

    /** System bars in the page's colour, with dark icons on a light page and light icons on a dark one. */
    static void styleWindow(Activity a, int barColor) {
        Window w = a.getWindow();
        w.setStatusBarColor(barColor);
        w.setNavigationBarColor(barColor);
        w.getDecorView();
        WindowInsetsController c = w.getInsetsController();
        if (c != null) {
            int light = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS | WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
            boolean lightBar = Color.luminance(barColor) > 0.5f;
            c.setSystemBarsAppearance(lightBar ? light : 0, light);
        }
    }

    /** Pixels for dp without a Context (drawables made in static helpers). */
    static float px(float dp) {
        return dp * Resources.getSystem().getDisplayMetrics().density;
    }

    static GradientDrawable round(int color, float radiusDp) {
        GradientDrawable d = new GradientDrawable();
        d.setColor(color);
        d.setCornerRadius(px(radiusDp));
        return d;
    }

    static GradientDrawable outline(int fill, int stroke, float strokeDp, float radiusDp) {
        GradientDrawable d = round(fill, radiusDp);
        d.setStroke(Math.max(1, Math.round(px(strokeDp))), stroke);
        return d;
    }

    /** A filled shape (rounded, R_BUTTON) for chips, badges and selections. */
    static Drawable flat(int color) {
        return round(color, R_SMALL);
    }

    /** A pressable filled shape, rounded (R_BUTTON); with no fill, a plain rectangle (rows inside cards). */
    static Drawable rippleFlat(int fill, int rippleColor) {
        return fill != 0 ? rippleRound(fill, rippleColor, R_BUTTON)
            : new RippleDrawable(ColorStateList.valueOf(rippleColor), null, new ColorDrawable(0xffffffff));
    }

    static Drawable rippleRound(int fill, int rippleColor, float radiusDp) {
        return new RippleDrawable(ColorStateList.valueOf(rippleColor), round(fill, radiusDp), round(0xffffffff, radiusDp));
    }

    /** A selected tile: the fill with a coral ring. */
    static Drawable selected(int fill) {
        return outline(fill, PRIMARY_BG, 2, R_BUTTON);
    }

    static Drawable bottomAccent(Context c, int bg, int accentColor, int thicknessDp) {
        return selected(bg);
    }

    static Drawable bottomHairline(int bg, int lineColor) {
        LayerDrawable ld = new LayerDrawable(new Drawable[] {
            new ColorDrawable(lineColor),
            new ColorDrawable(bg)
        });
        ld.setLayerInset(1, 0, 0, 0, 1);
        return ld;
    }

    static Drawable topHairline(int bg, int lineColor) {
        LayerDrawable ld = new LayerDrawable(new Drawable[] {
            new ColorDrawable(lineColor),
            new ColorDrawable(bg)
        });
        ld.setLayerInset(1, 0, 1, 0, 0);
        return ld;
    }

    static Drawable pressable(Context c) {
        return rippleFlat(0, RIPPLE_LIGHT);
    }

    static View divider(Context c) {
        View line = new View(c);
        line.setBackgroundColor(HAIRLINE);
        line.setLayoutParams(new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 1));
        return line;
    }

    static ImageView icon(Context c, int resId, int sizeDp, int tint) {
        ImageView iv = new ImageView(c);
        iv.setImageResource(resId);
        if (tint != 0) iv.setColorFilter(tint);
        iv.setScaleType(ImageView.ScaleType.FIT_CENTER);
        int px = dp(c, sizeDp);
        iv.setLayoutParams(new LinearLayout.LayoutParams(px, px));
        return iv;
    }

    /** A small status chip: the colour's text on a faint wash of it. */
    static TextView statusTag(Context c, String label, int color) {
        TextView t = text(c, label, 12, color);
        t.setTypeface(MEDIUM);
        t.setLineSpacing(0, 1f);
        t.setPadding(dp(c, 9), dp(c, 3), dp(c, 9), dp(c, 4));
        t.setBackground(round((color & 0x00ffffff) | 0x24000000, PILL));
        return t;
    }

    static TextView tnum(TextView tv) {
        tv.setFontFeatureSettings("tnum");
        return tv;
    }

    /** A screen: optional flat top bar with 1px bottom hairline + centered 720dp scrolling column. */
    static final class Page {
        final ScrollView scroll;
        final LinearLayout column;
        final TextView titleView;
        final TextView subtitleView;

        Page(Activity a, String title, String subtitle) {
            this(a, title, subtitle, false);
        }

        Page(Activity a, String title, String subtitle, boolean showBack) {
            applyTheme(a);
            styleWindow(a, PAGE);
            LinearLayout root = new LinearLayout(a);
            root.setOrientation(LinearLayout.VERTICAL);
            root.setBackgroundColor(PAGE);

            TextView tvTitle = null;
            TextView tvSub = null;

            if (showBack) {
                FrameLayout barCenter = new FrameLayout(a);
                barCenter.setBackgroundColor(PAGE);

                LinearLayout bar = new LinearLayout(a);
                bar.setOrientation(LinearLayout.HORIZONTAL);
                bar.setGravity(Gravity.CENTER_VERTICAL);
                bar.setMinimumHeight(dp(a, 54));
                bar.setPadding(dp(a, 10), dp(a, 8), dp(a, 20), dp(a, 8));

                FrameLayout backBtn = new FrameLayout(a);
                backBtn.setBackground(pressable(a));
                backBtn.setContentDescription(a.getString(R.string.nav_back));
                backBtn.addView(icon(a, R.drawable.ic_back, 20, TEXT),
                    new FrameLayout.LayoutParams(dp(a, 20), dp(a, 20), Gravity.CENTER));
                backBtn.setOnClickListener(v -> a.onBackPressed());
                bar.addView(backBtn, new LinearLayout.LayoutParams(dp(a, 40), dp(a, 40)));

                LinearLayout titleWrap = new LinearLayout(a);
                titleWrap.setOrientation(LinearLayout.VERTICAL);
                titleWrap.setPadding(dp(a, 6), 0, 0, 0);
                if (title != null) {
                    tvTitle = text(a, title, 19, TEXT);
                    tvTitle.setTypeface(Typeface.DEFAULT_BOLD);
                    tvTitle.setLetterSpacing(-0.015f);
                    tvTitle.setSingleLine(true);
                    tvTitle.setEllipsize(TextUtils.TruncateAt.END);
                    titleWrap.addView(tvTitle);
                }
                if (subtitle != null) {
                    tvSub = text(a, subtitle, 12, DIM);
                    tvSub.setSingleLine(true);
                    tvSub.setEllipsize(TextUtils.TruncateAt.END);
                    titleWrap.addView(tvSub);
                }
                bar.addView(titleWrap, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));

                barCenter.addView(bar, new FrameLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER_HORIZONTAL));
                barCenter.addOnLayoutChangeListener((v, l, t, r, b, ol, ot, or, ob) -> {
                    int max = dp(a, 720), w = r - l;
                    int side = Math.max(dp(a, 20), (w - max) / 2);
                    int left = Math.max(dp(a, 10), side - dp(a, 10));
                    if (bar.getPaddingLeft() != left || bar.getPaddingRight() != side) {
                        bar.setPadding(left, bar.getPaddingTop(), side, bar.getPaddingBottom());
                    }
                });
                root.addView(barCenter);
            }

            scroll = new ScrollView(a);
            scroll.setBackgroundColor(PAGE);
            scroll.setFillViewport(true);
            scroll.setClipToPadding(false);

            FrameLayout center = new FrameLayout(a);
            column = new LinearLayout(a);
            column.setOrientation(LinearLayout.VERTICAL);
            column.setPadding(dp(a, 20), dp(a, showBack ? 8 : 24), dp(a, 20), dp(a, 36));
            FrameLayout.LayoutParams lp = new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER_HORIZONTAL);
            center.addView(column, lp);
            center.addOnLayoutChangeListener((v, l, t, r, b, ol, ot, or, ob) -> {
                int max = dp(a, 720), w = r - l;
                int side = Math.max(dp(a, 20), (w - max) / 2);
                if (column.getPaddingLeft() != side) {
                    column.setPadding(side, column.getPaddingTop(), side, column.getPaddingBottom());
                }
            });
            scroll.addView(center);
            root.addView(scroll, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1));

            root.setOnApplyWindowInsetsListener((v, insets) -> {
                Insets s = insets.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
                Insets ime = insets.getInsets(WindowInsets.Type.ime());
                int bottom = Math.max(s.bottom, ime.bottom);
                v.setPadding(s.left, s.top, s.right, 0);
                scroll.setPadding(0, 0, 0, bottom);
                return insets;
            });

            if (!showBack) {
                if (title != null) {
                    tvTitle = text(a, title, 30, TEXT);
                    tvTitle.setTypeface(Typeface.DEFAULT_BOLD);
                    tvTitle.setLetterSpacing(-0.02f);
                    tvTitle.setPadding(dp(a, 4), dp(a, 12), 0, dp(a, 4));
                    column.addView(tvTitle);
                }
                if (subtitle != null) {
                    tvSub = text(a, subtitle, 13, DIM);
                    tvSub.setPadding(0, dp(a, 2), 0, 0);
                    column.addView(tvSub);
                }
            }

            titleView = tvTitle;
            subtitleView = tvSub;
            a.setContentView(root);
            styleWindow(a, PAGE);
        }
    }

    static TextView text(Context c, String s, float sp, int color) {
        TextView t = new TextView(c);
        t.setText(s);
        t.setTextSize(sp);
        t.setTextColor(color);
        t.setLineSpacing(0, 1.15f);
        return t;
    }

    /** A section's label, over its card. */
    static TextView heading(Context c, String s) {
        TextView t = text(c, s, 13.5f, DIM);
        t.setTypeface(MEDIUM);
        t.setPadding(dp(c, 6), dp(c, 24), dp(c, 6), dp(c, 9));
        return t;
    }

    /** A rounded group of rows (addRow), with inset dividers between them. */
    static LinearLayout card(Context c) {
        LinearLayout l = new LinearLayout(c);
        l.setOrientation(LinearLayout.VERTICAL);
        l.setBackground(round(SURFACE, R_CARD));
        l.setClipToOutline(true);
        l.setPadding(dp(c, 16), dp(c, 2), dp(c, 16), dp(c, 2));
        l.setTag(CARD_TAG);
        return l;
    }

    /** A row into a section; in a card it reaches the card's edges (its press ripple too), its content inset. */
    static void addRow(LinearLayout section, View row) {
        Context c = section.getContext();
        if (section.getChildCount() > 0) {
            section.addView(divider(c));
        }
        if (section.getTag() != CARD_TAG) {
            section.addView(row);
            return;
        }
        int in = dp(c, 16);
        row.setPadding(row.getPaddingLeft() + in, row.getPaddingTop(), row.getPaddingRight() + in, row.getPaddingBottom());
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        lp.leftMargin = -in;
        lp.rightMargin = -in;
        section.addView(row, lp);
    }

    static LinearLayout row(Context c, String title, String value, int titleColor, View.OnClickListener click) {
        return iconRow(c, 0, title, value, titleColor, false, click);
    }

    static LinearLayout iconRow(Context c, int iconRes, String title, String value, int titleColor, boolean chevron,
                                View.OnClickListener click) {
        LinearLayout r = new LinearLayout(c);
        r.setGravity(Gravity.CENTER_VERTICAL);
        r.setPadding(0, dp(c, 14), 0, dp(c, 14));
        r.setMinimumHeight(dp(c, 48));
        if (iconRes != 0) {
            ImageView iv = icon(c, iconRes, 18, titleColor);
            LinearLayout.LayoutParams ip = (LinearLayout.LayoutParams) iv.getLayoutParams();
            ip.rightMargin = dp(c, 12);
            r.addView(iv, ip);
        }
        TextView t = text(c, title, 15, titleColor);
        t.setTypeface(MEDIUM);
        r.addView(t, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        if (value != null) {
            TextView val = text(c, value, 14, DIM);
            val.setTag("row_value");
            val.setMaxLines(1);
            val.setEllipsize(TextUtils.TruncateAt.END);
            LinearLayout.LayoutParams vp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            vp.leftMargin = dp(c, 10);
            r.addView(val, vp);
        }
        if (chevron) {
            ImageView chev = icon(c, R.drawable.ic_chevron_right, 16, FAINT);
            LinearLayout.LayoutParams cp = (LinearLayout.LayoutParams) chev.getLayoutParams();
            cp.leftMargin = dp(c, 6);
            r.addView(chev, cp);
        }
        if (click != null) {
            r.setOnClickListener(click);
            r.setBackground(pressable(c));
        }
        return r;
    }

    static void styleSwitch(Switch s, Context c) {
        StateListDrawable track = new StateListDrawable();
        GradientDrawable on = round(PRIMARY_BG, PILL), off = round(TRACK, PILL);
        on.setSize(dp(c, 44), dp(c, 26));
        off.setSize(dp(c, 44), dp(c, 26));
        track.addState(new int[] {android.R.attr.state_checked}, on);
        track.addState(new int[] {}, off);

        GradientDrawable thumbOn = new GradientDrawable(), thumbOff = new GradientDrawable();
        thumbOn.setShape(GradientDrawable.OVAL);
        thumbOn.setColor(0xffffffff);
        thumbOn.setSize(dp(c, 20), dp(c, 20));
        thumbOff.setShape(GradientDrawable.OVAL);
        thumbOff.setColor(THUMB_OFF);
        thumbOff.setSize(dp(c, 20), dp(c, 20));
        int ins = dp(c, 3);
        StateListDrawable thumb = new StateListDrawable();
        thumb.addState(new int[] {android.R.attr.state_checked}, inset(thumbOn, ins));
        thumb.addState(new int[] {}, inset(thumbOff, ins));

        s.setTrackDrawable(track);
        s.setThumbDrawable(thumb);
        s.setSwitchMinWidth(dp(c, 44));
    }

    /** With room around it. (A Switch shrinks its track to what an InsetDrawable holds, so the thumb would fill it.) */
    private static Drawable inset(Drawable d, int by) {
        LayerDrawable l = new LayerDrawable(new Drawable[] {d});
        l.setLayerInset(0, by, by, by, by);
        return l;
    }

    /** A flat toggle row (optional concise note). */
    static Switch toggleRow(LinearLayout section, String title, String note, boolean on) {
        Context c = section.getContext();
        LinearLayout box = new LinearLayout(c);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setPadding(0, dp(c, 12), 0, dp(c, 12));
        Switch s = new Switch(c);
        s.setText(title);
        s.setTextSize(15);
        s.setTypeface(MEDIUM);
        s.setTextColor(TEXT);
        s.setChecked(on);
        s.setMinHeight(dp(c, 32));
        styleSwitch(s, c);
        box.addView(s, new LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        if (note != null && !note.isEmpty()) {
            TextView n = text(c, note, 12.5f, DIM);
            n.setPadding(0, dp(c, 3), dp(c, 48), 0);
            box.addView(n);
        }
        addRow(section, box);
        return s;
    }

    static void styleSeekBar(SeekBar bar, Context c, int accentColor) {
        int h = dp(c, 5);
        GradientDrawable bg = round(TRACK, PILL);
        ClipDrawable clip = new ClipDrawable(round(accentColor, PILL), Gravity.START, ClipDrawable.HORIZONTAL);
        LayerDrawable ld = new LayerDrawable(new Drawable[] {bg, clip});
        ld.setId(0, android.R.id.background);
        ld.setId(1, android.R.id.progress);
        ld.setLayerHeight(0, h);
        ld.setLayerGravity(0, Gravity.CENTER_VERTICAL);
        ld.setLayerHeight(1, h);
        ld.setLayerGravity(1, Gravity.CENTER_VERTICAL);
        bar.setProgressDrawable(ld);
        bar.setThumb(makeThumb(c, accentColor));
        bar.setThumbOffset(dp(c, 11));
        bar.setSplitTrack(false);
        bar.setPadding(dp(c, 11), dp(c, 12), dp(c, 11), dp(c, 10));
    }

    /** A round slider thumb: white with a ring of the colour. */
    private static Drawable makeThumb(Context c, int color) {
        GradientDrawable d = new GradientDrawable();
        d.setShape(GradientDrawable.OVAL);
        d.setColor(0xffffffff);
        d.setStroke(dp(c, 4), color);
        d.setSize(dp(c, 22), dp(c, 22));
        return d;
    }

    interface IntText {
        String of(int v);
    }

    interface IntSink {
        void take(int v);
    }

    /** A flat slider row with tabular readout. */
    static LinearLayout sliderRow(LinearLayout section, String title, int min, int max, int step, int value,
                                  IntText show, IntSink sink) {
        Context c = section.getContext();
        LinearLayout box = new LinearLayout(c);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setPadding(0, dp(c, 13), 0, dp(c, 8));
        LinearLayout head = new LinearLayout(c);
        head.setGravity(Gravity.CENTER_VERTICAL);
        TextView ttl = text(c, title, 15, TEXT);
        ttl.setTypeface(MEDIUM);
        head.addView(ttl, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        TextView v = tnum(text(c, show.of(value), 14, TEXT));
        v.setTypeface(MEDIUM);
        head.addView(v);
        box.addView(head);

        SeekBar bar = new SeekBar(c);
        styleSeekBar(bar, c, PRIMARY_BG);
        int steps = Math.max(0, (max - min) / step);
        bar.setMax(Math.max(1, steps));
        bar.setEnabled(steps > 0);
        bar.setProgress(steps > 0 ? Math.max(0, Math.min(steps, (value - min) / step)) : 0);
        bar.setOnSeekBarChangeListener(new SeekBar.OnSeekBarChangeListener() {
            @Override
            public void onProgressChanged(SeekBar s, int p, boolean user) {
                if (steps <= 0) return;
                int x = min + p * step;
                v.setText(show.of(x));
                sink.take(x);
            }

            @Override
            public void onStartTrackingTouch(SeekBar s) {}

            @Override
            public void onStopTrackingTouch(SeekBar s) {}
        });
        box.addView(bar);
        addRow(section, box);
        return box;
    }

    static int zoneColor(int zone) {
        return zone == Machines.ZONE_SAFE ? ZONE_GREEN : zone == Machines.ZONE_CAUTION ? ZONE_YELLOW : ZONE_RED;
    }

    static String gb(int mb) {
        return mb % 1024 == 0 ? mb / 1024 + " GB" : String.format(java.util.Locale.US, "%.1f GB", mb / 1024.0);
    }

    /**
     * Minimal zone-coloured memory slider: crisp 3-zone flat track and value coloured by zone
     * ("4 GB / 12 GB"), with no wordy legend or explanatory paragraphs.
     */
    static void memoryRow(LinearLayout section, String title, int value, IntSink sink) {
        Context c = section.getContext();
        final int min = Machines.MIN_RAM_MB, max = Machines.maxRamMb(c), step = 512;
        final int safe = Machines.safeRamMb(c), caution = Machines.cautionRamMb(c);
        final int nominalGb = Machines.nominalRamGb(c);
        final int steps = Math.max(0, (max - min) / step);

        LinearLayout box = new LinearLayout(c);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setPadding(0, dp(c, 13), 0, dp(c, 10));

        LinearLayout head = new LinearLayout(c);
        head.setGravity(Gravity.CENTER_VERTICAL);
        TextView ttl = text(c, title, 15, TEXT);
        ttl.setTypeface(MEDIUM);
        head.addView(ttl, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));

        TextView v = tnum(text(c, gb(value), 14, TEXT));
        v.setTypeface(Typeface.DEFAULT_BOLD);
        head.addView(v);
        TextView cap = tnum(text(c, " / " + nominalGb + " GB", 12.5f, FAINT));
        head.addView(cap);
        box.addView(head);

        if (steps == 0) {
            v.setText(gb(min));
            v.setTextColor(ZONE_GREEN);
            addRow(section, box);
            return;
        }

        SeekBar bar = new SeekBar(c);
        float span = Math.max(1, max - min);
        float fSafe = Math.max(0f, Math.min(1f, (safe - min) / span));
        float fCaution = Math.max(fSafe, Math.min(1f, (caution - min) / span));
        bar.setProgressDrawable(new Drawable() {
            final Paint p = new Paint();

            @Override
            public void draw(Canvas cv) {
                Rect b = getBounds();
                float h = dp(c, 5), y = b.centerY() - h / 2, w = b.width(), x0 = b.left;
                float gap = dp(c, 3);
                float[] ends = {fSafe, fCaution, 1f};
                int[] cols = {ZONE_GREEN, ZONE_YELLOW, ZONE_RED};
                float from = 0;
                for (int i = 0; i < 3; i++) {
                    if (ends[i] <= from) continue;
                    float l = x0 + from * w + (from > 0 ? gap * 0.5f : 0f);
                    float r = x0 + ends[i] * w - (ends[i] < 1f ? gap * 0.5f : 0f);
                    if (r > l) {
                        p.setColor((cols[i] & 0x00ffffff) | 0xb0000000);
                        p.setAntiAlias(true);
                        cv.drawRoundRect(l, y, r, y + h, h / 2, h / 2, p);
                    }
                    from = ends[i];
                }
            }

            @Override
            public void setAlpha(int a) {}

            @Override
            public void setColorFilter(ColorFilter f) {}

            @Override
            public int getOpacity() {
                return PixelFormat.TRANSLUCENT;
            }
        });
        bar.setThumbOffset(dp(c, 11));
        bar.setSplitTrack(false);
        bar.setPadding(dp(c, 11), dp(c, 12), dp(c, 11), dp(c, 10));
        bar.setMax(steps);
        bar.setProgress(Math.max(0, Math.min(steps, (value - min) / step)));

        Runnable paint = () -> {
            int x = min + bar.getProgress() * step;
            int col = zoneColor(Machines.ramZone(c, x));
            v.setText(gb(x));
            v.setTextColor(col);
            bar.setThumb(makeThumb(c, col));
        };
        bar.setOnSeekBarChangeListener(new SeekBar.OnSeekBarChangeListener() {
            @Override
            public void onProgressChanged(SeekBar s, int p, boolean user) {
                paint.run();
                sink.take(min + p * step);
            }

            @Override
            public void onStartTrackingTouch(SeekBar s) {}

            @Override
            public void onStopTrackingTouch(SeekBar s) {}
        });
        paint.run();
        box.addView(bar);
        addRow(section, box);
    }

    /** Flat sharp segmented control row, optionally returning a header readout TextView. */
    static TextView choiceRow(LinearLayout section, String title, String rightText, String[] labels, int selected, IntSink sink) {
        Context c = section.getContext();
        LinearLayout box = new LinearLayout(c);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setPadding(0, dp(c, 13), 0, dp(c, 14));

        LinearLayout head = new LinearLayout(c);
        head.setGravity(Gravity.CENTER_VERTICAL);
        TextView ttl = text(c, title, 15, TEXT);
        ttl.setTypeface(MEDIUM);
        head.addView(ttl, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        TextView rightView = null;
        if (rightText != null) {
            rightView = tnum(text(c, rightText, 13, DIM));
            head.addView(rightView);
        }
        box.addView(head);

        LinearLayout seg = new LinearLayout(c);
        seg.setBackground(round(CARD_ALT, R_BUTTON));
        seg.setPadding(dp(c, 3), dp(c, 3), dp(c, 3), dp(c, 3));
        LinearLayout.LayoutParams sp = new LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        sp.topMargin = dp(c, 10);

        TextView[] items = new TextView[labels.length];
        Runnable[] paintSeg = new Runnable[1];
        final int[] cur = {Math.max(0, Math.min(labels.length - 1, selected))};
        paintSeg[0] = () -> {
            for (int j = 0; j < items.length; j++) {
                boolean on = j == cur[0];
                items[j].setBackground(on ? round(SELECTED, R_SMALL) : rippleRound(CARD_ALT, RIPPLE_LIGHT, R_SMALL));
                items[j].setTextColor(on ? TEXT : DIM);
                items[j].setTypeface(on ? MEDIUM : Typeface.DEFAULT);
            }
        };
        for (int i = 0; i < labels.length; i++) {
            TextView t = text(c, labels[i], 13, DIM);
            t.setGravity(Gravity.CENTER);
            t.setSingleLine(true);
            t.setEllipsize(TextUtils.TruncateAt.END);
            t.setPadding(dp(c, 6), dp(c, 9), dp(c, 6), dp(c, 9));
            final int k = i;
            t.setOnClickListener(v -> {
                cur[0] = k;
                paintSeg[0].run();
                sink.take(k);
            });
            items[i] = t;
            seg.addView(t, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        }
        paintSeg[0].run();
        box.addView(seg, sp);
        addRow(section, box);
        return rightView;
    }

    static LinearLayout choiceRow(LinearLayout section, String title, String[] labels, int selected, IntSink sink) {
        choiceRow(section, title, null, labels, selected, sink);
        return section;
    }

    static EditText field(Context c, String value, String hint) {
        EditText e = new EditText(c);
        e.setText(value);
        e.setHint(hint);
        e.setSingleLine();
        e.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_CAP_WORDS);
        e.setTextColor(TEXT);
        e.setHintTextColor(FAINT);
        e.setTextSize(15);
        e.setTypeface(MEDIUM);
        e.setBackground(null);
        e.setPadding(0, dp(c, 14), 0, dp(c, 14));
        return e;
    }

    /** A full-width flat sharp action button. */
    static TextView button(Context c, String s, int color, View.OnClickListener click) {
        return button(c, 0, s, color, click);
    }

    /** Text on a fill: the coral's own, dark on a light fill, white on a dark or strong one. */
    static int onColor(int fill) {
        if (fill == PRIMARY_BG) return PRIMARY_FG;
        return Color.luminance(fill) > 0.5f ? 0xff171a26 : 0xffffffff;
    }

    static TextView button(Context c, int iconRes, String s, int color, View.OnClickListener click) {
        int fg = onColor(color);
        int rip = color == PRIMARY_BG || Color.luminance(color) > 0.5f ? RIPPLE_DARK : 0x22ffffff;
        TextView b = text(c, s, 14.5f, fg);
        b.setTypeface(MEDIUM);
        b.setGravity(Gravity.CENTER);
        b.setPadding(dp(c, 20), dp(c, 15), dp(c, 20), dp(c, 15));
        b.setBackground(rippleRound(color, rip, R_BUTTON));
        if (iconRes != 0) setCenteredIconText(c, b, iconRes, s, 17, fg);
        b.setOnClickListener(click);
        return b;
    }

    static void setCenteredIconText(Context c, TextView tv, int iconRes, String label, int sizeDp, int tint) {
        Drawable d = c.getDrawable(iconRes);
        if (d == null) {
            tv.setText(label);
            return;
        }
        d = d.mutate();
        d.setTint(tint);
        int sz = dp(c, sizeDp);
        d.setBounds(0, 0, sz, sz);
        SpannableStringBuilder sb = new SpannableStringBuilder("   ");
        sb.setSpan(new ImageSpan(d, ImageSpan.ALIGN_CENTER), 0, 1, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
        sb.append(label);
        tv.setText(sb);
    }

    /** A compact flat sharp action button (zero rounded corners, zero border). */
    static TextView pill(Context c, String s, boolean primary, View.OnClickListener click) {
        return pill(c, 0, s, primary, click);
    }

    static TextView pill(Context c, int iconRes, String s, boolean primary, View.OnClickListener click) {
        int fg = primary ? PRIMARY_FG : TEXT;
        int bg = primary ? PRIMARY_BG : SURFACE;
        int rip = primary ? RIPPLE_DARK : RIPPLE_LIGHT;
        TextView b = text(c, s, 13.5f, fg);
        b.setTypeface(MEDIUM);
        b.setGravity(Gravity.CENTER);
        b.setPadding(dp(c, iconRes != 0 ? 14 : 18), dp(c, 10), dp(c, 18), dp(c, 10));
        b.setBackground(rippleRound(primary ? bg : CARD_ALT, rip, PILL));
        if (iconRes != 0) setLeadingIcon(c, b, iconRes, 15, fg, 7);
        b.setOnClickListener(click);
        return b;
    }

    static void setLeadingIcon(Context c, TextView tv, int iconRes, int sizeDp, int tint, int padDp) {
        Drawable d = c.getDrawable(iconRes);
        if (d == null) return;
        d = d.mutate();
        d.setTint(tint);
        int sz = dp(c, sizeDp);
        d.setBounds(0, 0, sz, sz);
        tv.setCompoundDrawablesRelative(d, null, null, null);
        tv.setCompoundDrawablePadding(dp(c, padDp));
    }

    /** A rounded 5dp progress bar. */
    static ProgressBar bar(Context c) {
        ProgressBar p = new ProgressBar(c, null, android.R.attr.progressBarStyleHorizontal);
        p.setMax(1000);
        ClipDrawable clip = new ClipDrawable(round(PRIMARY_BG, PILL), Gravity.START, ClipDrawable.HORIZONTAL);
        LayerDrawable ld = new LayerDrawable(new Drawable[] {round(TRACK, PILL), clip});
        ld.setId(0, android.R.id.background);
        ld.setId(1, android.R.id.progress);
        p.setProgressDrawable(ld);
        p.setIndeterminateTintList(ColorStateList.valueOf(PRIMARY_BG));
        int h = dp(c, 5);
        p.setMinimumHeight(h);
        p.setLayoutParams(new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, h));
        return p;
    }

    /**
     * Bespoke dark-safe flat sharp dialog so alerts and confirmations never flash white in Light Mode.
     */
    static Dialog dialog(Activity a, String title, String message,
                         String positiveLabel, int positiveColor, Runnable onPositive,
                         String negativeLabel) {
        Dialog d = new Dialog(a);
        d.requestWindowFeature(Window.FEATURE_NO_TITLE);
        LinearLayout box = new LinearLayout(a);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setBackground(round(CARD_ALT, 24));
        box.setPadding(dp(a, 24), dp(a, 22), dp(a, 24), dp(a, 18));

        if (title != null && !title.isEmpty()) {
            TextView t = text(a, title, 17, TEXT);
            t.setTypeface(Typeface.DEFAULT_BOLD);
            box.addView(t);
        }
        if (message != null && !message.isEmpty()) {
            TextView m = text(a, message, 14, DIM);
            m.setPadding(0, title != null ? dp(a, 10) : 0, 0, 0);
            box.addView(m);
        }

        LinearLayout actions = new LinearLayout(a);
        actions.setOrientation(LinearLayout.HORIZONTAL);
        actions.setGravity(Gravity.END | Gravity.CENTER_VERTICAL);
        actions.setPadding(0, dp(a, 20), 0, 0);

        if (negativeLabel != null && !negativeLabel.isEmpty()) {
            TextView neg = text(a, negativeLabel, 14, DIM);
            neg.setTypeface(MEDIUM);
            neg.setPadding(dp(a, 14), dp(a, 10), dp(a, 14), dp(a, 10));
            neg.setBackground(rippleRound(CARD_ALT, RIPPLE_LIGHT, PILL));
            neg.setOnClickListener(v -> d.dismiss());
            actions.addView(neg);
        }

        if (positiveLabel != null && !positiveLabel.isEmpty()) {
            int col = positiveColor == ACCENT || positiveColor == 0 ? PRIMARY_BG : positiveColor;
            boolean lightBg = col == PRIMARY_BG || Color.luminance(col) > 0.5f;
            TextView pos = text(a, positiveLabel, 14, onColor(col));
            pos.setTypeface(MEDIUM);
            pos.setPadding(dp(a, 16), dp(a, 10), dp(a, 16), dp(a, 10));
            pos.setBackground(rippleRound(col, lightBg ? RIPPLE_DARK : RIPPLE_LIGHT, PILL));
            pos.setOnClickListener(v -> {
                d.dismiss();
                if (onPositive != null) onPositive.run();
            });
            LinearLayout.LayoutParams pp = new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
            pp.leftMargin = dp(a, 8);
            actions.addView(pos, pp);
        }
        box.addView(actions);

        FrameLayout wrap = new FrameLayout(a);
        int pad = dp(a, 24);
        wrap.setPadding(pad, pad, pad, pad);
        wrap.addView(box, new FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        d.setContentView(wrap);
        Window w = d.getWindow();
        if (w != null) {
            w.setBackgroundDrawableResource(android.R.color.transparent);
            int width = Math.min(dp(a, 380), a.getResources().getDisplayMetrics().widthPixels);
            w.setLayout(width, ViewGroup.LayoutParams.WRAP_CONTENT);
        }
        d.show();
        return d;
    }

    /** "12.3 GB", "870 MB". */
    static String bytes(long b) {
        if (b >= 1L << 30) return String.format(java.util.Locale.US, "%.1f GB", b / (double) (1L << 30));
        if (b >= 1L << 20) return String.format(java.util.Locale.US, "%.0f MB", b / (double) (1L << 20));
        return (b >> 10) + " KB";
    }

    static void spacer(LinearLayout l, int dp) {
        View v = new View(l.getContext());
        l.addView(v, new LinearLayout.LayoutParams(1, dp(l.getContext(), dp)));
    }
}
