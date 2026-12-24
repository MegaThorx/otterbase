use std::fmt::Write as _;

use super::{
    CIRCLE, Card, Drawing, HEAD, MARK, MARK_SIZE, NAME_SIZE, PADDING, ROW, Rect, Sign, TEXT_SIZE,
    Table, Text,
};

/// The space around everything.
const MARGIN: f32 = 24.;

/// The colors of a picture, such as `#1c1f26`.
#[derive(Debug, Clone)]
pub struct Colors {
    pub background: String,
    pub card: String,
    pub head: String,
    pub border: String,
    pub text: String,
    pub muted: String,
    pub key: String,
    pub line: String,
    /// The lines of keys that the database doesn't know.
    pub virtual_line: String,
    /// The heads that somebody has given a color, by table.
    pub heads: Vec<Option<String>>,
}

/// The drawing as a file. One pixel is 1/96 of an inch, so that it is printed
/// with letters of nine points.
pub fn svg(drawing: &Drawing, title: &str, colors: &Colors) -> String {
    let all = drawing
        .bounds()
        .unwrap_or(Rect::new(0., 0., 100., 100.))
        .grown(MARGIN);
    let mut out = String::new();
    let _ = writeln!(
        out,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{0}" height="{1}" viewBox="{2} {3} {0} {1}" font-family="system-ui, 'Noto Sans', 'Segoe UI', 'Helvetica Neue', Arial, sans-serif">"#,
        number(all.width),
        number(all.height),
        number(all.x),
        number(all.y),
    );
    let _ = writeln!(out, "<title>{}</title>", escape(title));
    let _ = writeln!(
        out,
        r#"<rect x="{}" y="{}" width="{}" height="{}" fill="{}"/>"#,
        number(all.x),
        number(all.y),
        number(all.width),
        number(all.height),
        colors.background,
    );
    for is_virtual in [false, true] {
        let mut path = String::new();
        let mut signs = String::new();
        let mut circles = String::new();
        let links = drawing.graph.links.iter().zip(&drawing.ways);
        for (link, way) in links.filter(|(link, _)| link.is_virtual == is_virtual) {
            for (ix, at) in way.iter().enumerate() {
                let word = if ix == 0 { 'M' } else { 'L' };
                let _ = write!(path, "{word}{} {}", number(at.x), number(at.y));
            }
            for sign in Sign::both(link, way) {
                for (a, b) in sign.strokes.into_iter().flatten() {
                    let _ = write!(
                        signs,
                        "M{} {}L{} {}",
                        number(a.x),
                        number(a.y),
                        number(b.x),
                        number(b.y)
                    );
                }
                if let Some(at) = sign.circle {
                    let _ = writeln!(
                        circles,
                        r#"<circle cx="{}" cy="{}" r="{CIRCLE}"/>"#,
                        number(at.x),
                        number(at.y)
                    );
                }
            }
        }
        if path.is_empty() {
            continue;
        }
        let (color, dashes) = match is_virtual {
            true => (&colors.virtual_line, r#" stroke-dasharray="6 4""#),
            false => (&colors.line, ""),
        };
        let _ = writeln!(
            out,
            r#"<g fill="none" stroke="{color}" stroke-width="1.3"><path d="{path}"{dashes}/><path d="{signs}"/><g fill="{}">"#,
            colors.background
        );
        out.push_str(&circles);
        out.push_str("</g></g>\n");
    }
    let tables = drawing.graph.tables.iter().zip(&drawing.cards).enumerate();
    for (ix, (table, card)) in tables {
        let head = colors.heads.get(ix).and_then(Option::as_ref);
        write_card(&mut out, table, card, head.unwrap_or(&colors.head), colors);
    }
    out.push_str("</svg>\n");
    out
}

fn write_card(out: &mut String, table: &Table, card: &Card, head: &str, colors: &Colors) {
    let rect = card.rect;
    let _ = writeln!(
        out,
        r#"<rect x="{0}" y="{1}" width="{2}" height="{3}" rx="6" fill="{4}"/>"#,
        number(rect.x),
        number(rect.y),
        number(rect.width),
        number(rect.height),
        colors.card,
    );
    // The head is round only at the top, unless there is nothing below.
    let (x, y, width) = (number(rect.x), number(rect.y), rect.width);
    match card.rows.is_empty() {
        true => {
            let _ = writeln!(
                out,
                r#"<rect x="{x}" y="{y}" width="{}" height="{HEAD}" rx="6" fill="{head}"/>"#,
                number(width)
            );
        }
        false => {
            let _ = writeln!(
                out,
                r#"<path d="M{x} {bottom}V{0}a6 6 0 0 1 6 -6h{1}a6 6 0 0 1 6 6V{bottom}z" fill="{head}"/>"#,
                number(rect.y + 6.),
                number(width - 12.),
                bottom = number(rect.y + HEAD),
            );
        }
    }
    let _ = writeln!(
        out,
        r#"<rect x="{x}" y="{y}" width="{}" height="{}" rx="6" fill="none" stroke="{}"/>"#,
        number(width),
        number(rect.height),
        colors.border,
    );
    let mut text = |text: &Text, x: f32, middle: f32, size: f32, color: &str, more: &str| {
        // Fonts differ, so the width is given: nothing sticks out of its box.
        let _ = writeln!(
            out,
            r#"<text x="{}" y="{}" font-size="{size}" fill="{color}" textLength="{}" lengthAdjust="spacingAndGlyphs"{more}>{}</text>"#,
            number(x),
            number(middle + size * 0.35),
            number(text.width.max(1.)),
            escape(&text.text),
        );
    };
    text(
        &card.name,
        rect.x + PADDING,
        rect.y + HEAD / 2.,
        NAME_SIZE,
        &colors.text,
        r#" font-weight="600""#,
    );
    for (ix, row) in card.rows.iter().enumerate() {
        let middle = rect.y + HEAD + ROW * (ix as f32 + 0.5);
        let column = &table.columns[row.column];
        let mark = match (column.is_primary, column.is_reference) {
            (true, _) => Some(("PK", colors.key.as_str())),
            (false, true) => Some(("FK", colors.muted.as_str())),
            _ => None,
        };
        if let Some((mark, color)) = mark {
            let mark = Text {
                text: mark.into(),
                width: 11.,
            };
            text(
                &mark,
                rect.x + 7.,
                middle,
                MARK_SIZE,
                color,
                r#" font-weight="600""#,
            );
        }
        let color = if column.nullable {
            &colors.muted
        } else {
            &colors.text
        };
        text(&row.name, rect.x + MARK, middle, TEXT_SIZE, color, "");
        if !row.type_name.text.is_empty() {
            let x = rect.right() - PADDING - row.type_name.width;
            text(&row.type_name, x, middle, TEXT_SIZE, &colors.muted, "");
        }
    }
}

/// As short as it can be.
fn number(number: f32) -> String {
    let text = format!("{number:.1}");
    text.strip_suffix(".0").map(str::to_owned).unwrap_or(text)
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for letter in text.chars() {
        match letter {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            // These aren't allowed in a file at all.
            letter if letter.is_control() => out.push(' '),
            letter => out.push(letter),
        }
    }
    out
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::{Contents, Detail, Graph, Letters, Spots, graph::tests::catalog};
    use super::*;

    pub fn colors() -> Colors {
        let color = |text: &str| text.to_owned();
        Colors {
            background: color("#ffffff"),
            card: color("#fafafa"),
            head: color("#eeeeee"),
            border: color("#cccccc"),
            text: color("#111111"),
            muted: color("#777777"),
            key: color("#cc8800"),
            line: color("#888888"),
            virtual_line: color("#5533ff"),
            heads: vec![Some(color("#ffdddd"))],
        }
    }

    pub fn drawing() -> Drawing {
        let mut catalog = catalog(&[("a<b", &["id"]), ("orders", &["id", "a? > a<b", "b > a<b"])]);
        let mut schema = (*catalog.schemas[0]).clone();
        schema.relations[1].foreign_keys[1].is_virtual = true;
        catalog.schemas[0] = schema.into();
        let graph = Graph::read(&catalog, &Contents::schema("s"));
        Drawing::new(graph, Detail::Columns, &Letters::default(), &Spots::new())
    }

    #[test]
    fn writes_all_of_it() {
        let text = svg(&drawing(), "Shop & more", &colors());
        assert!(text.contains("<title>Shop &amp; more</title>"));
        assert!(text.contains("a&lt;b</text>") && !text.contains("a<b"));
        assert!(text.contains("#ffdddd") && text.contains("stroke-dasharray"));
        assert_eq!(text.matches(">PK</text>").count(), 2);
        assert_eq!(text.matches(">FK</text>").count(), 2);
    }
}
