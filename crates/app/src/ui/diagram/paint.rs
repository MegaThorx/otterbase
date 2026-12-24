//! Paints the part of a diagram that is on the screen. Everything that is
//! outside costs nothing, and small tables are painted with less in them.

use std::collections::BTreeSet;

use gpui_kit::{component::ActiveTheme as _, *};
use otterbase_core::diagram::{
    self, CIRCLE, Camera, Card, Drawing, HEAD, MARK, MARK_SIZE, NAME_SIZE, PADDING, ROW, Rect,
    Sign, TEXT_SIZE, Table,
};

use crate::ui::series_color;

/// Smaller letters can't be read.
const READABLE: f32 = 5.;

/// What stands out.
#[derive(Clone, Default)]
pub struct Marks {
    pub selected: BTreeSet<usize>,
    pub link: Option<usize>,
    pub hover: Option<usize>,
    /// A column under the pointer, with its table.
    pub column: Option<(usize, usize)>,
    pub hover_link: Option<usize>,
    /// Tables that have the name that is looked for.
    pub found: BTreeSet<usize>,
    /// A new relation on its way, from a column to the pointer.
    pub draft: Option<(diagram::Point, diagram::Point)>,
    /// Around tables that are being selected.
    pub frame: Option<Rect>,
    /// The series of the color of each table.
    pub colors: Vec<Option<usize>>,
}

struct Brush {
    camera: Camera,
    middle: Point<Pixels>,
}

impl Brush {
    /// Whole pixels, so that edges are sharp and nothing wobbles.
    fn at(&self, point: diagram::Point) -> Point<Pixels> {
        let at = self.camera.to_screen(point);
        let whole = |place: f32, middle: Pixels| px((place + f32::from(middle)).round());
        gpui_kit::point(whole(at.x, self.middle.x), whole(at.y, self.middle.y))
    }

    fn bounds(&self, rect: Rect) -> Bounds<Pixels> {
        let end = diagram::Point::new(rect.right(), rect.bottom());
        Bounds::from_corners(self.at(diagram::Point::new(rect.x, rect.y)), self.at(end))
    }
}

/// The color of the head of a table.
pub fn head_color(series: Option<usize>, cx: &App) -> Hsla {
    let theme = cx.theme();
    let own = theme.background.blend(theme.foreground.opacity(0.09));
    match series {
        Some(series) => own.blend(series_color(series, cx).opacity(0.42)),
        None => own,
    }
}

pub fn card_color(cx: &App) -> Hsla {
    let theme = cx.theme();
    theme.background.blend(theme.foreground.opacity(0.025))
}

pub fn border_color(cx: &App) -> Hsla {
    let theme = cx.theme();
    theme.background.blend(theme.foreground.opacity(0.24))
}

pub fn line_color(cx: &App) -> Hsla {
    let theme = cx.theme();
    theme.background.blend(theme.foreground.opacity(0.42))
}

/// Of relations that the database doesn't know.
pub fn virtual_color(cx: &App) -> Hsla {
    cx.theme().magenta
}

