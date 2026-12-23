use std::fmt::Write as _;

use super::{Align, Chart, Look, OTHER, Paint, Plot, Point, Shape};

/// Colors for a file, each like `#aabbcc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub background: String,
    pub text: String,
    pub muted: String,
    pub grid: String,
    pub series: Vec<String>,
}

impl Theme {
    fn color(&self, paint: Paint) -> &str {
        match paint {
            Paint::Series(OTHER) | Paint::Muted => &self.muted,
            Paint::Series(ix) => self.series.get(ix).unwrap_or(&self.muted),
            Paint::Grid => &self.grid,
            Paint::Text => &self.text,
        }
    }
}

const FONT: &str = "system-ui, -apple-system, 'Segoe UI', 'Noto Sans', sans-serif";

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            // Not allowed in XML, not even escaped.
            c if c.is_control() && !matches!(c, '\n' | '\t') => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

fn path(points: &[Point]) -> String {
    let mut out = String::new();
    for (ix, point) in points.iter().enumerate() {
        let letter = if ix == 0 { 'M' } else { 'L' };
        let _ = write!(out, "{letter}{:.1} {:.1}", point.x, point.y);
    }
    out
}

impl Plot {
    /// The whole chart as an image, with its title and what one has to know
    /// about it.
    pub fn svg(chart: &Chart, title: &str, width: f32, height: f32, theme: &Theme) -> String {
        const EDGE: f32 = 24.;
        let head = if title.is_empty() { 0. } else { 32. };
        let foot = chart.notes.len() as f32 * 16.;
        let plot = Self::new(
            chart,
            width - 2. * EDGE,
            height - 2. * EDGE - head - foot,
            Look::default(),
        );
        let mut out = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" \
             viewBox=\"0 0 {width} {height}\" font-family=\"{FONT}\" role=\"img\">\n\
             <title>{}</title>\n\
             <rect width=\"100%\" height=\"100%\" fill=\"{}\"/>\n",
            escape(title),
            theme.background
        );
        if !title.is_empty() {
            let _ = writeln!(
                out,
                "<text x=\"{EDGE}\" y=\"{}\" font-size=\"15\" font-weight=\"600\" \
                 fill=\"{}\">{}</text>",
                EDGE + 12.,
                theme.text,
                escape(title)
            );
        }
        let _ = writeln!(out, "<g transform=\"translate({EDGE} {})\">", EDGE + head);
        for shape in &plot.shapes {
            write(&mut out, shape, theme);
        }
        out.push_str("</g>\n");
        for (ix, note) in chart.notes.iter().enumerate() {
            let _ = writeln!(
                out,
                "<text x=\"{EDGE}\" y=\"{}\" font-size=\"11\" fill=\"{}\">{}</text>",
                height - foot - EDGE + 14. + ix as f32 * 16.,
                theme.muted,
                escape(note)
            );
        }
        out.push_str("</svg>\n");
        out
    }
}

