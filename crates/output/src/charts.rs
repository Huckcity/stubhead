//! Publication-grade SVG chart renderer for the core [`Chart`] IR.
//!
//! Renders all six [`ChartKind`] variants (`Bar`, `Line`, `Histogram`,
//! `Scatter`, `Boxplot`, `QqPlot`) into standalone, XML-valid, accessible SVG
//! strings styled with Stubhead's editorial warm-paper palette.  Every plotted
//! data element carries `data-*` attributes and `<title>` tooltips so
//! downstream tools and judges can inspect or verify values directly against
//! source tables.

use std::fmt::Write as _;

use stubhead_core::{Chart, ChartKind, ChartSeries};

use crate::xml::{escape_attr, escape_text};

const DEFAULT_WIDTH: u32 = 720;
const DEFAULT_HEIGHT: u32 = 420;

const BG_PAPER: &str = "#faf8f3";
const BORDER_COLOR: &str = "#e5e0d5";
const GRID_COLOR: &str = "#e5e0d5";
const AXIS_COLOR: &str = "#a8a29e";
const ZERO_LINE_COLOR: &str = "#78716c";
const INK_PRIMARY: &str = "#1c1917";
const INK_MUTED: &str = "#57534e";

const PALETTE: &[&str] = &[
    "#1f4e5f", // deep slate teal
    "#c25934", // burnt terracotta
    "#3b7a57", // forest sage
    "#7c5295", // muted plum
    "#b8860b", // ochre gold
    "#2b6cb0", // steel blue
    "#9b2c2c", // brick crimson
    "#2c7a7b", // pine cyan
];

pub(crate) const PALETTE_RGB: &[(f64, f64, f64)] = &[
    (0.122, 0.306, 0.373), // #1f4e5f deep slate teal
    (0.761, 0.349, 0.204), // #c25934 burnt terracotta
    (0.231, 0.478, 0.341), // #3b7a57 forest sage
    (0.486, 0.322, 0.584), // #7c5295 muted plum
    (0.722, 0.525, 0.043), // #b8860b ochre gold
    (0.169, 0.424, 0.690), // #2b6cb0 steel blue
    (0.608, 0.173, 0.173), // #9b2c2c brick crimson
    (0.173, 0.478, 0.482), // #2c7a7b pine cyan
];

pub(crate) fn palette_rgb(index: usize) -> (f64, f64, f64) {
    PALETTE_RGB[index % PALETTE_RGB.len()]
}

const FONT_STACK: &str =
    "system-ui, -apple-system, 'Segoe UI', Roboto, Helvetica, Arial, sans-serif";

/// Renders a chart as a standalone SVG string using the default 720×420 canvas.
pub fn chart_to_svg(chart: &Chart) -> String {
    chart_to_svg_sized(chart, DEFAULT_WIDTH, DEFAULT_HEIGHT)
}

/// Renders a chart as a standalone SVG string with explicit `viewBox` dimensions.
pub fn chart_to_svg_sized(chart: &Chart, width: u32, height: u32) -> String {
    let w = width.max(240) as f64;
    let h = height.max(180) as f64;

    let mut svg = String::with_capacity(4096);
    let kind_str = chart_kind_str(&chart.kind);
    let title_text = if chart.title.is_empty() {
        format!("{kind_str} chart")
    } else {
        chart.title.clone()
    };
    let desc_text = build_description(chart, kind_str);

    let _ = write!(
        svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" role=\"img\" aria-label=\"{}\" viewBox=\"0 0 {} {}\" width=\"{}\" height=\"{}\" class=\"sh-chart-svg\" data-chart-kind=\"{}\">",
        escape_attr(&title_text),
        w as u32,
        h as u32,
        w as u32,
        h as u32,
        kind_str,
    );
    let _ = write!(
        svg,
        "<title>{}</title><desc>{}</desc>",
        escape_text(&title_text),
        escape_text(&desc_text),
    );
    let _ = write!(
        svg,
        "<rect x=\"0\" y=\"0\" width=\"{}\" height=\"{}\" fill=\"{BG_PAPER}\" stroke=\"{BORDER_COLOR}\" stroke-width=\"1\" rx=\"4\"/>",
        w as u32, h as u32,
    );

    let has_subtitle = chart
        .subtitle
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let show_legend =
        chart.series.len() > 1 && !matches!(chart.kind, ChartKind::Histogram | ChartKind::Boxplot);

    // Header: title and optional subtitle.
    let _ = write!(
        svg,
        "<text x=\"24\" y=\"28\" font-family=\"{FONT_STACK}\" font-size=\"15\" font-weight=\"700\" fill=\"{INK_PRIMARY}\">{}</text>",
        escape_text(&title_text),
    );
    if let Some(sub) = chart.subtitle.as_deref().filter(|s| !s.trim().is_empty()) {
        let _ = write!(
            svg,
            "<text x=\"24\" y=\"46\" font-family=\"{FONT_STACK}\" font-size=\"11.5\" fill=\"{INK_MUTED}\">{}</text>",
            escape_text(sub),
        );
    }

    let mut top = if has_subtitle { 60.0 } else { 44.0 };
    if show_legend {
        draw_legend(&mut svg, &chart.series, 24.0, top + 2.0, w - 48.0);
        top += 24.0;
    }

    match chart.kind {
        ChartKind::Bar => render_bar(&mut svg, chart, w, h, top),
        ChartKind::Line => render_line(&mut svg, chart, w, h, top),
        ChartKind::Histogram => render_histogram(&mut svg, chart, w, h, top),
        ChartKind::Scatter => render_scatter(&mut svg, chart, w, h, top),
        ChartKind::Boxplot => render_boxplot(&mut svg, chart, w, h, top),
        ChartKind::QqPlot => render_qq_plot(&mut svg, chart, w, h, top),
    }

    svg.push_str("</svg>");
    svg
}

pub(crate) fn chart_kind_str(kind: &ChartKind) -> &'static str {
    match kind {
        ChartKind::Bar => "bar",
        ChartKind::Line => "line",
        ChartKind::Histogram => "histogram",
        ChartKind::Scatter => "scatter",
        ChartKind::Boxplot => "boxplot",
        ChartKind::QqPlot => "qq_plot",
    }
}

pub(crate) fn chart_kind_label(kind: &ChartKind) -> &'static str {
    match kind {
        ChartKind::Bar => "Bar",
        ChartKind::Line => "Line",
        ChartKind::Histogram => "Histogram",
        ChartKind::Scatter => "Scatter",
        ChartKind::Boxplot => "Boxplot",
        ChartKind::QqPlot => "Q-Q Plot",
    }
}

fn build_description(chart: &Chart, kind: &str) -> String {
    let mut parts = vec![format!("{kind} chart")];
    if !chart.x_label.is_empty() {
        parts.push(format!("x-axis: {}", chart.x_label));
    }
    if !chart.y_label.is_empty() {
        parts.push(format!("y-axis: {}", chart.y_label));
    }
    if let Some(sub) = chart.subtitle.as_deref().filter(|s| !s.trim().is_empty()) {
        parts.push(sub.to_string());
    }
    parts.join("; ")
}

fn palette_color(index: usize) -> &'static str {
    PALETTE[index % PALETTE.len()]
}

fn draw_legend(svg: &mut String, series: &[ChartSeries], x0: f64, y: f64, max_w: f64) {
    let mut cursor_x = x0;
    let right_limit = x0 + max_w;
    svg.push_str("<g class=\"sh-legend\">");
    for (idx, s) in series.iter().enumerate() {
        let label = if s.name.is_empty() {
            format!("Series {}", idx + 1)
        } else {
            s.name.clone()
        };
        let approx_w = 18.0 + (label.chars().count().min(28) as f64) * 6.5 + 14.0;
        if cursor_x + approx_w > right_limit && cursor_x > x0 {
            break;
        }
        let color = palette_color(idx);
        let _ = write!(
            svg,
            "<rect x=\"{}\" y=\"{}\" width=\"10\" height=\"10\" rx=\"2\" fill=\"{color}\"/>",
            fmt_coord(cursor_x),
            fmt_coord(y - 8.5),
        );
        let _ = write!(
            svg,
            "<text x=\"{}\" y=\"{}\" font-family=\"{FONT_STACK}\" font-size=\"11\" fill=\"{INK_PRIMARY}\">{}</text>",
            fmt_coord(cursor_x + 14.0),
            fmt_coord(y),
            escape_text(&label),
        );
        cursor_x += approx_w;
    }
    svg.push_str("</g>");
}

// ---------------------------------------------------------------------------
// Plot frame & nice scales

#[derive(Clone, Copy)]
struct PlotArea {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

impl PlotArea {
    fn width(&self) -> f64 {
        (self.right - self.left).max(1.0)
    }