pub fn paint(
    drawing: &Drawing,
    camera: Camera,
    marks: &Marks,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let screen = diagram::Size {
        width: bounds.size.width.into(),
        height: bounds.size.height.into(),
    };
    let seen = camera.seen(screen);
    let brush = Brush {
        camera,
        middle: bounds.center(),
    };
    let is_marked = |ix: usize| {
        let link = &drawing.graph.links[ix];
        marks.link == Some(ix)
            || marks.hover_link == Some(ix)
            || (marks.link.is_none()
                && (marks.selected.contains(&link.from) || marks.selected.contains(&link.to)))
    };
    let is_quiet = marks.link.is_some() || !marks.selected.is_empty();
    let near = seen.grown(20. / camera.scale);
    let ways = drawing.ways.iter().enumerate();
    let shown = ways.filter(|(_, way)| {
        let around = Rect::around(way.iter().map(|at| Rect::new(at.x, at.y, 0.1, 0.1)));
        around.is_some_and(|around| around.overlaps(&near))
    });
    // What stands out lies on top of the others.
    let (marked, others): (Vec<_>, Vec<_>) = shown.map(|(ix, _)| ix).partition(|ix| is_marked(*ix));
    let theme = cx.theme();
    let opacity = if is_quiet { 0.45 } else { 1. };
    let of = |links: Vec<usize>, is_virtual: bool| -> Vec<usize> {
        let links = links.into_iter();
        links
            .filter(|ix| drawing.graph.links[*ix].is_virtual == is_virtual)
            .collect()
    };
    let groups = [
        (
            of(others.clone(), false),
            line_color(cx).opacity(opacity),
            1.,
        ),
        (of(others, true), virtual_color(cx).opacity(opacity), 1.),
        (of(marked.clone(), false), theme.primary, 2.),
        (of(marked, true), virtual_color(cx), 2.),
    ];
    let background = theme.background;
    for (ix, (links, color, width)) in groups.into_iter().enumerate() {
        let look = LineLook {
            color,
            width,
            is_dashed: ix % 2 == 1,
            background,
        };
        paint_links(drawing, &links, &brush, &look, near, window);
    }
    let neighbors: BTreeSet<usize> = marks
        .selected
        .iter()
        .flat_map(|table| drawing.links_of(*table))
        .chain(marks.link)
        .flat_map(|ix| [drawing.graph.links[ix].from, drawing.graph.links[ix].to])
        .collect();
    let mut texts = Texts::new(window);
    // What is moved lies on top, as one could lose it otherwise.
    let cards = drawing.cards.iter().enumerate();
    let (top, below): (Vec<_>, Vec<_>) = cards
        .filter(|(_, card)| card.rect.overlaps(&near))
        .partition(|(ix, _)| marks.selected.contains(ix));
    for (ix, card) in below.into_iter().chain(top) {
        let look = CardLook {
            is_selected: marks.selected.contains(&ix),
            is_near: neighbors.contains(&ix),
            is_found: marks.found.contains(&ix),
            is_hovered: marks.hover == Some(ix),
            column: marks.column.filter(|(table, _)| *table == ix).map(|c| c.1),
            color: marks.colors.get(ix).copied().flatten(),
            linked: marks
                .link
                .map(|link| &drawing.graph.links[link])
                .map_or_else(Vec::new, |link| {
                    let own = |table: usize, columns: &[String]| match table == ix {
                        true => columns.to_vec(),
                        false => Vec::new(),
                    };
                    let mut linked = own(link.from, &link.columns);
                    linked.extend(own(link.to, &link.referenced_columns));
                    linked
                }),
        };
        let table = &drawing.graph.tables[ix];
        paint_card(table, card, &look, &brush, near, &mut texts, window, cx);
    }
    let primary = cx.theme().primary;
    if let Some((from, to)) = marks.draft {
        let (from, to) = (brush.at(from), brush.at(to));
        let mut path = PathBuilder::stroke(px(2.));
        path.move_to(from);
        path.line_to(to);
        if let Ok(path) = path.build() {
            window.paint_path(path, virtual_color(cx));
        }
        dot(to, 4., virtual_color(cx), window);
    }
    if let Some(frame) = marks.frame {
        window.paint_quad(quad(
            brush.bounds(frame),
            px(0.),
            primary.opacity(0.1),
            px(1.),
            primary,
            BorderStyle::Solid,
        ));
    }
}

struct LineLook {
    color: Hsla,
    width: f32,
    is_dashed: bool,
    background: Hsla,
}

