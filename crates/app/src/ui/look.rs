//! Colors by what they are for, letters, and sizes. The toolkit's theme knows
//! some of these roles; the rest are here. Nothing else names a color.

use gpui_kit::{component::Theme, prelude::*, *};
use otterbase_core::Environment;

/// What the interface measures itself against, see `Theme::font_size`. With
/// it, the toolkit's small text is 13 pixels tall.
pub const BASE: f32 = 15.;

/// A length from the design, which grows with the interface.
pub const fn size(pixels: f32) -> Rems {
    rems(pixels / BASE)
}

/// Titles, tabs, buttons, and the heads of columns, always bold.
pub const TITLE_FONT: &str = "Nunito";
/// Everything one reads. All its figures are equally wide.
pub const TEXT_FONT: &str = "Nunito Sans";
/// SQL and types, unless the user picks another.
pub const CODE_FONT: &str = "JetBrains Mono";

/// The roles of the colors. Get them with `cx.look()`.
#[derive(Clone, Copy, Debug)]
pub struct Look {
    /// Fields, blocks of code, and the track of a [`super::segments`].
    pub field: Hsla,
    /// The window: title bar, sidebar, bars, heads of tables, notes, cards.
    pub window: Hsla,
    /// Where one works: the sheet, drawers, dialogs.
    pub sheet: Hsla,
    /// Buttons, menus, and what is under the mouse.
    pub raised: Hsla,
    /// What is chosen, such as a row.
    pub chosen: Hsla,
    /// Around fields and between areas.
    pub line: Hsla,
    /// Between rows, fainter.
    pub row_line: Hsla,
    pub text: Hsla,
    /// Text that matters less.
    pub quiet: Hsla,
    /// The main action, and what has the focus.
    pub accent: Hsla,
    pub on_accent: Hsla,
    /// Icons of what holds rows.
    pub rows: Hsla,
    /// Icons of code, such as functions.
    pub code: Hsla,
    /// Icons of keys and folders, and the dot of what isn't saved.
    pub key: Hsla,
    /// The names of keys on the keyboard.
    pub shortcut: Hsla,
    /// Errors, production, and what can't be undone.
    pub danger: Hsla,
    pub on_danger: Hsla,
    /// Warnings and staging.
    pub warning: Hsla,
    pub on_warning: Hsla,
    pub success: Hsla,
    pub info: Hsla,
    /// Cells that were changed, belong to a new row, or to one that goes.
    pub changed: Hsla,
    pub added: Hsla,
    pub removed: Hsla,
    /// Tags: background and text.
    pub development: (Hsla, Hsla),
    pub key_tag: (Hsla, Hsla),
    pub row_tag: (Hsla, Hsla),
    /// The waterline: the wave behind and the one in front.
    pub water: (Hsla, Hsla),
    pub staging_water: (Hsla, Hsla),
    pub production_water: (Hsla, Hsla),
}

impl Global for Look {}

pub trait ActiveLook {
    fn look(&self) -> &Look;
}

impl ActiveLook for App {
    fn look(&self) -> &Look {
        self.global()
    }
}