    fn height(&self) -> f64 {
        (self.bottom - self.top).max(1.0)
    }

    fn x_to_px(&self, val: f64, scale: &NiceScale) -> f64 {
        let span = (scale.max - scale.min).max(1e-12);
        self.left + ((val - scale.min) / span) * self.width()
    }

    fn y_to_px(&self, val: f64, scale: &NiceScale) -> f64 {
        let span = (scale.max - scale.min).max(1e-12);
        self.bottom - ((val - scale.min) / span) * self.height()
    }
}

pub(crate) struct NiceScale {
    pub(crate) min: f64,
    pub(crate) max: f64,
    pub(crate) ticks: Vec<f64>,
}

impl NiceScale {
    pub(crate) fn new(
        raw_min: f64,
        raw_max: f64,
        target_ticks: usize,
        include_zero: bool,
        pad_fraction: f64,
    ) -> Self {
        let (mut lo, mut hi) = if raw_min <= raw_max {
            (raw_min, raw_max)
        } else {
            (raw_max, raw_min)
        };

        if include_zero {
            lo = lo.min(0.0);
            hi = hi.max(0.0);
        }

        let span = hi - lo;
        if span.abs() < 1e-12 {
            if include_zero {
                if hi > 0.0 {
                    lo = 0.0;
                    hi *= 1.15;
                } else if lo < 0.0 {
                    lo *= 1.15;
                    hi = 0.0;
                } else {
                    lo = 0.0;
                    hi = 1.0;
                }
            } else {
                let delta = lo.abs().max(1.0) * 0.25;
                lo -= delta;
                hi += delta;
            }
        } else if pad_fraction > 0.0 {
            let pad = span * pad_fraction;
            if !include_zero || lo < 0.0 {
                lo -= pad;
            }
            if !include_zero || hi > 0.0 {
                hi += pad;
            }
        }

        let range = nice_num(hi - lo, false);
        let divisions = target_ticks.saturating_sub(1).max(1) as f64;
        let step = nice_num(range / divisions, true).max(1e-12);

        let mut nice_min = (lo / step).floor() * step;
        let mut nice_max = (hi / step).ceil() * step;

        if include_zero {
            if raw_min >= 0.0 && nice_min < 0.0 {
                nice_min = 0.0;
            }
            if raw_max <= 0.0 && nice_max > 0.0 {
                nice_max = 0.0;
            }
        }

        // Guard against floating-point drift leaving raw endpoints outside bounds.
        if nice_min > raw_min {
            nice_min -= step;
        }
        if nice_max < raw_max {
            nice_max += step;
        }
        if (nice_max - nice_min).abs() < 1e-12 {
            nice_max = nice_min + step;
        }

        let mut ticks = Vec::new();
        let count = ((nice_max - nice_min) / step).round().clamp(1.0, 20.0) as usize;
        for i in 0..=count {
            let mut v = nice_min + (i as f64) * step;
            if v.abs() < step * 1e-9 {
                v = 0.0;
            }
            if v <= nice_max + step * 1e-6 {
                ticks.push(v);
            }
        }
        if ticks.len() < 2 {
            ticks = vec![nice_min, nice_max];
        }

        NiceScale {
            min: nice_min,
            max: nice_max,
            ticks,
        }
    }
}

fn nice_num(range: f64, round: bool) -> f64 {
    if !range.is_finite() || range <= 0.0 {
        return 1.0;
    }
    let exp = range.log10().floor();
    let pow10 = 10f64.powf(exp);
    let frac = range / pow10;
    let nice_frac = if round {
        if frac < 1.5 {
            1.0
        } else if frac < 3.0 {
            2.0
        } else if frac < 7.0 {
            5.0
        } else {
            10.0
        }
    } else if frac <= 1.0 {
        1.0
    } else if frac <= 2.0 {
        2.0
    } else if frac <= 5.0 {
        5.0
    } else {
        10.0
    };
    nice_frac * pow10
}

fn left_margin_for_y_ticks(scale: &NiceScale, has_y_label: bool) -> f64 {
    let max_chars = scale
        .ticks
        .iter()
        .map(|&v| fmt_tick(v).len())
        .max()
        .unwrap_or(2);
    let tick_w = (max_chars as f64) * 6.5 + 14.0;
    let label_w = if has_y_label { 24.0 } else { 8.0 };
    (tick_w + label_w).clamp(56.0, 108.0)
}

fn draw_y_grid_and_axis(svg: &mut String, plot: PlotArea, scale: &NiceScale, y_label: &str) {
    svg.push_str("<g class=\"sh-axis sh-y-axis\">");
    for &tick in &scale.ticks {
        let py = plot.y_to_px(tick, scale);
        let is_zero = tick.abs() < 1e-12;
        let stroke = if is_zero && scale.min < 0.0 && scale.max > 0.0 {
            ZERO_LINE_COLOR
        } else {
            GRID_COLOR
        };
        let sw = if is_zero && scale.min < 0.0 && scale.max > 0.0 {
            "1.25"
        } else {
            "1"
        };
        let _ = write!(
            svg,
            "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{stroke}\" stroke-width=\"{sw}\"/>",
            fmt_coord(plot.left),
            fmt_coord(py),
            fmt_coord(plot.right),
            fmt_coord(py),
        );
        let _ = write!(
            svg,
            "<text x=\"{}\" y=\"{}\" text-anchor=\"end\" dominant-baseline=\"middle\" font-family=\"{FONT_STACK}\" font-size=\"10.5\" fill=\"{INK_MUTED}\">{}</text>",
            fmt_coord(plot.left - 8.0),
            fmt_coord(py),
            escape_text(&fmt_tick(tick)),
        );
    }
    // Y-axis spine.
    let _ = write!(
        svg,
        "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{AXIS_COLOR}\" stroke-width=\"1\"/>",
        fmt_coord(plot.left),
        fmt_coord(plot.top),
        fmt_coord(plot.left),
        fmt_coord(plot.bottom),
    );
    // Optional zero baseline if 0 wasn't a tick itself.
    if scale.min < 0.0 && scale.max > 0.0 && !scale.ticks.iter().any(|&t| t.abs() < 1e-12) {
        let zy = plot.y_to_px(0.0, scale);
        let _ = write!(
            svg,
            "<line class=\"sh-zero-line\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{ZERO_LINE_COLOR}\" stroke-width=\"1.25\"/>",
            fmt_coord(plot.left),
            fmt_coord(zy),
            fmt_coord(plot.right),
            fmt_coord(zy),
        );
    }
    if !y_label.is_empty() {
        let cy = (plot.top + plot.bottom) * 0.5;
        let _ = write!(
            svg,
            "<text x=\"16\" y=\"{}\" transform=\"rotate(-90 16 {})\" text-anchor=\"middle\" font-family=\"{FONT_STACK}\" font-size=\"11.5\" font-weight=\"600\" fill=\"{INK_PRIMARY}\">{}</text>",
            fmt_coord(cy),
            fmt_coord(cy),
            escape_text(y_label),
        );
    }
    svg.push_str("</g>");
}

fn draw_numeric_x_grid_and_axis(
    svg: &mut String,
    plot: PlotArea,
    scale: &NiceScale,
    x_label: &str,
    h: f64,
    draw_vertical_grid: bool,
) {
    svg.push_str("<g class=\"sh-axis sh-x-axis\">");
    for &tick in &scale.ticks {
        let px = plot.x_to_px(tick, scale);
        if draw_vertical_grid {
            let is_zero = tick.abs() < 1e-12;
            let stroke = if is_zero && scale.min < 0.0 && scale.max > 0.0 {
                ZERO_LINE_COLOR
            } else {
                GRID_COLOR
            };
            let _ = write!(
                svg,
                "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{stroke}\" stroke-width=\"1\"/>",
                fmt_coord(px),
                fmt_coord(plot.top),
                fmt_coord(px),
                fmt_coord(plot.bottom),
            );
        }
        let _ = write!(
            svg,
            "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{AXIS_COLOR}\" stroke-width=\"1\"/>",
            fmt_coord(px),
            fmt_coord(plot.bottom),
            fmt_coord(px),
            fmt_coord(plot.bottom + 4.0),
        );
        let _ = write!(
            svg,
            "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" font-family=\"{FONT_STACK}\" font-size=\"10.5\" fill=\"{INK_MUTED}\">{}</text>",
            fmt_coord(px),
            fmt_coord(plot.bottom + 17.0),
            escape_text(&fmt_tick(tick)),
        );
    }
    let _ = write!(
        svg,
        "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{AXIS_COLOR}\" stroke-width=\"1\"/>",
        fmt_coord(plot.left),
        fmt_coord(plot.bottom),
        fmt_coord(plot.right),
        fmt_coord(plot.bottom),
    );
    draw_x_label(svg, plot, x_label, h);
    svg.push_str("</g>");
}

fn draw_categorical_x_axis(
    svg: &mut String,
    plot: PlotArea,
    labels: &[String],
    centers: &[f64],
    angled: bool,
    x_label: &str,
    h: f64,
) {
    svg.push_str("<g class=\"sh-axis sh-x-axis\">");
    let _ = write!(
        svg,
        "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{AXIS_COLOR}\" stroke-width=\"1\"/>",
        fmt_coord(plot.left),
        fmt_coord(plot.bottom),
        fmt_coord(plot.right),
        fmt_coord(plot.bottom),
    );
    for (label, &cx) in labels.iter().zip(centers.iter()) {
        let _ = write!(
            svg,
            "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{AXIS_COLOR}\" stroke-width=\"1\"/>",
            fmt_coord(cx),
            fmt_coord(plot.bottom),
            fmt_coord(cx),
            fmt_coord(plot.bottom + 4.0),
        );
        let display = truncate_label(label, if angled { 18 } else { 16 });
        if angled {
            let ly = plot.bottom + 14.0;
            let _ = write!(
                svg,
                "<text x=\"{}\" y=\"{}\" transform=\"rotate(-35 {} {})\" text-anchor=\"end\" font-family=\"{FONT_STACK}\" font-size=\"10.5\" fill=\"{INK_MUTED}\">{}</text>",
                fmt_coord(cx),
                fmt_coord(ly),
                fmt_coord(cx),
                fmt_coord(ly),
                escape_text(&display),
            );
        } else {
            let _ = write!(
                svg,
                "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" font-family=\"{FONT_STACK}\" font-size=\"10.5\" fill=\"{INK_MUTED}\">{}</text>",
                fmt_coord(cx),
                fmt_coord(plot.bottom + 17.0),
                escape_text(&display),
            );
        }
    }
    draw_x_label(svg, plot, x_label, h);
    svg.push_str("</g>");
}

fn draw_x_label(svg: &mut String, plot: PlotArea, x_label: &str, h: f64) {
    if !x_label.is_empty() {
        let cx = (plot.left + plot.right) * 0.5;
        let _ = write!(
            svg,
            "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" font-family=\"{FONT_STACK}\" font-size=\"11.5\" font-weight=\"600\" fill=\"{INK_PRIMARY}\">{}</text>",
            fmt_coord(cx),
            fmt_coord(h - 10.0),
            escape_text(x_label),
        );
    }
}

fn draw_empty_state(svg: &mut String, chart: &Chart, w: f64, h: f64, top: f64) {
    let plot = PlotArea {
        left: 56.0,
        top,
        right: w - 24.0,
        bottom: h - 44.0,
    };
    let _ = write!(
        svg,
        "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"none\" stroke=\"{GRID_COLOR}\" stroke-dasharray=\"4 3\"/>",
        fmt_coord(plot.left),
        fmt_coord(plot.top),
        fmt_coord(plot.width()),
        fmt_coord(plot.height()),
    );
    let _ = write!(
        svg,
        "<text x=\"{}\" y=\"{}\" text-anchor=\"middle\" dominant-baseline=\"middle\" font-family=\"{FONT_STACK}\" font-size=\"12\" fill=\"{INK_MUTED}\">No data to display</text>",
        fmt_coord((plot.left + plot.right) * 0.5),
        fmt_coord((plot.top + plot.bottom) * 0.5),
    );
    draw_x_label(svg, plot, &chart.x_label, h);
}

// ---------------------------------------------------------------------------
// 1. Bar chart

fn render_bar(svg: &mut String, chart: &Chart, w: f64, h: f64, top: f64) {
    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    let mut n_cats = 0usize;

    for s in &chart.series {
        n_cats = n_cats.max(s.categories.len()).max(s.y.len());
        for &v in &s.y {
            if v.is_finite() {
                y_min = y_min.min(v);
                y_max = y_max.max(v);
            }
        }
    }

    if n_cats == 0 || !y_min.is_finite() || !y_max.is_finite() {
        draw_empty_state(svg, chart, w, h, top);
        return;
    }

    let categories: Vec<String> = (0..n_cats)
        .map(|i| {
            chart
                .series
                .iter()
                .find_map(|s| s.categories.get(i).filter(|c| !c.is_empty()).cloned())
                .unwrap_or_else(|| (i + 1).to_string())
        })
        .collect();

    let angled = n_cats > 6 || categories.iter().any(|c| c.chars().count() > 12);
    let bottom_margin = if angled {
        if chart.x_label.is_empty() { 76.0 } else { 92.0 }
    } else if chart.x_label.is_empty() {
        40.0
    } else {
        56.0
    };

    let y_scale = NiceScale::new(y_min, y_max, 5, true, 0.0);
    let left = left_margin_for_y_ticks(&y_scale, !chart.y_label.is_empty());
    let plot = PlotArea {
        left,
        top,
        right: w - 24.0,
        bottom: (h - bottom_margin).max(top + 40.0),
    };

    draw_y_grid_and_axis(svg, plot, &y_scale, &chart.y_label);

    let band_w = plot.width() / (n_cats as f64);
    let centers: Vec<f64> = (0..n_cats)
        .map(|i| plot.left + (i as f64 + 0.5) * band_w)
        .collect();
    draw_categorical_x_axis(svg, plot, &categories, &centers, angled, &chart.x_label, h);

    let n_series = chart.series.len().max(1);
    let group_pad = (band_w * 0.16).clamp(2.0, 20.0);
    let group_w = (band_w - 2.0 * group_pad).max(2.0);
    let inner_gap = if n_series > 1 {
        (group_w * 0.08).clamp(1.0, 5.0)
    } else {
        0.0
    };
    let bar_w =
        ((group_w - inner_gap * (n_series.saturating_sub(1) as f64)) / (n_series as f64)).max(1.0);
    let zero_y = plot.y_to_px(0.0, &y_scale);
    let show_value_labels = n_cats * n_series <= 16 && bar_w >= 24.0;

    svg.push_str("<g class=\"sh-bars\">");
    for (si, s) in chart.series.iter().enumerate() {
        let series_name = if s.name.is_empty() {
            chart.y_label.clone()
        } else {
            s.name.clone()
        };
        let color = palette_color(si);
        for (ci, cat) in categories.iter().enumerate() {
            let Some(&val) = s.y.get(ci) else {
                continue;
            };
            if !val.is_finite() {
                continue;
            }
            let bx =
                plot.left + (ci as f64) * band_w + group_pad + (si as f64) * (bar_w + inner_gap);
            let vy = plot.y_to_px(val, &y_scale);
            let (by, bh) = if val >= 0.0 {
                (vy, (zero_y - vy).max(0.0))
            } else {
                (zero_y, (vy - zero_y).max(0.0))
            };
            let tip = if series_name.is_empty() {
                format!("{cat}: {}", fmt_tick(val))
            } else {
                format!("{series_name} — {cat}: {}", fmt_tick(val))
            };
            let _ = write!(
                svg,
                "<rect class=\"sh-bar\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{color}\" data-category=\"{}\" data-series=\"{}\" data-value=\"{}\"><title>{}</title></rect>",
                fmt_coord(bx),
                fmt_coord(by),
                fmt_coord(bar_w),
                fmt_coord(bh),
                escape_attr(cat),
                escape_attr(&series_name),
                fmt_data_num(val),
                escape_text(&tip),
            );
            if show_value_labels {
                let label_y = if val >= 0.0 {
                    (by - 5.0).max(plot.top + 10.0)
                } else {
                    (by + bh + 12.0).min(plot.bottom - 2.0)
                };
                let _ = write!(
                    svg,
                    "<text class=\"sh-bar-label\" x=\"{}\" y=\"{}\" text-anchor=\"middle\" font-family=\"{FONT_STACK}\" font-size=\"10\" fill=\"{INK_MUTED}\">{}</text>",
                    fmt_coord(bx + bar_w * 0.5),
                    fmt_coord(label_y),
                    escape_text(&fmt_tick(val)),
                );
            }
        }
    }
    svg.push_str("</g>");
}

// ---------------------------------------------------------------------------
// 2. Line chart

fn render_line(svg: &mut String, chart: &Chart, w: f64, h: f64, top: f64) {
    let numeric_x = chart.series.iter().all(|s| s.categories.is_empty())
        && chart.series.iter().any(|s| !s.x.is_empty());

    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    let mut x_min = f64::INFINITY;
    let mut x_max = f64::NEG_INFINITY;
    let mut max_len = 0usize;

    for s in &chart.series {
        if numeric_x {
            let n = s.x.len().min(s.y.len());
            for i in 0..n {
                let (xv, yv) = (s.x[i], s.y[i]);
                if xv.is_finite() && yv.is_finite() {
                    x_min = x_min.min(xv);
                    x_max = x_max.max(xv);
                    y_min = y_min.min(yv);
                    y_max = y_max.max(yv);
                }
            }
        } else {
            max_len = max_len.max(s.y.len()).max(s.categories.len());
            for &yv in &s.y {
                if yv.is_finite() {
                    y_min = y_min.min(yv);
                    y_max = y_max.max(yv);
                }
            }
        }
    }

    if !y_min.is_finite()
        || !y_max.is_finite()
        || (numeric_x && (!x_min.is_finite() || !x_max.is_finite()))
    {
        draw_empty_state(svg, chart, w, h, top);
        return;
    }

    let y_scale = NiceScale::new(y_min, y_max, 5, false, 0.08);
    let left = left_margin_for_y_ticks(&y_scale, !chart.y_label.is_empty());

    if numeric_x {
        let bottom_margin = if chart.x_label.is_empty() { 40.0 } else { 56.0 };
        let plot = PlotArea {
            left,
            top,
            right: w - 24.0,
            bottom: (h - bottom_margin).max(top + 40.0),
        };
        let x_scale = NiceScale::new(x_min, x_max, 6, false, 0.05);
        draw_y_grid_and_axis(svg, plot, &y_scale, &chart.y_label);
        draw_numeric_x_grid_and_axis(svg, plot, &x_scale, &chart.x_label, h, false);

        svg.push_str("<g class=\"sh-lines\">");
        for (si, s) in chart.series.iter().enumerate() {
            let color = palette_color(si);
            let series_name = if s.name.is_empty() {
                format!("Series {}", si + 1)
            } else {
                s.name.clone()
            };
            let n = s.x.len().min(s.y.len());
            let mut segments: Vec<Vec<(f64, f64)>> = Vec::new();
            let mut current: Vec<(f64, f64)> = Vec::new();
            let mut points: Vec<(f64, f64, f64, f64)> = Vec::new();

            for i in 0..n {
                let (xv, yv) = (s.x[i], s.y[i]);
                if xv.is_finite() && yv.is_finite() {
                    let px = plot.x_to_px(xv, &x_scale);
                    let py = plot.y_to_px(yv, &y_scale);
                    current.push((px, py));
                    points.push((px, py, xv, yv));
                } else if !current.is_empty() {
                    segments.push(std::mem::take(&mut current));
                }
            }
            if !current.is_empty() {
                segments.push(current);
            }

            for seg in &segments {
                if seg.len() >= 2 {
                    let coords: Vec<String> = seg
                        .iter()
                        .map(|&(px, py)| format!("{},{}", fmt_coord(px), fmt_coord(py)))
                        .collect();
                    let _ = write!(
                        svg,
                        "<polyline class=\"sh-line\" fill=\"none\" stroke=\"{color}\" stroke-width=\"2.25\" stroke-linejoin=\"round\" stroke-linecap=\"round\" data-series=\"{}\" points=\"{}\"/>",
                        escape_attr(&series_name),
                        coords.join(" "),
                    );
                }
            }
            for (px, py, xv, yv) in points {
                let tip = format!("{series_name}: ({}, {})", fmt_tick(xv), fmt_tick(yv));
                let _ = write!(
                    svg,
                    "<circle class=\"sh-point\" cx=\"{}\" cy=\"{}\" r=\"4\" fill=\"{color}\" stroke=\"{BG_PAPER}\" stroke-width=\"1.5\" data-series=\"{}\" data-x=\"{}\" data-y=\"{}\" data-category=\"{}\"><title>{}</title></circle>",
                    fmt_coord(px),
                    fmt_coord(py),
                    escape_attr(&series_name),
                    fmt_data_num(xv),
                    fmt_data_num(yv),
                    escape_attr(&fmt_tick(xv)),
                    escape_text(&tip),
                );
            }
        }
        svg.push_str("</g>");
    } else {
        let categories: Vec<String> = (0..max_len)
            .map(|i| {
                chart
                    .series
                    .iter()
                    .find_map(|s| s.categories.get(i).filter(|c| !c.is_empty()).cloned())
                    .unwrap_or_else(|| (i + 1).to_string())
            })
            .collect();
        let angled = max_len > 6 || categories.iter().any(|c| c.chars().count() > 12);
        let bottom_margin = if angled {
            if chart.x_label.is_empty() { 76.0 } else { 92.0 }
        } else if chart.x_label.is_empty() {
            40.0
        } else {
            56.0
        };
        let plot = PlotArea {
            left,
            top,
            right: w - 24.0,
            bottom: (h - bottom_margin).max(top + 40.0),
        };
        draw_y_grid_and_axis(svg, plot, &y_scale, &chart.y_label);

        let centers: Vec<f64> = if max_len <= 1 {
            vec![(plot.left + plot.right) * 0.5]
        } else {
            let side_pad = (plot.width() / (max_len as f64) * 0.35).min(36.0);
            let usable = (plot.width() - 2.0 * side_pad).max(1.0);
            (0..max_len)
                .map(|i| plot.left + side_pad + (i as f64 / (max_len - 1) as f64) * usable)
                .collect()
        };
        draw_categorical_x_axis(svg, plot, &categories, &centers, angled, &chart.x_label, h);

        svg.push_str("<g class=\"sh-lines\">");
        for (si, s) in chart.series.iter().enumerate() {
            let color = palette_color(si);
            let series_name = if s.name.is_empty() {
                format!("Series {}", si + 1)
            } else {
                s.name.clone()
            };
            let mut segments: Vec<Vec<(f64, f64)>> = Vec::new();
            let mut current: Vec<(f64, f64)> = Vec::new();
            let mut points: Vec<(f64, f64, f64, f64, &str)> = Vec::new();

            for (i, cat) in categories.iter().enumerate() {
                let Some(&yv) = s.y.get(i) else {
                    if !current.is_empty() {
                        segments.push(std::mem::take(&mut current));
                    }
                    continue;
                };
                if yv.is_finite() {
                    let px = centers[i];
                    let py = plot.y_to_px(yv, &y_scale);
                    let xv =
                        s.x.get(i)
                            .copied()
                            .filter(|v| v.is_finite())
                            .unwrap_or(i as f64);
                    current.push((px, py));
                    points.push((px, py, xv, yv, cat.as_str()));
                } else if !current.is_empty() {
                    segments.push(std::mem::take(&mut current));
                }
            }
            if !current.is_empty() {
                segments.push(current);
            }

            for seg in &segments {
                if seg.len() >= 2 {
                    let coords: Vec<String> = seg
                        .iter()
                        .map(|&(px, py)| format!("{},{}", fmt_coord(px), fmt_coord(py)))
                        .collect();
                    let _ = write!(
                        svg,
                        "<polyline class=\"sh-line\" fill=\"none\" stroke=\"{color}\" stroke-width=\"2.25\" stroke-linejoin=\"round\" stroke-linecap=\"round\" data-series=\"{}\" points=\"{}\"/>",
                        escape_attr(&series_name),
                        coords.join(" "),
                    );
                }
            }
            for (px, py, xv, yv, cat) in points {
                let tip = format!("{series_name} — {cat}: {}", fmt_tick(yv));
                let _ = write!(
                    svg,
                    "<circle class=\"sh-point\" cx=\"{}\" cy=\"{}\" r=\"4\" fill=\"{color}\" stroke=\"{BG_PAPER}\" stroke-width=\"1.5\" data-series=\"{}\" data-x=\"{}\" data-y=\"{}\" data-category=\"{}\"><title>{}</title></circle>",
                    fmt_coord(px),
                    fmt_coord(py),
                    escape_attr(&series_name),
                    fmt_data_num(xv),
                    fmt_data_num(yv),
                    escape_attr(cat),
                    escape_text(&tip),
                );
            }
        }
        svg.push_str("</g>");
    }
}

// ---------------------------------------------------------------------------
// 3. Histogram

fn render_histogram(svg: &mut String, chart: &Chart, w: f64, h: f64, top: f64) {
    let Some(series) = chart.series.first() else {
        draw_empty_state(svg, chart, w, h, top);
        return;
    };

    let n = series.y.len();
    let mut y_max = f64::NEG_INFINITY;
    let mut valid_count = 0usize;
    for &c in &series.y {
        if c.is_finite() {
            y_max = y_max.max(c);
            valid_count += 1;
        }
    }
    if n == 0 || valid_count == 0 || !y_max.is_finite() {
        draw_empty_state(svg, chart, w, h, top);
        return;
    }

    let y_scale = NiceScale::new(0.0, y_max.max(0.0), 5, true, 0.0);
    let left = left_margin_for_y_ticks(&y_scale, !chart.y_label.is_empty());

    // Use numeric bin edges when `series.x` gives strictly increasing finite midpoints.
    let numeric_edges = if series.x.len() == n
        && n >= 2
        && series.x.iter().all(|v| v.is_finite())
        && series.x.windows(2).all(|pair| pair[1] > pair[0])
    {
        let mut edges = Vec::with_capacity(n + 1);
        edges.push(series.x[0] - 0.5 * (series.x[1] - series.x[0]));
        for i in 1..n {
            edges.push(0.5 * (series.x[i - 1] + series.x[i]));
        }
        edges.push(series.x[n - 1] + 0.5 * (series.x[n - 1] - series.x[n - 2]));
        Some(edges)
    } else {
        None
    };

    let bottom_margin = if numeric_edges.is_some() {
        if chart.x_label.is_empty() { 40.0 } else { 56.0 }
    } else {
        let angled = n > 6 || series.categories.iter().any(|c| c.chars().count() > 10);
        if angled {
            if chart.x_label.is_empty() { 76.0 } else { 92.0 }
        } else if chart.x_label.is_empty() {
            40.0
        } else {
            56.0
        }
    };

    let plot = PlotArea {
        left,
        top,
        right: w - 24.0,
        bottom: (h - bottom_margin).max(top + 40.0),
    };
    draw_y_grid_and_axis(svg, plot, &y_scale, &chart.y_label);

    let zero_y = plot.y_to_px(0.0, &y_scale);
    let color = palette_color(0);

    if let Some(edges) = numeric_edges {
        let x_scale = NiceScale::new(edges[0], edges[n], 6, false, 0.0);
        draw_numeric_x_grid_and_axis(svg, plot, &x_scale, &chart.x_label, h, false);

        svg.push_str("<g class=\"sh-histogram\">");
        for i in 0..n {
            let count = series.y[i];
            if !count.is_finite() {
                continue;
            }
            let count = count.max(0.0);
            let x0 = plot.x_to_px(edges[i], &x_scale);
            let x1 = plot.x_to_px(edges[i + 1], &x_scale);
            let bw = (x1 - x0).max(1.0);
            let by = plot.y_to_px(count, &y_scale);
            let bh = (zero_y - by).max(0.0);
            let mid = series.x[i];
            let bin_label = series
                .categories
                .get(i)
                .filter(|c| !c.is_empty())
                .cloned()
                .unwrap_or_else(|| format!("[{}, {})", fmt_tick(edges[i]), fmt_tick(edges[i + 1])));
            let tip = format!("{bin_label}: {}", fmt_tick(count));
            let _ = write!(
                svg,
                "<rect class=\"sh-bar sh-hist-bin\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{color}\" stroke=\"{BG_PAPER}\" stroke-width=\"1\" data-bin=\"{}\" data-x=\"{}\" data-count=\"{}\" data-value=\"{}\"><title>{}</title></rect>",
                fmt_coord(x0),
                fmt_coord(by),
                fmt_coord(bw),
                fmt_coord(bh),
                escape_attr(&bin_label),
                fmt_data_num(mid),
                fmt_data_num(count),
                fmt_data_num(count),
                escape_text(&tip),
            );
        }
        svg.push_str("</g>");
    } else {
        let bin_labels: Vec<String> = (0..n)
            .map(|i| {
                series
                    .categories
                    .get(i)
                    .filter(|c| !c.is_empty())
                    .cloned()
                    .or_else(|| {
                        series
                            .x
                            .get(i)
                            .copied()
                            .filter(|v| v.is_finite())
                            .map(fmt_tick)
                    })
                    .unwrap_or_else(|| (i + 1).to_string())
            })
            .collect();
        let angled = n > 6 || bin_labels.iter().any(|c| c.chars().count() > 10);
        let bw = plot.width() / (n as f64);
        let centers: Vec<f64> = (0..n).map(|i| plot.left + (i as f64 + 0.5) * bw).collect();
        draw_categorical_x_axis(svg, plot, &bin_labels, &centers, angled, &chart.x_label, h);

        svg.push_str("<g class=\"sh-histogram\">");
        for i in 0..n {
            let count = series.y[i];
            if !count.is_finite() {
                continue;
            }
            let count = count.max(0.0);
            let x0 = plot.left + (i as f64) * bw;
            let by = plot.y_to_px(count, &y_scale);
            let bh = (zero_y - by).max(0.0);
            let xv = series
                .x
                .get(i)
                .copied()
                .filter(|v| v.is_finite())
                .unwrap_or(i as f64);
            let tip = format!("{}: {}", bin_labels[i], fmt_tick(count));
            let _ = write!(
                svg,
                "<rect class=\"sh-bar sh-hist-bin\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{color}\" stroke=\"{BG_PAPER}\" stroke-width=\"1\" data-bin=\"{}\" data-x=\"{}\" data-count=\"{}\" data-value=\"{}\"><title>{}</title></rect>",
                fmt_coord(x0),
                fmt_coord(by),
                fmt_coord(bw.max(1.0)),
                fmt_coord(bh),
                escape_attr(&bin_labels[i]),
                fmt_data_num(xv),
                fmt_data_num(count),
                fmt_data_num(count),
                escape_text(&tip),
            );
        }
        svg.push_str("</g>");
    }
}

// ---------------------------------------------------------------------------
// 4. Scatter plot

fn render_scatter(svg: &mut String, chart: &Chart, w: f64, h: f64, top: f64) {
    let mut x_min = f64::INFINITY;
    let mut x_max = f64::NEG_INFINITY;
    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;

    for s in &chart.series {
        let n = s.x.len().min(s.y.len());
        for i in 0..n {
            let (xv, yv) = (s.x[i], s.y[i]);
            if xv.is_finite() && yv.is_finite() {
                x_min = x_min.min(xv);
                x_max = x_max.max(xv);
                y_min = y_min.min(yv);
                y_max = y_max.max(yv);
            }
        }
    }

    if !x_min.is_finite() || !x_max.is_finite() || !y_min.is_finite() || !y_max.is_finite() {
        draw_empty_state(svg, chart, w, h, top);
        return;
    }

    let x_scale = NiceScale::new(x_min, x_max, 6, false, 0.06);
    let y_scale = NiceScale::new(y_min, y_max, 5, false, 0.08);
    let left = left_margin_for_y_ticks(&y_scale, !chart.y_label.is_empty());
    let bottom_margin = if chart.x_label.is_empty() { 40.0 } else { 56.0 };

    let plot = PlotArea {
        left,
        top,
        right: w - 24.0,
        bottom: (h - bottom_margin).max(top + 40.0),
    };

    draw_y_grid_and_axis(svg, plot, &y_scale, &chart.y_label);
    draw_numeric_x_grid_and_axis(svg, plot, &x_scale, &chart.x_label, h, true);

    svg.push_str("<g class=\"sh-scatter\">");
    for (si, s) in chart.series.iter().enumerate() {
        let color = palette_color(si);
        let series_name = if s.name.is_empty() {
            format!("Series {}", si + 1)
        } else {
            s.name.clone()
        };
        let n = s.x.len().min(s.y.len());
        for i in 0..n {
            let (xv, yv) = (s.x[i], s.y[i]);
            if !xv.is_finite() || !yv.is_finite() {
                continue;
            }
            let cx = plot.x_to_px(xv, &x_scale);
            let cy = plot.y_to_px(yv, &y_scale);
            let tip = if chart.series.len() > 1 || !s.name.is_empty() {
                format!("{series_name}: ({}, {})", fmt_tick(xv), fmt_tick(yv))
            } else {
                format!("({}, {})", fmt_tick(xv), fmt_tick(yv))
            };
            let _ = write!(
                svg,
                "<circle class=\"sh-point sh-scatter-point\" cx=\"{}\" cy=\"{}\" r=\"4.5\" fill=\"{color}\" fill-opacity=\"0.85\" stroke=\"{BG_PAPER}\" stroke-width=\"1.2\" data-series=\"{}\" data-x=\"{}\" data-y=\"{}\"><title>{}</title></circle>",
                fmt_coord(cx),
                fmt_coord(cy),
                escape_attr(&series_name),
                fmt_data_num(xv),
                fmt_data_num(yv),
                escape_text(&tip),
            );
        }
    }
    svg.push_str("</g>");
}

// ---------------------------------------------------------------------------
// 5. Boxplot

pub(crate) struct BoxGroup {
    pub(crate) label: String,
    pub(crate) min_w: f64,
    pub(crate) q1: f64,
    pub(crate) median: f64,
    pub(crate) q3: f64,
    pub(crate) max_w: f64,
    pub(crate) outliers: Vec<f64>,
}

fn quantile_sorted(sorted: &[f64], p: f64) -> f64 {
    let n = sorted.len();
    if n == 0 {
        return f64::NAN;
    }
    if n == 1 {
        return sorted[0];
    }
    let idx = p.clamp(0.0, 1.0) * (n - 1) as f64;
    let lo = idx.floor() as usize;
    let hi = idx.ceil() as usize;
    let frac = idx - lo as f64;
    sorted[lo] * (1.0 - frac) + sorted[hi] * frac
}

pub(crate) fn extract_boxplot_groups(chart: &Chart) -> Vec<BoxGroup> {
    let mut groups = Vec::new();
    for (idx, s) in chart.series.iter().enumerate() {
        let label = if !s.name.is_empty() {
            s.name.clone()
        } else if let Some(cat) = s.categories.first().filter(|c| !c.is_empty()) {
            cat.clone()
        } else {
            format!("Group {}", idx + 1)
        };

        let summary = if s.y.len() >= 5 && s.y[..5].iter().all(|v| v.is_finite()) {
            Some((s.y[0], s.y[1], s.y[2], s.y[3], s.y[4]))
        } else {
            let mut vals: Vec<f64> = s.y.iter().copied().filter(|v| v.is_finite()).collect();
            if vals.is_empty() {
                None
            } else {
                vals.sort_by(|a, b| a.total_cmp(b));
                Some((
                    vals[0],
                    quantile_sorted(&vals, 0.25),
                    quantile_sorted(&vals, 0.50),
                    quantile_sorted(&vals, 0.75),
                    vals[vals.len() - 1],
                ))
            }
        };

        let Some((min_w, q1, median, q3, max_w)) = summary else {
            continue;
        };

        let outliers: Vec<f64> = s.x.iter().copied().filter(|v| v.is_finite()).collect();
        groups.push(BoxGroup {
            label,
            min_w,
            q1,
            median,
            q3,
            max_w,
            outliers,
        });
    }
    groups
}

fn render_boxplot(svg: &mut String, chart: &Chart, w: f64, h: f64, top: f64) {
    let groups = extract_boxplot_groups(chart);
    if groups.is_empty() {
        draw_empty_state(svg, chart, w, h, top);
        return;
    }

    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;
    for g in &groups {
        for v in [g.min_w, g.q1, g.median, g.q3, g.max_w]
            .into_iter()
            .chain(g.outliers.iter().copied())
        {
            if v.is_finite() {
                y_min = y_min.min(v);
                y_max = y_max.max(v);
            }
        }
    }

    if !y_min.is_finite() || !y_max.is_finite() {
        draw_empty_state(svg, chart, w, h, top);
        return;
    }

    let labels: Vec<String> = groups.iter().map(|g| g.label.clone()).collect();
    let angled = groups.len() > 6 || labels.iter().any(|c| c.chars().count() > 12);
    let bottom_margin = if angled {
        if chart.x_label.is_empty() { 76.0 } else { 92.0 }
    } else if chart.x_label.is_empty() {
        40.0
    } else {
        56.0
    };

    let y_scale = NiceScale::new(y_min, y_max, 5, false, 0.08);
    let left = left_margin_for_y_ticks(&y_scale, !chart.y_label.is_empty());
    let plot = PlotArea {
        left,
        top,
        right: w - 24.0,
        bottom: (h - bottom_margin).max(top + 40.0),
    };

    draw_y_grid_and_axis(svg, plot, &y_scale, &chart.y_label);

    let band_w = plot.width() / (groups.len() as f64);
    let centers: Vec<f64> = (0..groups.len())
        .map(|i| plot.left + (i as f64 + 0.5) * band_w)
        .collect();
    draw_categorical_x_axis(svg, plot, &labels, &centers, angled, &chart.x_label, h);

    let box_w = (band_w * 0.46).clamp(14.0, 64.0);
    let cap_w = (box_w * 0.5).clamp(8.0, 36.0);

    svg.push_str("<g class=\"sh-boxplots\">");
    for (gi, g) in groups.iter().enumerate() {
        let color = palette_color(gi);
        let cx = centers[gi];
        let x_box = cx - box_w * 0.5;
        let x_cap_l = cx - cap_w * 0.5;
        let x_cap_r = cx + cap_w * 0.5;

        let y_min_px = plot.y_to_px(g.min_w, &y_scale);
        let y_q1_px = plot.y_to_px(g.q1, &y_scale);
        let y_med_px = plot.y_to_px(g.median, &y_scale);
        let y_q3_px = plot.y_to_px(g.q3, &y_scale);
        let y_max_px = plot.y_to_px(g.max_w, &y_scale);

        let box_top = y_q3_px.min(y_q1_px);
        let box_bot = y_q3_px.max(y_q1_px);
        let box_h = (box_bot - box_top).max(1.0);

        let tip = format!(
            "{}: min={}, Q1={}, median={}, Q3={}, max={}",
            g.label,
            fmt_tick(g.min_w),
            fmt_tick(g.q1),
            fmt_tick(g.median),
            fmt_tick(g.q3),
            fmt_tick(g.max_w),
        );

        let _ = write!(
            svg,
            "<g class=\"sh-boxplot-group\" data-group=\"{}\" data-min=\"{}\" data-q1=\"{}\" data-median=\"{}\" data-q3=\"{}\" data-max=\"{}\"><title>{}</title>",
            escape_attr(&g.label),
            fmt_data_num(g.min_w),
            fmt_data_num(g.q1),
            fmt_data_num(g.median),
            fmt_data_num(g.q3),
            fmt_data_num(g.max_w),
            escape_text(&tip),
        );
        // Upper whisker stem (max_w down to Q3).
        let _ = write!(
            svg,
            "<line class=\"sh-boxplot-whisker sh-boxplot-whisker-hi\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{color}\" stroke-width=\"1.5\"/>",
            fmt_coord(cx),
            fmt_coord(y_max_px),
            fmt_coord(cx),
            fmt_coord(box_top),
        );
        // Lower whisker stem (Q1 down to min_w).
        let _ = write!(
            svg,
            "<line class=\"sh-boxplot-whisker sh-boxplot-whisker-lo\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{color}\" stroke-width=\"1.5\"/>",
            fmt_coord(cx),
            fmt_coord(box_bot),
            fmt_coord(cx),
            fmt_coord(y_min_px),
        );
        // Upper whisker end cap.
        let _ = write!(
            svg,
            "<line class=\"sh-boxplot-cap sh-boxplot-cap-hi\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{color}\" stroke-width=\"1.5\"/>",
            fmt_coord(x_cap_l),
            fmt_coord(y_max_px),
            fmt_coord(x_cap_r),
            fmt_coord(y_max_px),
        );
        // Lower whisker end cap.
        let _ = write!(
            svg,
            "<line class=\"sh-boxplot-cap sh-boxplot-cap-lo\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{color}\" stroke-width=\"1.5\"/>",
            fmt_coord(x_cap_l),
            fmt_coord(y_min_px),
            fmt_coord(x_cap_r),
            fmt_coord(y_min_px),
        );
        // IQR box (Q1 to Q3).
        let _ = write!(
            svg,
            "<rect class=\"sh-boxplot-box\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{color}\" fill-opacity=\"0.22\" stroke=\"{color}\" stroke-width=\"1.75\" rx=\"2\"/>",
            fmt_coord(x_box),
            fmt_coord(box_top),
            fmt_coord(box_w),
            fmt_coord(box_h),
        );
        // Bold median line.
        let _ = write!(
            svg,
            "<line class=\"sh-boxplot-median\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{color}\" stroke-width=\"2.75\"/>",
            fmt_coord(x_box),
            fmt_coord(y_med_px),
            fmt_coord(x_box + box_w),
            fmt_coord(y_med_px),
        );
        // Outliers.
        for &ov in &g.outliers {
            let oy = plot.y_to_px(ov, &y_scale);
            let otip = format!("{} outlier: {}", g.label, fmt_tick(ov));
            let _ = write!(
                svg,
                "<circle class=\"sh-point sh-boxplot-outlier\" cx=\"{}\" cy=\"{}\" r=\"3.5\" fill=\"{BG_PAPER}\" stroke=\"{color}\" stroke-width=\"1.5\" data-group=\"{}\" data-outlier=\"{}\"><title>{}</title></circle>",
                fmt_coord(cx),
                fmt_coord(oy),
                escape_attr(&g.label),
                fmt_data_num(ov),
                escape_text(&otip),
            );
        }
        svg.push_str("</g>");
    }
    svg.push_str("</g>");
}

// ---------------------------------------------------------------------------
// 6. Normal Q-Q plot

/// Computes `(slope, intercept)` for a Q-Q reference line through `(Q1_x, Q1_y)`
/// and `(Q3_x, Q3_y)`, falling back to `(mean, sd)` or a 45-degree line for
/// degenerate inputs.
pub(crate) fn qq_reference_line(xs: &[f64], ys: &[f64]) -> Option<(f64, f64)> {
    let n = xs.len().min(ys.len());
    let mut fx = Vec::with_capacity(n);
    let mut fy = Vec::with_capacity(n);
    for i in 0..n {
        if xs[i].is_finite() && ys[i].is_finite() {
            fx.push(xs[i]);
            fy.push(ys[i]);
        }
    }
    if fx.is_empty() {
        return None;
    }
    if fx.len() == 1 {
        return Some((1.0, fy[0] - fx[0]));
    }
    fx.sort_by(|a, b| a.total_cmp(b));
    fy.sort_by(|a, b| a.total_cmp(b));

    let qx1 = quantile_sorted(&fx, 0.25);
    let qx3 = quantile_sorted(&fx, 0.75);
    let qy1 = quantile_sorted(&fy, 0.25);
    let qy3 = quantile_sorted(&fy, 0.75);

    if (qx3 - qx1).abs() > 1e-12 {
        let slope = (qy3 - qy1) / (qx3 - qx1);
        let intercept = qy1 - slope * qx1;
        return Some((slope, intercept));
    }

    let len = fx.len() as f64;
    let mx = fx.iter().sum::<f64>() / len;
    let my = fy.iter().sum::<f64>() / len;
    let vx = fx.iter().map(|v| (v - mx).powi(2)).sum::<f64>();
    let vy = fy.iter().map(|v| (v - my).powi(2)).sum::<f64>();
    if vx > 1e-12 {
        let slope = (vy / vx).sqrt();
        Some((slope, my - slope * mx))
    } else {
        Some((1.0, my - mx))
    }
}

/// Clips the infinite line `y = slope * x + intercept` to `[x_min, x_max] x [y_min, y_max]`.
pub(crate) fn clip_line_to_rect(
    slope: f64,
    intercept: f64,
    x_min: f64,
    x_max: f64,
    y_min: f64,
    y_max: f64,
) -> Option<(f64, f64, f64, f64)> {
    let eps_x = (x_max - x_min).abs().max(1.0) * 1e-9;
    let eps_y = (y_max - y_min).abs().max(1.0) * 1e-9;
    let mut pts: Vec<(f64, f64)> = Vec::new();

    let y_at_xmin = slope * x_min + intercept;
    if y_at_xmin >= y_min - eps_y && y_at_xmin <= y_max + eps_y {
        pts.push((x_min, y_at_xmin.clamp(y_min, y_max)));
    }
    let y_at_xmax = slope * x_max + intercept;
    if y_at_xmax >= y_min - eps_y && y_at_xmax <= y_max + eps_y {
        pts.push((x_max, y_at_xmax.clamp(y_min, y_max)));
    }
    if slope.abs() > 1e-12 {
        let x_at_ymin = (y_min - intercept) / slope;
        if x_at_ymin >= x_min - eps_x && x_at_ymin <= x_max + eps_x {
            pts.push((x_at_ymin.clamp(x_min, x_max), y_min));
        }
        let x_at_ymax = (y_max - intercept) / slope;
        if x_at_ymax >= x_min - eps_x && x_at_ymax <= x_max + eps_x {
            pts.push((x_at_ymax.clamp(x_min, x_max), y_max));
        }
    }

    if pts.len() < 2 {
        return None;
    }

    // Pick the two most distant clipped intersection points.
    let mut best = (pts[0], pts[1]);
    let mut best_d2 = -1.0f64;
    for i in 0..pts.len() {
        for j in (i + 1)..pts.len() {
            let dx = pts[i].0 - pts[j].0;
            let dy = pts[i].1 - pts[j].1;
            let d2 = dx * dx + dy * dy;
            if d2 > best_d2 {
                best_d2 = d2;
                best = (pts[i], pts[j]);
            }
        }
    }
    if best_d2 <= 1e-18 {
        return None;
    }
    let (a, b) = if best.0.0 <= best.1.0 {
        (best.0, best.1)
    } else {
        (best.1, best.0)
    };
    Some((a.0, a.1, b.0, b.1))
}

fn render_qq_plot(svg: &mut String, chart: &Chart, w: f64, h: f64, top: f64) {
    let mut x_min = f64::INFINITY;
    let mut x_max = f64::NEG_INFINITY;
    let mut y_min = f64::INFINITY;
    let mut y_max = f64::NEG_INFINITY;

    for s in &chart.series {
        let n = s.x.len().min(s.y.len());
        for i in 0..n {
            let (xv, yv) = (s.x[i], s.y[i]);
            if xv.is_finite() && yv.is_finite() {
                x_min = x_min.min(xv);
                x_max = x_max.max(xv);
                y_min = y_min.min(yv);
                y_max = y_max.max(yv);
            }
        }
    }

    if !x_min.is_finite() || !x_max.is_finite() || !y_min.is_finite() || !y_max.is_finite() {
        draw_empty_state(svg, chart, w, h, top);
        return;
    }

    let x_scale = NiceScale::new(x_min, x_max, 6, false, 0.06);
    let y_scale = NiceScale::new(y_min, y_max, 5, false, 0.08);
    let left = left_margin_for_y_ticks(&y_scale, true);
    let bottom_margin = 56.0;

    let plot = PlotArea {
        left,
        top,
        right: w - 24.0,
        bottom: (h - bottom_margin).max(top + 40.0),
    };

    let x_label = if chart.x_label.is_empty() {
        "Theoretical Quantiles"
    } else {
        &chart.x_label
    };
    let y_label = if chart.y_label.is_empty() {
        "Observed Values"
    } else {
        &chart.y_label
    };

    draw_y_grid_and_axis(svg, plot, &y_scale, y_label);
    draw_numeric_x_grid_and_axis(svg, plot, &x_scale, x_label, h, true);

    svg.push_str("<g class=\"sh-qq-plot\">");
    for (si, s) in chart.series.iter().enumerate() {
        let color = palette_color(si);
        let ref_color = if chart.series.len() == 1 {
            PALETTE[1]
        } else {
            color
        };
        let series_name = if s.name.is_empty() {
            format!("Series {}", si + 1)
        } else {
            s.name.clone()
        };

        // Dashed diagonal reference line (through Q1/Q3).
        if let Some((slope, intercept)) = qq_reference_line(&s.x, &s.y)
            && let Some((ax, ay, bx, by)) = clip_line_to_rect(
                slope,
                intercept,
                x_scale.min,
                x_scale.max,
                y_scale.min,
                y_scale.max,
            )
        {
            let _ = write!(
                svg,
                "<line class=\"sh-qq-refline\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{ref_color}\" stroke-width=\"1.6\" stroke-dasharray=\"6 4\" data-series=\"{}\" data-slope=\"{}\" data-intercept=\"{}\"/>",
                fmt_coord(plot.x_to_px(ax, &x_scale)),
                fmt_coord(plot.y_to_px(ay, &y_scale)),
                fmt_coord(plot.x_to_px(bx, &x_scale)),
                fmt_coord(plot.y_to_px(by, &y_scale)),
                escape_attr(&series_name),
                fmt_data_num(slope),
                fmt_data_num(intercept),
            );
        }

        let n = s.x.len().min(s.y.len());
        for i in 0..n {
            let (xv, yv) = (s.x[i], s.y[i]);
            if !xv.is_finite() || !yv.is_finite() {
                continue;
            }
            let cx = plot.x_to_px(xv, &x_scale);
            let cy = plot.y_to_px(yv, &y_scale);
            let tip = if chart.series.len() > 1 || !s.name.is_empty() {
                format!("{series_name}: ({}, {})", fmt_tick(xv), fmt_tick(yv))
            } else {
                format!("({}, {})", fmt_tick(xv), fmt_tick(yv))
            };
            let _ = write!(
                svg,
                "<circle class=\"sh-point sh-qq-point\" cx=\"{}\" cy=\"{}\" r=\"4.2\" fill=\"{color}\" fill-opacity=\"0.85\" stroke=\"{BG_PAPER}\" stroke-width=\"1.2\" data-series=\"{}\" data-x=\"{}\" data-y=\"{}\"><title>{}</title></circle>",
                fmt_coord(cx),
                fmt_coord(cy),
                escape_attr(&series_name),
                fmt_data_num(xv),
                fmt_data_num(yv),
                escape_text(&tip),
            );
        }
    }
    svg.push_str("</g>");
}

// ---------------------------------------------------------------------------
// Formatting helpers

fn fmt_coord(v: f64) -> String {
    let clean = if !v.is_finite() || v.abs() < 1e-9 {
        0.0
    } else {
        v
    };
    let s = format!("{clean:.2}");
    if let Some(trimmed) = s.strip_suffix(".00") {
        trimmed.to_string()
    } else if s.contains('.') && s.ends_with('0') {
        s.trim_end_matches('0').to_string()
    } else {
        s
    }
}

fn fmt_data_num(v: f64) -> String {
    let clean = if v == 0.0 { 0.0 } else { v };
    format!("{clean}")
}

pub(crate) fn fmt_tick(v: f64) -> String {
    if !v.is_finite() {
        return String::new();
    }
    let clean = if v.abs() < 1e-12 { 0.0 } else { v };
    if clean == 0.0 {
        return "0".to_string();
    }
    if clean.abs() >= 1_000_000.0 || clean.abs() < 0.001 {
        return format!("{clean:.2e}");
    }
    if (clean - clean.round()).abs() < 1e-9 {
        return format!("{:.0}", clean.round());
    }
    let s = format!("{clean:.4}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn truncate_label(label: &str, max_chars: usize) -> String {
    let count = label.chars().count();
    if count <= max_chars {
        label.to_string()
    } else {
        let mut out: String = label.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xml::parse_xml;

    #[test]
    fn bar_chart_renders_valid_xml_and_data_attrs() {
        let chart = Chart::new(ChartKind::Bar, "Sales by Region", "Region", "Revenue")
            .with_subtitle("Q4 Summary")
            .with_series(ChartSeries {
                name: "2026".into(),
                categories: vec!["North".into(), "South".into(), "West".into()],
                x: vec![],
                y: vec![10.0, 25.0, -5.0],
            });
        let svg = chart_to_svg(&chart);
        let root = parse_xml(svg.as_bytes()).expect("bar SVG must be valid XML");
        assert_eq!(root.name, "svg");
        assert_eq!(root.attr("role"), Some("img"));
        assert!(svg.contains("data-category=\"North\""));
        assert!(svg.contains("data-value=\"25\""));
        assert!(svg.contains("data-value=\"-5\""));
    }

    #[test]
    fn line_chart_skips_nan_and_draws_legend() {
        let chart = Chart::new(ChartKind::Line, "Trends", "Month", "Score")
            .with_series(ChartSeries {
                name: "Alpha".into(),
                categories: vec!["Jan".into(), "Feb".into(), "Mar".into(), "Apr".into()],
                x: vec![],
                y: vec![1.0, f64::NAN, 3.0, 4.5],
            })
            .with_series(ChartSeries {
                name: "Beta".into(),
                categories: vec!["Jan".into(), "Feb".into(), "Mar".into(), "Apr".into()],
                x: vec![],
                y: vec![2.0, 2.5, 3.5, 4.0],
            });
        let svg = chart_to_svg(&chart);
        let root = parse_xml(svg.as_bytes()).expect("line SVG must be valid XML");
        assert_eq!(root.name, "svg");
        assert!(!svg.contains("NaN"));
        assert!(svg.contains("sh-legend"));
        assert!(svg.contains("<polyline"));
    }

    #[test]
    fn histogram_renders_contiguous_bins() {
        let chart = Chart::new(ChartKind::Histogram, "Age Distribution", "Age", "Count")
            .with_subtitle("Mean = 34.2, SD = 8.1, N = 100")
            .with_series(ChartSeries {
                name: "Frequency".into(),
                categories: vec!["10-20".into(), "20-30".into(), "30-40".into()],
                x: vec![15.0, 25.0, 35.0],
                y: vec![12.0, 45.0, 23.0],
            });
        let svg = chart_to_svg(&chart);
        let root = parse_xml(svg.as_bytes()).expect("histogram SVG must be valid XML");
        assert_eq!(root.name, "svg");
        assert!(svg.contains("data-count=\"45\""));
        assert!(svg.contains("data-bin=\"20-30\""));
    }

    #[test]
    fn scatter_handles_negative_and_xss() {
        let chart = Chart::new(
            ChartKind::Scatter,
            "Height vs <script>alert(1)</script>",
            "X & <Y>",
            "Response",
        )
        .with_series(ChartSeries {
            name: "Group <A>".into(),
            categories: vec![],
            x: vec![-10.0, 0.0, 12.5, f64::INFINITY],
            y: vec![-4.5, 1.2, 8.8, 3.0],
        });
        let svg = chart_to_svg(&chart);
        let root = parse_xml(svg.as_bytes()).expect("scatter SVG must be valid XML");
        assert_eq!(root.name, "svg");
        assert!(!svg.contains("<script"));
        assert!(!svg.contains("Infinity"));
        assert!(svg.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(svg.contains("data-x=\"-10\""));
    }

    #[test]
    fn boxplot_renders_boxes_whiskers_medians_and_outliers() {
        let chart = Chart::new(ChartKind::Boxplot, "Score by Group", "Group", "Score")
            .with_subtitle("Tukey 1.5x IQR whiskers")
            .with_series(ChartSeries {
                name: "Control".into(),
                categories: vec![],
                x: vec![-12.5, 48.0],
                y: vec![-2.0, 10.0, 18.0, 26.0, 38.0],
            })
            .with_series(ChartSeries {
                name: "Treatment".into(),
                categories: vec![],
                x: vec![55.0],
                y: vec![4.0, 15.0, 22.0, 31.0, 42.0],
            });
        let svg = chart_to_svg(&chart);
        let root = parse_xml(svg.as_bytes()).expect("boxplot SVG must be valid XML");
        assert_eq!(root.name, "svg");
        assert_eq!(root.attr("data-chart-kind"), Some("boxplot"));
        assert!(svg.contains("data-group=\"Control\""));
        assert!(svg.contains("data-min=\"-2\""));
        assert!(svg.contains("data-q1=\"10\""));
        assert!(svg.contains("data-median=\"18\""));
        assert!(svg.contains("data-q3=\"26\""));
        assert!(svg.contains("data-max=\"38\""));
        assert!(svg.contains("data-outlier=\"-12.5\""));
        assert!(svg.contains("data-outlier=\"48\""));
        assert!(svg.contains("data-outlier=\"55\""));
        assert!(svg.contains("sh-boxplot-box"));
        assert!(svg.contains("sh-boxplot-median"));
        assert!(svg.contains("sh-boxplot-whisker"));
        assert!(!svg.contains("NaN"));
    }

    #[test]
    fn qq_plot_renders_points_and_dashed_reference_line() {
        let chart = Chart::new(
            ChartKind::QqPlot,
            "Normal Q-Q Plot",
            "Theoretical Quantiles",
            "Observed Values",
        )
        .with_series(ChartSeries {
            name: "Residuals".into(),
            categories: vec![],
            x: vec![-1.5, -0.7, 0.0, 0.7, 1.5],
            y: vec![-2.8, -1.2, 0.1, 1.4, 3.1],
        });
        let svg = chart_to_svg(&chart);
        let root = parse_xml(svg.as_bytes()).expect("Q-Q plot SVG must be valid XML");
        assert_eq!(root.name, "svg");
        assert_eq!(root.attr("data-chart-kind"), Some("qq_plot"));
        assert!(svg.contains("sh-qq-refline"));
        assert!(svg.contains("stroke-dasharray=\"6 4\""));
        assert!(svg.contains("data-series=\"Residuals\""));
        assert!(svg.contains("data-x=\"-1.5\""));
        assert!(svg.contains("data-y=\"3.1\""));
        assert!(!svg.contains("NaN"));
    }

    #[test]
    fn empty_and_single_point_charts_are_safe() {
        for kind in [
            ChartKind::Bar,
            ChartKind::Line,
            ChartKind::Histogram,
            ChartKind::Scatter,
            ChartKind::Boxplot,
            ChartKind::QqPlot,
        ] {
            let empty = Chart::new(kind.clone(), "Empty", "X", "Y");
            let svg = chart_to_svg(&empty);
            assert!(parse_xml(svg.as_bytes()).is_ok());
            assert!(svg.contains("No data to display"));

            let single = Chart::new(kind, "Single", "X", "Y").with_series(ChartSeries {
                name: "S".into(),
                categories: vec!["Only".into()],
                x: vec![5.0],
                y: vec![10.0],
            });
            let svg = chart_to_svg(&single);
            assert!(parse_xml(svg.as_bytes()).is_ok());
            assert!(!svg.contains("NaN"));
            assert!(!svg.contains("inf"));
        }
    }
}