fn paint_links(
    drawing: &Drawing,
    links: &[usize],
    brush: &Brush,
    look: &LineLook,
    seen: Rect,
    window: &mut Window,
) {
    if links.is_empty() {
        return;
    }
    let scale = brush.camera.scale;
    let width = (look.width * scale.max(0.7)).clamp(1., 3.);
    let has_signs = scale > 0.3;
    let mut signs = PathBuilder::stroke(px(width));
    let mut has_strokes = false;
    let mut circles = Vec::new();
    for ix in links {
        let way = &drawing.ways[*ix];
        for pair in way.windows(2) {
            // Only what is on the screen, or a long dashed line has thousands
            // of parts.
            let part = Rect::between(pair[0], pair[1]);
            let (left, right) = (part.x.max(seen.x), part.right().min(seen.right()));
            let (top, bottom) = (part.y.max(seen.y), part.bottom().min(seen.bottom()));
            if left > right || top > bottom {
                continue;
            }
            let from = brush.at(diagram::Point::new(left, top));
            let to = brush.at(diagram::Point::new(right, bottom));
            paint_straight(from, to, width, look, window);
        }
        if !has_signs {
            continue;
        }
        for sign in Sign::both(&drawing.graph.links[*ix], way) {
            let is_seen = |at: diagram::Point| seen.has(at);
            for (from, to) in sign.strokes.into_iter().flatten() {
                if is_seen(from) {
                    signs.move_to(brush.at(from));
                    signs.line_to(brush.at(to));
                    has_strokes = true;
                }
            }
            circles.extend(sign.circle.filter(|at| is_seen(*at)));
        }
    }
    if has_strokes && let Ok(path) = signs.build() {
        window.paint_path(path, look.color);
    }
    for circle in circles {
        let radius = CIRCLE * scale;
        let corner = brush.at(circle) - point(px(radius), px(radius));
        let bounds = Bounds::new(corner, size(px(radius * 2.), px(radius * 2.)));
        let border = px(width.min(radius));
        let ring = quad(
            bounds,
            px(radius),
            look.background,
            border,
            look.color,
            BorderStyle::Solid,
        );
        window.paint_quad(ring);
    }
}

/// Rectangles are sharper and much cheaper than paths.
fn paint_straight(
    from: Point<Pixels>,
    to: Point<Pixels>,
    width: f32,
    look: &LineLook,
    window: &mut Window,
) {
    let half = px((width / 2.).floor());
    let is_flat = from.y == to.y;
    let length = f32::from(if is_flat {
        to.x - from.x
    } else {
        to.y - from.y
    });
    let mut line = |start: f32, length: f32| {
        let (corner, size) = match is_flat {
            true => (
                point(from.x + px(start), from.y - half),
                size(px(length), px(width)),
            ),
            false => (
                point(from.x - half, from.y + px(start)),
                size(px(width), px(length)),
            ),
        };
        window.paint_quad(fill(Bounds::new(corner, size), look.color));
    };
    if !look.is_dashed {
        // Up to the outer edge of the corner.
        return line(-f32::from(half), length + width);
    }
    let mut start = 0.;
    while start < length {
        line(start, (length - start).min(6.));
        start += 10.;
    }
}

fn dot(at: Point<Pixels>, radius: f32, color: Hsla, window: &mut Window) {
    let corner = at - point(px(radius), px(radius));
    let bounds = Bounds::new(corner, size(px(radius * 2.), px(radius * 2.)));
    window.paint_quad(fill(bounds, color).corner_radii(px(radius)));
}