fn write(out: &mut String, shape: &Shape, theme: &Theme) {
    let _ = match shape {
        Shape::Line {
            points,
            paint,
            width,
        } => writeln!(
            out,
            "<path d=\"{}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{width}\" \
             stroke-linejoin=\"round\" stroke-linecap=\"round\"/>",
            path(points),
            theme.color(*paint)
        ),
        Shape::Area {
            points,
            paint,
            opacity,
        } => writeln!(
            out,
            "<path d=\"{}Z\" fill=\"{}\" fill-opacity=\"{opacity}\"/>",
            path(points),
            theme.color(*paint)
        ),
        Shape::Bar {
            from,
            to,
            paint,
            round,
        } => {
            let radius = |yes: bool| match yes {
                true => 4_f32.min((to.x - from.x) / 2.).min(to.y - from.y),
                false => 0.,
            };
            let (top, bottom) = (radius(round.0), radius(round.1));
            writeln!(
                out,
                "<path d=\"M{:.1} {:.1}V{:.1}Q{:.1} {:.1} {:.1} {:.1}H{:.1}Q{:.1} {:.1} {:.1} \
                 {:.1}V{:.1}Q{:.1} {:.1} {:.1} {:.1}H{:.1}Q{:.1} {:.1} {:.1} {:.1}Z\" \
                 fill=\"{}\"/>",
                from.x,
                to.y - bottom,
                from.y + top,
                from.x,
                from.y,
                from.x + top,
                from.y,
                to.x - top,
                to.x,
                from.y,
                to.x,
                from.y + top,
                to.y - bottom,
                to.x,
                to.y,
                to.x - bottom,
                to.y,
                from.x + bottom,
                from.x,
                to.y,
                from.x,
                to.y - bottom,
                theme.color(*paint)
            )
        }
        Shape::Dot {
            center,
            radius,
            paint,
        } => writeln!(
            out,
            "<circle cx=\"{:.1}\" cy=\"{:.1}\" r=\"{radius}\" fill=\"{}\" stroke=\"{}\" \
             stroke-width=\"1\"/>",
            center.x,
            center.y,
            theme.color(*paint),
            theme.background
        ),
        Shape::Slice {
            center,
            radius,
            from,
            to,
            paint,
        } => {
            let color = theme.color(*paint);
            if to - from > std::f32::consts::TAU - 0.001 {
                writeln!(
                    out,
                    "<circle cx=\"{:.1}\" cy=\"{:.1}\" r=\"{radius:.1}\" fill=\"{color}\"/>",
                    center.x, center.y
                )
            } else {
                let point = |angle: &f32| {
                    (
                        center.x + radius * angle.sin(),
                        center.y - radius * angle.cos(),
                    )
                };
                let ((x1, y1), (x2, y2)) = (point(from), point(to));
                let large = u8::from(to - from > std::f32::consts::PI);
                writeln!(
                    out,
                    "<path d=\"M{:.1} {:.1}L{x1:.1} {y1:.1}A{radius:.1} {radius:.1} 0 {large} 1 \
                     {x2:.1} {y2:.1}Z\" fill=\"{color}\" stroke=\"{}\" stroke-width=\"2\"/>",
                    center.x, center.y, theme.background
                )
            }
        }
        Shape::Text {
            at,
            text,
            align,
            paint,
            size,
            bold,
        } => {
            let anchor = match align {
                Align::Left => "start",
                Align::Center => "middle",
                Align::Right => "end",
            };
            let weight = if *bold { " font-weight=\"600\"" } else { "" };
            writeln!(
                out,
                "<text x=\"{:.1}\" y=\"{:.1}\" dy=\"0.35em\" font-size=\"{size}\" \
                 text-anchor=\"{anchor}\"{weight} fill=\"{}\">{}</text>",
                at.x,
                at.y,
                theme.color(*paint),
                escape(text)
            )
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chart::{Axis, ChartKind, Series};

    #[test]
    fn writes_an_image() {
        let theme = Theme {
            background: "#ffffff".into(),
            text: "#111111".into(),
            muted: "#777777".into(),
            grid: "#eeeeee".into(),
            series: vec!["#257de0".into()],
        };
        for kind in ChartKind::ALL {
            let chart = Chart {
                kind,
                axis: Axis::Names(vec!["<a> & \"b\"".into(), "c\u{1}".into()]),
                series: vec![Series {
                    name: "s".into(),
                    color: 0,
                    points: vec![(0., Some(1.)), (1., Some(2.))],
                }],
                notes: vec!["Rows < 5".into()],
                ..Chart::default()
            };
            let svg = Plot::svg(&chart, "A & B", 640., 400., &theme);
            assert!(svg.contains("A &amp; B") && svg.contains("Rows &lt; 5"));
            assert!(
                svg.contains("&lt;a&gt;") && svg.contains("#257de0"),
                "{svg}"
            );
            assert!(!svg.contains("NaN") && !svg.contains('\u{1}'));
        }
    }
}
