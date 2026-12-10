package dev.hayate.android;

import android.app.Activity;
import android.content.Context;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.text.InputType;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowInsets;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.ScrollView;
import android.widget.SeekBar;
import android.widget.Switch;
import android.widget.TextView;

/**
 * The app's look, in one place (as the iOS app's Theme.swift): a dark page, rounded cards of rows,
 * small grey headings above them, one accent colour. Screens build their views with these.
 */
final class Ui {
    static final int PAGE = 0xff0e0f11, CARD = 0xff1b1c20, CARD_PRESSED = 0xff26282d, HAIRLINE = 0xff2c2e33,
        TEXT = 0xfff2f2f4, DIM = 0xff9a9ca3, FAINT = 0xff6c6f76, ACCENT = 0xff4c8dff, GOOD = 0xff3ecf6e, BAD = 0xffff6b6b;

    private Ui() {}

    static int dp(Context c, float v) {
        return (int) (v * c.getResources().getDisplayMetrics().density + 0.5f);
    }

    static GradientDrawable round(int color, float radiusDp, Context c) {
        GradientDrawable g = new GradientDrawable();
        g.setColor(color);
        g.setCornerRadius(dp(c, radiusDp));
        return g;
    }

    /** A screen: a scrolling column on the page colour, at most 720 dp wide, with a title. */
    static final class Page {
        final ScrollView scroll;
        final LinearLayout column;