struct CardLook {
    is_selected: bool,
    is_near: bool,
    is_found: bool,
    is_hovered: bool,
    column: Option<usize>,
    color: Option<usize>,
    /// The columns of the relation that is selected.
    linked: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
fn paint_card(
    table: &Table,
    card: &Card,
    look: &CardLook,
    brush: &Brush,
    seen: Rect,
    texts: &mut Texts,
    window: &mut Window,
    cx: &mut App,
) {
    let scale = brush.camera.scale;
    let bounds = brush.bounds(card.rect);
    let theme = cx.theme();
    let (text, muted, key) = (theme.foreground, theme.muted_foreground, theme.yellow);
    let hover = theme.foreground.opacity(0.07);
    let port = virtual_color(cx);
    let (border, width) = match look {
        _ if look.is_selected => (theme.primary, 2.),
        _ if look.is_found => (theme.yellow, 2.),
        _ if look.is_near => (theme.primary.opacity(0.65), 1.),
        _ if look.is_hovered => (theme.muted_foreground, 1.),
        _ => (border_color(cx), 1.),
    };
    let head = head_color(look.color, cx);
    let marked = theme.primary.opacity(0.18);
    let radius = px((6. * scale).min(8.));
    let is_plain = card.rows.is_empty();
    let body = if is_plain { head } else { card_color(cx) };
    window.paint_quad(quad(
        bounds,
        radius,
        body,
        px(width),
        border,
        BorderStyle::Solid,
    ));
    if !is_plain {
        let line = px(width);
        let corner = bounds.origin + point(line, line);
        let across = bounds.size.width - line * 2.;
        let down = px((HEAD * scale).round()) - line;
        let inner = (radius - line).max(px(0.));
        window.paint_quad(
            fill(Bounds::new(corner, size(across, down)), head).corner_radii(Corners {
                top_left: inner,
                top_right: inner,
                bottom_left: px(0.),
                bottom_right: px(0.),
            }),
        );
    }
    let left = f32::from(bounds.origin.x);
    let top = f32::from(bounds.origin.y);
    if TEXT_SIZE * scale < READABLE {
        // The name gets as large as fits, as nothing else can be read.
        let fits = f32::from(bounds.size.width) * 0.9 / card.name.width.max(1.) * NAME_SIZE;
        let size = fits.min(11.).min(f32::from(bounds.size.height) * 0.8);
        if size >= READABLE {
            let middle = match is_plain {
                true => f32::from(bounds.size.height) / 2.,
                false => (HEAD * scale / 2.).max(size * 0.7),
            };
            let x = left + 0.05 * f32::from(bounds.size.width);
            texts.paint(
                &card.name.text,
                x,
                top + middle,
                size,
                true,
                text,
                window,
                cx,
            );
        }
        return;
    }
    let middle = top + HEAD / 2. * scale;
    let x = left + PADDING * scale;
    let name_size = NAME_SIZE * scale;
    texts.paint(
        &card.name.text,
        x,
        middle,
        name_size,
        true,
        text,
        window,
        cx,
    );
    // Long tables stick out of the screen.
    let rows = card.rows.len() as f32;
    let first = ((seen.y - card.rect.y - HEAD) / ROW)
        .floor()
        .clamp(0., rows) as usize;
    let last = ((seen.bottom() - card.rect.y - HEAD) / ROW)
        .ceil()
        .clamp(0., rows) as usize;
    let size = TEXT_SIZE * scale;
    for (ix, row) in card.rows.iter().enumerate().take(last).skip(first) {
        let Some(column) = table.columns.get(row.column) else {
            continue;
        };
        let middle = top + (HEAD + ROW * (ix as f32 + 0.5)) * scale;
        let is_linked = look.linked.contains(&column.name);
        if is_linked || look.column == Some(row.column) {
            let corner = point(
                bounds.origin.x + px(width),
                px((middle - ROW / 2. * scale).round()),
            );
            let size = gpui_kit::size(
                bounds.size.width - px(width * 2.),
                px((ROW * scale).round()),
            );
            let color = if is_linked { marked } else { hover };
            window.paint_quad(fill(Bounds::new(corner, size), color));
        }
        let mark = match (column.is_primary, column.is_reference) {
            (true, _) => Some(("PK", key)),
            (false, true) => Some(("FK", muted)),
            _ => None,
        };
        if let Some((mark, color)) = mark
            && MARK_SIZE * scale >= READABLE
        {
            let x = left + 7. * scale;
            texts.paint(mark, x, middle, MARK_SIZE * scale, true, color, window, cx);
        }
        let color = if column.nullable { muted } else { text };
        let x = left + MARK * scale;
        texts.paint(&row.name.text, x, middle, size, false, color, window, cx);
        let right = f32::from(bounds.right()) - PADDING * scale;
        texts.paint_left_of(&row.type_name.text, right, middle, size, muted, window, cx);
        if look.column == Some(row.column) {
            // Where a new relation starts.
            for x in [bounds.left(), bounds.right()] {
                dot(point(x, px(middle)), 4., port, window);
            }
        }
    }
}

/// Texts of one line in the font of the window.
struct Texts {
    normal: Font,
    bold: Font,
}

impl Texts {
    fn new(window: &Window) -> Self {
        let normal = window.text_style().font();
        let mut bold = normal.clone();
        bold.weight = FontWeight::SEMIBOLD;
        Self { normal, bold }
    }

