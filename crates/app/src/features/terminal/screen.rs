//! Draws the screen of a terminal.

use std::ops::Range;

use alacritty_terminal::{
    term::{
        cell::{Cell as Character, Flags},
        color::Colors,
    },
    vte::ansi::{Color, CursorShape, NamedColor},
};
use gpui_kit::{component::ActiveTheme as _, prelude::*, *};

use crate::ui::ActiveLook as _;

use super::{
    colors,
    session::Extent,
    view::{Layout, TerminalView},
};

pub struct ScreenElement(pub Entity<TerminalView>);

/// Everything to draw, taken from the screen in one go.
pub struct Picture {
    hitbox: Hitbox,
    backgrounds: Vec<(Bounds<Pixels>, Hsla)>,
    texts: Vec<(Point<Pixels>, ShapedLine)>,
    cursor: Option<(Bounds<Pixels>, CursorShape)>,
    /// Drawn over everything else.
    composing: Option<(Point<Pixels>, ShapedLine)>,
    cell: Size<Pixels>,
}

/// How a character looks.
#[derive(Clone, PartialEq)]
struct Look {
    text: Hsla,
    background: Option<Hsla>,
    bold: bool,
    italic: bool,
    underline: Option<UnderlineStyle>,
    strikeout: bool,
}

fn look(cell: &Character, is_selected: bool, changed: &Colors, cx: &App) -> Look {
    let flags = cell.flags;
    let mut text = cell.fg;
    // As everywhere, bold text takes the bright version of the first colors.
    if flags.contains(Flags::BOLD)
        && let Color::Named(name) = text
    {
        text = Color::Named(name.to_bright());
    }
    let mut text = colors::resolve(text, changed, cx);
    if flags.contains(Flags::DIM) {
        text = text.opacity(0.65);
    }
    let is_plain = cell.bg == Color::Named(NamedColor::Background);
    let mut background = (!is_plain).then(|| colors::resolve(cell.bg, changed, cx));
    if flags.contains(Flags::INVERSE) {
        let under = background.unwrap_or(cx.look().field);
        background = Some(text);
        text = under;
    }
    if is_selected {
        background = Some(cx.theme().selection);
        if flags.contains(Flags::INVERSE) {
            text = cx.theme().foreground;
        }
    }
    if flags.contains(Flags::HIDDEN) {
        text = transparent_black();
    }
    let underline = flags
        .intersects(Flags::ALL_UNDERLINES)
        .then(|| UnderlineStyle {
            thickness: px(1.),
            color: cell
                .underline_color()
                .map(|color| colors::resolve(color, changed, cx)),
            wavy: flags.contains(Flags::UNDERCURL),
        });
    Look {
        text,
        background,
        bold: flags.contains(Flags::BOLD),
        italic: flags.contains(Flags::ITALIC),
        underline,
        strikeout: flags.contains(Flags::STRIKEOUT),
    }
}

impl Look {
    fn run(&self, len: usize, font: &Font) -> TextRun {
        TextRun {
            len,
            font: Font {
                weight: match self.bold {
                    true => FontWeight::BOLD,
                    false => font.weight,
                },
                style: match self.italic {
                    true => FontStyle::Italic,
                    false => font.style,
                },
                ..font.clone()
            },
            color: self.text,
            background_color: None,
            underline: self.underline,
            strikethrough: self.strikeout.then(|| StrikethroughStyle {
                thickness: px(1.),
                color: None,
            }),
        }
    }
}

/// Neighboring characters that can be drawn in one go.
#[derive(Default)]
struct Piece {
    line: usize,
    column: usize,
    width: usize,
    text: String,
    looks: Vec<(usize, Look)>,
}