        Page(Activity a, String title, String subtitle) {
            scroll = new ScrollView(a);
            scroll.setBackgroundColor(PAGE);
            scroll.setFillViewport(true);
            FrameLayout center = new FrameLayout(a);
            column = new LinearLayout(a);
            column.setOrientation(LinearLayout.VERTICAL);
            column.setPadding(dp(a, 20), dp(a, 28), dp(a, 20), dp(a, 32));
            FrameLayout.LayoutParams lp = new FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT,
                Gravity.CENTER_HORIZONTAL);
            center.addView(column, lp);
            center.addOnLayoutChangeListener((v, l, t, r, b, ol, ot, or, ob) -> {
                int max = dp(a, 720), w = r - l;
                int side = Math.max(dp(a, 20), (w - max) / 2);
                if (column.getPaddingLeft() != side) column.setPadding(side, column.getPaddingTop(), side, column.getPaddingBottom());
            });
            scroll.addView(center);
            scroll.setOnApplyWindowInsetsListener((v, insets) -> {
                android.graphics.Insets s = insets.getInsets(WindowInsets.Type.systemBars());
                v.setPadding(0, s.top, 0, s.bottom);
                return insets;
            });
            if (title != null) {
                TextView t = text(a, title, 30, TEXT);
                t.setTypeface(Typeface.DEFAULT_BOLD);
                column.addView(t);
            }
            if (subtitle != null) {
                TextView s = text(a, subtitle, 15, DIM);
                s.setPadding(0, dp(a, 2), 0, 0);
                column.addView(s);
            }
            a.setContentView(scroll);
        }
    }

    static TextView text(Context c, String s, float sp, int color) {
        TextView t = new TextView(c);
        t.setText(s);
        t.setTextSize(sp);
        t.setTextColor(color);
        return t;
    }

    /** A small grey heading above a card. */
    static TextView heading(Context c, String s) {
        TextView t = text(c, s.toUpperCase(), 12, DIM);
        t.setLetterSpacing(0.06f);
        t.setPadding(dp(c, 6), dp(c, 22), 0, dp(c, 7));
        return t;
    }

    /** A rounded card that holds rows, with hairlines between them. */
    static LinearLayout card(Context c) {
        LinearLayout l = new LinearLayout(c);
        l.setOrientation(LinearLayout.VERTICAL);
        l.setBackground(round(CARD, 16, c));
        l.setClipToOutline(true);
        return l;
    }

    static void addRow(LinearLayout card, View row) {
        if (card.getChildCount() > 0) {
            View line = new View(card.getContext());
            line.setBackgroundColor(HAIRLINE);
            LinearLayout.LayoutParams p = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 1);
            p.leftMargin = dp(card.getContext(), 16);
            card.addView(line, p);
        }
        card.addView(row);
    }

    /** A row: a title on the left, a value (or nothing) on the right; tappable when click is given. */
    static LinearLayout row(Context c, String title, String value, int titleColor, View.OnClickListener click) {
        LinearLayout r = new LinearLayout(c);
        r.setGravity(Gravity.CENTER_VERTICAL);
        r.setPadding(dp(c, 16), dp(c, 14), dp(c, 16), dp(c, 14));
        r.setMinimumHeight(dp(c, 50));
        TextView t = text(c, title, 16, titleColor);
        r.addView(t, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        if (value != null) r.addView(text(c, value, 15, DIM));
        if (click != null) {
            r.setOnClickListener(click);
            r.setBackground(pressable(c));
        }
        return r;
    }

    static android.graphics.drawable.Drawable pressable(Context c) {
        android.graphics.drawable.StateListDrawable s = new android.graphics.drawable.StateListDrawable();
        s.addState(new int[] {android.R.attr.state_pressed}, new android.graphics.drawable.ColorDrawable(CARD_PRESSED));
        s.addState(new int[] {}, new android.graphics.drawable.ColorDrawable(0));
        return s;
    }

    /** A row with a switch. */
    static Switch toggleRow(LinearLayout card, String title, String note, boolean on) {
        Context c = card.getContext();
        LinearLayout box = new LinearLayout(c);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setPadding(dp(c, 16), dp(c, 10), dp(c, 12), dp(c, 10));
        Switch s = new Switch(c);
        s.setText(title);
        s.setTextSize(16);
        s.setTextColor(TEXT);
        s.setChecked(on);
        s.setMinHeight(dp(c, 32));
        box.addView(s);
        if (note != null) {
            TextView n = text(c, note, 13, DIM);
            n.setPadding(0, dp(c, 2), dp(c, 48), 0);
            box.addView(n);
        }
        addRow(card, box);
        return s;
    }

    interface IntText {
        String of(int v);
    }

    interface IntSink {
        void take(int v);
    }

    /** A row with a title, its value, and a slider of steps between min and max. */
    static void sliderRow(LinearLayout card, String title, int min, int max, int step, int value, IntText show, IntSink sink) {
        Context c = card.getContext();
        LinearLayout box = new LinearLayout(c);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setPadding(dp(c, 16), dp(c, 12), dp(c, 16), dp(c, 6));
        LinearLayout head = new LinearLayout(c);
        head.addView(text(c, title, 16, TEXT), new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        TextView v = text(c, show.of(value), 16, TEXT);
        v.setTypeface(Typeface.DEFAULT_BOLD);
        head.addView(v);
        box.addView(head);
        SeekBar bar = new SeekBar(c);
        int steps = Math.max(0, (max - min) / step);
        bar.setMax(steps);
        bar.setProgress(Math.max(0, Math.min(steps, (value - min) / step)));
        bar.setOnSeekBarChangeListener(new SeekBar.OnSeekBarChangeListener() {
            @Override
            public void onProgressChanged(SeekBar s, int p, boolean user) {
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
        addRow(card, box);
    }

    static final int ZONE_GREEN = 0xff3ecf6e, ZONE_YELLOW = 0xfff2c744, ZONE_RED = 0xffff6b6b;

    static int zoneColor(int zone) {
        return zone == Machines.ZONE_SAFE ? ZONE_GREEN : zone == Machines.ZONE_CAUTION ? ZONE_YELLOW : ZONE_RED;
    }

    static String gb(int mb) {
        return mb % 1024 == 0 ? mb / 1024 + " GB" : String.format(java.util.Locale.US, "%.1f GB", mb / 1024.0);
    }

    /**
     * The Mac's memory: a slider whose track shows this phone's safe (green), caution (yellow) and
     * not-recommended (red) ranges, the thumb and value in the colour of where they are, and a line
     * saying what that range means.
     */
    static void memoryRow(LinearLayout card, String title, int value, IntSink sink) {
        Context c = card.getContext();
        final int min = 2048, max = Machines.maxRamMb(c), step = 512;
        final int safe = Machines.safeRamMb(c), caution = Machines.cautionRamMb(c);
        LinearLayout box = new LinearLayout(c);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setPadding(dp(c, 16), dp(c, 12), dp(c, 16), dp(c, 12));
        LinearLayout head = new LinearLayout(c);
        head.addView(text(c, title, 16, TEXT), new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        TextView v = text(c, gb(value), 16, TEXT);
        v.setTypeface(Typeface.DEFAULT_BOLD);
        head.addView(v);
        box.addView(head);
        SeekBar bar = new SeekBar(c);
        int steps = Math.max(1, (max - min) / step);
        float span = Math.max(1, max - min);
        float fSafe = Math.max(0, (safe - min) / span), fCaution = Math.max(0, (caution - min) / span);
        bar.setProgressDrawable(new android.graphics.drawable.Drawable() {
            final android.graphics.Paint p = new android.graphics.Paint(android.graphics.Paint.ANTI_ALIAS_FLAG);

            @Override
            public void draw(android.graphics.Canvas cv) {
                android.graphics.Rect b = getBounds();
                float h = dp(c, 6), y = b.centerY() - h / 2, w = b.width(), x0 = b.left, r = h / 2;
                float[] ends = {fSafe, fCaution, 1f};
                int[] cols = {ZONE_GREEN, ZONE_YELLOW, ZONE_RED};
                float from = 0;
                for (int i = 0; i < 3; i++) {
                    if (ends[i] <= from) continue;
                    p.setColor(cols[i] & 0x00ffffff | 0xb0000000);
                    cv.drawRoundRect(x0 + from * w, y, x0 + ends[i] * w, y + h, r, r, p);
                    from = ends[i];
                }
            }

            @Override
            public void setAlpha(int a) {}

            @Override
            public void setColorFilter(android.graphics.ColorFilter f) {}

            @Override
            public int getOpacity() {
                return android.graphics.PixelFormat.TRANSLUCENT;
            }
        });
        bar.setMax(steps);
        bar.setProgress(Math.max(0, Math.min(steps, (value - min) / step)));
        TextView note = text(c, "", 13, DIM);
        note.setPadding(0, dp(c, 2), 0, 0);
        TextView legend = text(c, c.getString(R.string.mem_legend, gb(safe), gb(caution), gb(max),
            Math.round(Machines.deviceRamMb(c) / 1024f)), 12, FAINT);
        legend.setPadding(0, dp(c, 4), 0, 0);
        Runnable paint = () -> {
            int x = min + bar.getProgress() * step;
            int zone = Machines.ramZone(c, x);
            int col = zoneColor(zone);
            v.setText(gb(x));
            v.setTextColor(col);
            bar.setThumbTintList(android.content.res.ColorStateList.valueOf(col));
            note.setTextColor(col);
            note.setText(c.getString(zone == Machines.ZONE_SAFE ? R.string.mem_safe
                : zone == Machines.ZONE_CAUTION ? R.string.mem_caution : R.string.mem_risky));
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
        box.addView(note);
        box.addView(legend);
        addRow(card, box);
    }

    /** One of a few choices, as segments. */
    static void choiceRow(LinearLayout card, String title, String[] labels, int selected, IntSink sink) {
        Context c = card.getContext();
        LinearLayout box = new LinearLayout(c);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setPadding(dp(c, 16), dp(c, 12), dp(c, 16), dp(c, 14));
        box.addView(text(c, title, 16, TEXT));
        LinearLayout seg = new LinearLayout(c);
        seg.setBackground(round(0xff111215, 10, c));
        seg.setPadding(dp(c, 3), dp(c, 3), dp(c, 3), dp(c, 3));
        LinearLayout.LayoutParams sp = new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        sp.topMargin = dp(c, 10);
        TextView[] items = new TextView[labels.length];
        for (int i = 0; i < labels.length; i++) {
            TextView t = text(c, labels[i], 14, TEXT);
            t.setGravity(Gravity.CENTER);
            t.setPadding(0, dp(c, 8), 0, dp(c, 8));
            final int k = i;
            t.setOnClickListener(v -> {
                for (int j = 0; j < items.length; j++) items[j].setBackground(j == k ? round(0xff3a3d44, 8, c) : null);
                sink.take(k);
            });
            if (i == selected) t.setBackground(round(0xff3a3d44, 8, c));
            items[i] = t;
            seg.addView(t, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        }
        box.addView(seg, sp);
        addRow(card, box);
    }

    static EditText field(Context c, String value, String hint) {
        EditText e = new EditText(c);
        e.setText(value);
        e.setHint(hint);
        e.setSingleLine();
        e.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_CAP_WORDS);
        e.setTextColor(TEXT);
        e.setHintTextColor(FAINT);
        e.setTextSize(16);
        e.setBackground(null);
        e.setPadding(dp(c, 16), dp(c, 14), dp(c, 16), dp(c, 14));
        return e;
    }

    /** A wide filled button. */
    static TextView button(Context c, String s, int color, View.OnClickListener click) {
        TextView b = text(c, s, 16, 0xffffffff);
        b.setTypeface(Typeface.DEFAULT_BOLD);
        b.setGravity(Gravity.CENTER);
        b.setPadding(dp(c, 22), dp(c, 13), dp(c, 22), dp(c, 13));
        b.setBackground(round(color, 14, c));
        b.setOnClickListener(click);
        return b;
    }

    /** A small tinted button (Start, Open, Settings on a card). */
    static TextView pill(Context c, String s, boolean primary, View.OnClickListener click) {
        TextView b = text(c, s, 15, primary ? 0xffffffff : ACCENT);
        b.setTypeface(Typeface.DEFAULT_BOLD);
        b.setGravity(Gravity.CENTER);
        b.setPadding(dp(c, 20), dp(c, 9), dp(c, 20), dp(c, 9));
        b.setBackground(round(primary ? ACCENT : 0xff25324a, 20, c));
        b.setOnClickListener(click);
        return b;
    }

    static ProgressBar bar(Context c) {
        ProgressBar p = new ProgressBar(c, null, android.R.attr.progressBarStyleHorizontal);
        p.setMax(1000);
        return p;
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