impl Look {
    /// The roles in any theme, made from the colors it has.
    pub fn of(theme: &Theme) -> Self {
        let over = |below: Hsla, color: Hsla, share: f32| below.blend(color.opacity(share));
        let (window, sheet) = (theme.sidebar, theme.background);
        let tag = |color: Hsla| (over(sheet, color, 0.16), theme.foreground);
        // Text lies on the wave in front, so that one stays close to the window.
        let water = |color: Hsla| (over(window, color, 0.38), over(window, color, 0.2));
        Self {
            field: match theme.is_dark() {
                true => over(sheet, black(), 0.25),
                false => over(sheet, white(), 0.6),
            },
            window,
            sheet,
            raised: theme.secondary,
            chosen: over(sheet, theme.primary, 0.2),
            line: theme.border,
            row_line: theme.table_row_border,
            text: theme.foreground,
            quiet: theme.muted_foreground,
            accent: theme.primary,
            on_accent: theme.primary_foreground,
            rows: theme.cyan,
            code: theme.blue,
            key: theme.yellow,
            shortcut: theme.foreground,
            danger: theme.red,
            on_danger: readable_on(theme.red),
            warning: theme.yellow,
            on_warning: readable_on(theme.yellow),
            success: theme.green,
            info: theme.blue,
            changed: over(sheet, theme.yellow, 0.22),
            added: over(sheet, theme.green, 0.2),
            removed: over(sheet, theme.red, 0.24),
            development: tag(theme.green),
            key_tag: tag(theme.yellow),
            row_tag: tag(theme.cyan),
            water: water(theme.cyan),
            staging_water: water(theme.yellow),
            production_water: water(theme.red),
        }
    }

    /// The water at the bottom of the window. Mistakes hurt more in some.
    pub fn water_of(&self, environment: Environment) -> (Hsla, Hsla) {
        match environment {
            Environment::Production => self.production_water,
            Environment::Staging => self.staging_water,
            _ => self.water,
        }
    }
}

/// Black or white, whichever can be read better on this color.
fn readable_on(color: Hsla) -> Hsla {
    match contrast(black(), color) > contrast(white(), color) {
        true => black(),
        false => white(),
    }
}

/// How well one color can be read on another, from 1 to 21. Small text needs
/// 4.5.
pub fn contrast(one: Hsla, other: Hsla) -> f32 {
    let luminance = |color: Hsla| {
        let color = Rgba::from(color);
        let part = |value: f32| match value <= 0.03928 {
            true => value / 12.92,
            false => ((value + 0.055) / 1.055).powf(2.4),
        };
        0.2126 * part(color.r) + 0.7152 * part(color.g) + 0.0722 * part(color.b)
    };
    let (one, other) = (luminance(one), luminance(other));
    (one.max(other) + 0.05) / (one.min(other) + 0.05)
}

/// Letters, by what they are for.
pub trait Letters: Styled + Sized {
    /// The font of titles, tabs, buttons, and the heads of columns.
    fn title_font(self) -> Self {
        self.font_family(TITLE_FONT).font_weight(FontWeight::BOLD)
    }

    /// The title of a page or a drawer.
    fn page_title(self) -> Self {
        self.title_font()
            .font_weight(FontWeight::EXTRA_BOLD)
            .text_size(size(20.))
            .line_height(relative(1.3))
    }

    /// The title of a part of a page.
    fn part_title(self) -> Self {
        self.title_font()
            .text_size(size(15.))
            .line_height(relative(1.3))
    }

    /// What one reads.
    fn body(self) -> Self {
        self.text_size(size(13.))
    }

    /// Notes below something, counts, and the like.
    fn small_text(self) -> Self {
        self.text_size(size(12.))
    }
}

impl<T: Styled> Letters for T {}

/// The fonts that come with the app. All are under the SIL Open Font License,
/// see `assets/fonts`.
pub fn load_fonts(cx: &App) -> Result<()> {
    macro_rules! font {
        ($file:literal) => {
            include_bytes!(concat!("../../../../assets/fonts/", $file)).as_slice()
        };
    }
    let fonts = [
        font!("nunito/Nunito-Bold.ttf"),
        font!("nunito/Nunito-ExtraBold.ttf"),
        font!("nunito-sans/NunitoSans-Regular.ttf"),
        font!("nunito-sans/NunitoSans-SemiBold.ttf"),
        font!("nunito-sans/NunitoSans-Italic.ttf"),
        font!("jetbrains-mono/JetBrainsMono-Regular.ttf"),
        font!("jetbrains-mono/JetBrainsMono-Bold.ttf"),
    ];
    cx.text_system()
        .add_fonts(fonts.map(std::borrow::Cow::Borrowed).into())
}