    fn shape(
        &self,
        text: &str,
        size: f32,
        is_bold: bool,
        color: Hsla,
        window: &Window,
    ) -> ShapedLine {
        let font = if is_bold { &self.bold } else { &self.normal };
        let text = SharedString::from(text.replace(['\n', '\r'], " "));
        let run = TextRun {
            len: text.len(),
            font: font.clone(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        // While zooming, most sizes are used again in the next frame.
        let size = px((size * 4.).round() / 4.);
        window.text_system().shape_line(text, size, &[run], None)
    }

    #[allow(clippy::too_many_arguments)]
    fn paint(
        &self,
        text: &str,
        x: f32,
        middle: f32,
        size: f32,
        is_bold: bool,
        color: Hsla,
        window: &mut Window,
        cx: &mut App,
    ) {
        let line = self.shape(text, size, is_bold, color, window);
        let height = px((size * 1.4).round());
        let corner = point(px(x), px(middle.round()) - height / 2.);
        let _ = line.paint(corner, height, TextAlign::Left, None, window, cx);
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_left_of(
        &self,
        text: &str,
        right: f32,
        middle: f32,
        size: f32,
        color: Hsla,
        window: &mut Window,
        cx: &mut App,
    ) {
        if text.is_empty() {
            return;
        }
        let line = self.shape(text, size, false, color, window);
        let height = px((size * 1.4).round());
        let corner = point(px(right) - line.width(), px(middle.round()) - height / 2.);
        let _ = line.paint(corner, height, TextAlign::Left, None, window, cx);
    }
}

/// All tables and the part that is on the screen, small.
pub fn paint_map(
    drawing: &Drawing,
    camera: Camera,
    screen: diagram::Size,
    marks: &Marks,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &App,
) {
    let small = diagram::Size {
        width: bounds.size.width.into(),
        height: bounds.size.height.into(),
    };
    let Some(all) = drawing.bounds() else {
        return;
    };
    let brush = Brush {
        camera: map_camera(all, small),
        middle: bounds.center(),
    };
    let theme = cx.theme();
    for (ix, card) in drawing.cards.iter().enumerate() {
        let mut rect = brush.bounds(card.rect);
        rect.size.width = rect.size.width.max(px(2.));
        rect.size.height = rect.size.height.max(px(1.));
        let color = match marks.colors.get(ix).copied().flatten() {
            _ if marks.selected.contains(&ix) => theme.primary,
            _ if marks.found.contains(&ix) => theme.yellow,
            Some(series) => series_color(series, cx),
            None => theme.muted_foreground.opacity(0.6),
        };
        window.paint_quad(fill(rect, color));
    }
    let seen = brush.bounds(camera.seen(screen)).intersect(&bounds);
    window.paint_quad(quad(
        seen,
        px(2.),
        theme.primary.opacity(0.1),
        px(1.),
        theme.primary,
        BorderStyle::Solid,
    ));
}

pub fn map_camera(all: Rect, small: diagram::Size) -> Camera {
    let across = (small.width - 12.) / all.width.max(1.);
    let down = (small.height - 12.) / all.height.max(1.);
    Camera {
        center: all.middle(),
        scale: across.min(down),
    }
}