impl Element for ScreenElement {
    type RequestLayoutState = ();
    type PrepaintState = Picture;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            size: Size::full(),
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Picture {
        let theme = cx.theme();
        let font_size = theme.mono_font_size;
        let font = Font {
            family: theme.mono_font_family.clone(),
            // One character is one cell, whatever comes next to it.
            features: FontFeatures::disable_ligatures(),
            ..window.text_style().font()
        };
        let font_id = window.text_system().resolve_font(&font);
        let width = window.text_system().ch_advance(font_id, font_size);
        let width = width.unwrap_or(font_size * 0.6);
        let cell = size(width, (font_size * 1.35).round());
        let layout = Layout { bounds, cell };
        let view = self.0.read(cx);
        view.scroll.layout.set(layout);
        let extent = Extent {
            columns: ((bounds.size.width / width) as usize).max(2),
            lines: ((bounds.size.height / cell.height) as usize).max(1),
            cell_width: width.as_f32().round() as u16,
            cell_height: cell.height.as_f32() as u16,
        };
        let (session, is_focused) = (view.session.clone(), view.focus.is_focused(window));
        let link = view.link.clone();
        let palette = colors::palette(cx);
        session.update(cx, |session, _| {
            session.set_extent(extent);
            session.set_palette(palette);
        });
        let place = |line: usize, column: usize| {
            bounds.origin + point(cell.width * column as f32, cell.height * line as f32)
        };

        let mut pieces: Vec<Piece> = Vec::new();
        let mut backgrounds: Vec<(usize, Range<usize>, Hsla)> = Vec::new();
        let mut cursor = None;
        let session = session.read(cx);
        {
            let screen = session.screen.lock();
            let content = screen.renderable_content();
            let offset = content.display_offset as i32;
            let mut shape = content.cursor.shape;
            if !is_focused && shape != CursorShape::Hidden {
                shape = CursorShape::HollowBlock;
            }
            if !session.is_running() {
                shape = CursorShape::Hidden;
            }
            for indexed in content.display_iter {
                let character = indexed.cell;
                let column = indexed.point.column.0;
                let Ok(line) = usize::try_from(indexed.point.line.0 + offset) else {
                    continue;
                };
                let is_wide = character.flags.contains(Flags::WIDE_CHAR);
                let width = if is_wide { 2 } else { 1 };
                let is_selected = content
                    .selection
                    .is_some_and(|selection| selection.contains(indexed.point));
                let mut look = look(character, is_selected, content.colors, cx);
                if let Some(color) = look.background.take() {
                    match backgrounds.last_mut() {
                        Some((last, columns, other))
                            if *last == line && columns.end == column && *other == color =>
                        {
                            columns.end = column + 1;
                        }
                        _ => backgrounds.push((line, column..column + 1, color)),
                    }
                }
                if link
                    .as_ref()
                    .is_some_and(|link| (link.start..=link.end).contains(&indexed.point))
                {
                    look.text = cx.theme().link;
                    look.underline = Some(UnderlineStyle {
                        thickness: px(1.),
                        ..UnderlineStyle::default()
                    });
                }
                if indexed.point == content.cursor.point && shape != CursorShape::Hidden {
                    let size = size(cell.width * width as f32, cell.height);
                    cursor = Some((Bounds::new(place(line, column), size), shape));
                    if shape == CursorShape::Block && character.c != ' ' {
                        look.text = cx.look().field;
                    }
                }
                if character
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                let is_blank = matches!(character.c, ' ' | '\t' | '\0')
                    && character.zerowidth().is_none()
                    && look.underline.is_none()
                    && !look.strikeout;
                let combining = character.zerowidth();
                let fits = pieces.last().is_some_and(|piece| {
                    piece.line == line && piece.column + piece.width == column
                });
                // A gap costs nothing, so most lines need no blanks at all.
                if is_blank && !fits {
                    continue;
                }
                let is_alone = is_wide || combining.is_some();
                if !fits || is_alone {
                    pieces.push(Piece {
                        line,
                        column,
                        ..Piece::default()
                    });
                }
                let Some(piece) = pieces.last_mut() else {
                    continue;
                };
                let before = piece.text.len();
                piece.text.push(if is_blank { ' ' } else { character.c });
                piece.text.extend(combining.into_iter().flatten());
                piece.width += width;
                let len = piece.text.len() - before;
                match piece.looks.last_mut() {
                    Some((length, last)) if *last == look => *length += len,
                    _ => piece.looks.push((len, look)),
                }
                if is_alone {
                    // The next one starts at its own place again.
                    pieces.push(Piece {
                        line,
                        column: column + width,
                        ..Piece::default()
                    });
                }
            }
        }
        let text_system = window.text_system().clone();
        let texts = pieces.into_iter().filter_map(|mut piece| {
            let len = piece.text.trim_end().len();
            // Underlined blanks can be seen.
            if piece
                .looks
                .last()
                .is_some_and(|(_, look)| look.underline.is_none())
            {
                let mut extra = piece.text.len() - len;
                piece.text.truncate(len);
                while extra > 0
                    && let Some((length, _)) = piece.looks.last_mut()
                {
                    let less = extra.min(*length);
                    *length -= less;
                    extra -= less;
                    if *length == 0 {
                        piece.looks.pop();
                    }
                }
            }
            if piece.text.is_empty() {
                return None;
            }
            let runs: Vec<_> = piece
                .looks
                .iter()
                .map(|(len, look)| look.run(*len, &font))
                .collect();
            let force = piece.text.chars().count() == piece.width;
            let force = force.then_some(cell.width);
            let line = text_system.shape_line(piece.text.into(), font_size, &runs, force);
            Some((place(piece.line, piece.column), line))
        });
        let texts = texts.collect();
        // What an input method composes stands over the text at the cursor.
        let composing = (!session.composing.is_empty()).then(|| {
            let run = TextRun {
                len: session.composing.len(),
                font: font.clone(),
                color: cx.theme().foreground,
                background_color: None,
                underline: Some(UnderlineStyle {
                    thickness: px(1.),
                    ..UnderlineStyle::default()
                }),
                strikethrough: None,
            };
            let text = session.composing.replace('\n', " ").into();
            let line = text_system.shape_line(text, font_size, &[run], None);
            let at = session.screen.lock().grid().cursor.point;
            (place(at.line.0.max(0) as usize, at.column.0), line)
        });
        Picture {
            hitbox: window.insert_hitbox(bounds, HitboxBehavior::Normal),
            backgrounds: backgrounds
                .into_iter()
                .map(|(line, columns, color)| {
                    let size = size(cell.width * columns.len() as f32, cell.height);
                    (Bounds::new(place(line, columns.start), size), color)
                })
                .collect(),
            texts,
            cursor,
            composing,
            cell,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        picture: &mut Picture,
        window: &mut Window,
        cx: &mut App,
    ) {
        let height = picture.cell.height;
        let mask = ContentMask { bounds };
        window.with_content_mask(Some(mask), |window| {
            for (bounds, color) in &picture.backgrounds {
                window.paint_quad(fill(*bounds, *color));
            }
            if let Some((bounds, shape)) = picture.cursor {
                let color = cx.theme().caret;
                match shape {
                    CursorShape::Block => window.paint_quad(fill(bounds, color)),
                    CursorShape::Beam => {
                        let size = size(px(2.), bounds.size.height);
                        window.paint_quad(fill(Bounds::new(bounds.origin, size), color));
                    }
                    CursorShape::Underline => {
                        let origin = bounds.bottom_left() - point(px(0.), px(2.));
                        let size = size(bounds.size.width, px(2.));
                        window.paint_quad(fill(Bounds::new(origin, size), color));
                    }
                    CursorShape::HollowBlock => {
                        window.paint_quad(outline(bounds, color, BorderStyle::Solid));
                    }
                    CursorShape::Hidden => {}
                }
            }
            for (origin, line) in &picture.texts {
                let _ = line.paint(*origin, height, TextAlign::Left, None, window, cx);
            }
            if let Some((origin, line)) = &picture.composing {
                let size = size(line.width, height);
                window.paint_quad(fill(Bounds::new(*origin, size), cx.look().field));
                let _ = line.paint(*origin, height, TextAlign::Left, None, window, cx);
            }
        });

        let view = &self.0;
        let (focus, has_link) = {
            let view = view.read(cx);
            (view.focus.clone(), view.link.is_some())
        };
        let style = match has_link {
            true => CursorStyle::PointingHand,
            false => CursorStyle::IBeam,
        };
        window.set_cursor_style(style, &picture.hitbox);
        let handler = ElementInputHandler::new(bounds, view.clone());
        window.handle_input(&focus, handler, cx);

        let hitbox = picture.hitbox.clone();
        window.on_mouse_event({
            let (view, hitbox) = (view.clone(), hitbox.clone());
            move |event: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble && hitbox.is_hovered(window) {
                    // Nobody else may take the focus away again.
                    window.prevent_default();
                    view.update(cx, |view, cx| view.on_mouse_down(event, window, cx));
                }
            }
        });
        window.on_mouse_event({
            let (view, hitbox) = (view.clone(), hitbox.clone());
            move |event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble {
                    let is_over = hitbox.is_hovered(window);
                    view.update(cx, |view, cx| view.on_mouse_move(event, is_over, cx));
                }
            }
        });
        window.on_mouse_event({
            let (view, hitbox) = (view.clone(), hitbox.clone());
            move |event: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble {
                    let is_over = hitbox.is_hovered(window);
                    view.update(cx, |view, cx| view.on_mouse_up(event, is_over, cx));
                }
            }
        });
        window.on_mouse_event({
            let view = view.clone();
            move |event: &ScrollEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble && hitbox.should_handle_scroll(window) {
                    cx.stop_propagation();
                    view.update(cx, |view, cx| view.on_wheel(event, cx));
                }
            }
        });
        window.on_key_event({
            let view = view.clone();
            move |event: &ModifiersChangedEvent, _, _, cx| {
                view.update(cx, |view, cx| view.find_link(event.modifiers, cx));
            }
        });
    }
}
