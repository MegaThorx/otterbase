//! What the dialogs are made of.

use std::path::{Path, PathBuf};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, IndexPath, Sizable as _,
        checkbox::Checkbox,
        h_flex,
        input::{InputEvent, InputState},
        list::{ListDelegate, ListItem, ListState},
        scroll::ScrollableElement as _,
        spinner::Spinner,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::transfer::{Control, JobError, Running};

use crate::{
    state::notices,
    ui::{self, ActiveLook as _, Letters as _, size},
};

const LABEL_WIDTH: f32 = 112.;
pub const ROW_HEIGHT: Pixels = px(32.);
/// How long to wait for the next key before looking at what was typed.
pub const PAUSE: std::time::Duration = std::time::Duration::from_millis(250);

pub fn row(label: impl Into<SharedString>, field: impl IntoElement) -> Div {
    h_flex()
        .gap(size(12.))
        .items_center()
        .child(
            div()
                .w(size(LABEL_WIDTH))
                .flex_shrink_0()
                .body()
                .child(label.into()),
        )
        .child(div().flex_1().min_w_0().child(field))
}

pub fn input(label: &'static str, state: &Entity<InputState>) -> Div {
    let state = state.clone();
    row(label, Field { label, state })
}

/// Finds its color by itself, so that [`input`] can be called without `cx`.
#[derive(IntoElement)]
struct Field {
    label: &'static str,
    state: Entity<InputState>,
}

impl RenderOnce for Field {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        ui::field(&self.state, cx).aria_label(self.label)
    }
}

/// In line with the fields.
pub fn indented(content: impl IntoElement) -> Div {
    div().pl(size(LABEL_WIDTH + 12.)).child(content)
}

/// Text below a field, in line with it.
pub fn hint(text: impl Into<SharedString>, cx: &App) -> Div {
    indented(note(text, cx))
}

pub fn note(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .small_text()
        .line_height(relative(1.45))
        .text_color(cx.look().quiet)
        .child(text.into())
}

pub fn heading(text: impl Into<SharedString>) -> Div {
    div()
        .title_font()
        .text_size(size(14.))
        .line_height(relative(1.4))
        .child(text.into())
}

/// As tall as the content of a drawer can be in this window without having to
/// scroll as a whole.
pub fn content_height(window: &Window) -> Pixels {
    // Its title, its buttons, and what is around them.
    let around = size(142.).to_pixels(window.rem_size()) + px(34.);
    (ui::room(window).height - around).max(px(280.))
}

/// The options of a drawer on the left, and what they are about on the right.
/// Both scroll by themselves, so what is wrong can always be seen below.
pub fn two_columns(
    width: f32,
    left: Div,
    right: Div,
    error: Option<SharedString>,
    window: &Window,
    cx: &App,
) -> Div {
    v_flex()
        .h(content_height(window))
        .gap(size(8.))
        .child(
            h_flex()
                .flex_1()
                .min_h_0()
                .items_stretch()
                .gap(size(28.))
                .child(
                    left.id("options")
                        .w(size(width))
                        .flex_shrink_0()
                        // Room for the line around the field with the focus.
                        .p(px(5.))
                        .m(px(-5.))
                        .gap(size(10.))
                        .overflow_y_scroll(),
                )
                .child(
                    right
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .pt(px(5.))
                        .mt(px(-5.))
                        .gap(size(8.)),
                ),
        )
        .children(error.map(|error| problem(Some(error), cx).flex_shrink_0()))
}

/// Holds a list or a table within a drawer.
pub fn sheet(cx: &App) -> Div {
    v_flex()
        .rounded(size(14.))
        .bg(cx.look().window)
        .overflow_hidden()
}

/// Stands where something appears later.
pub fn empty(text: impl Into<SharedString>, is_busy: bool, cx: &App) -> Div {
    sheet(cx)
        .size_full()
        .p(size(24.))
        .items_center()
        .justify_center()
        .child(match is_busy {
            true => Spinner::new().into_any_element(),
            false => note(text, cx).text_center().into_any_element(),
        })
}

/// What is wrong, below everything else. The place is always there, so that
/// nothing jumps.
pub fn problem(text: Option<SharedString>, cx: &App) -> Div {
    let color = cx.look().danger;
    h_flex()
        .min_h(size(22.))
        .items_start()
        .body()
        .children(text.map(|text| {
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .items_start()
                .child(
                    Icon::new(IconName::CircleX)
                        .small()
                        .mt_0p5()
                        .text_color(color),
                )
                .child(div().flex_1().min_w_0().child(text))
        }))
}

/// Without spaces at the ends. `None` if nothing is left.
pub fn text(input: &Entity<InputState>, cx: &App) -> Option<String> {
    let value = input.read(cx).value();
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

pub fn set(
    input: &Entity<InputState>,
    value: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
) {
    let value = value.into();
    input.update(cx, |input, cx| input.set_value(value, window, cx));
}

/// Work on another thread whose result a view waits for. Dropping the task
/// stops it.
pub async fn background<T: Send + 'static>(
    work: impl FnOnce(&Control) -> Result<T, JobError> + Send + 'static,
) -> Result<T, SharedString> {
    let running = Running::start(work);
    running.result().await.map_err(|error| error.message.into())
}

/// Text as it will be in the file.
pub fn text_view(id: &'static str, text: SharedString, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .id(id)
        .size_full()
        .overflow_scroll()
        .rounded(size(12.))
        .bg(cx.look().field)
        .p(size(12.))
        .font_family(theme.mono_font_family.clone())
        .small_text()
        .children(text.lines().map(|line| {
            let line = match line {
                "" => " ".into(),
                line => SharedString::from(shorten(line)),
            };
            div().whitespace_nowrap().child(line)
        }))
}

/// Lines can be as long as the values are.
fn shorten(line: &str) -> String {
    const MAX: usize = 600;
    match line.char_indices().nth(MAX) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.replace('\t', "    "),
    }
}

/// A value to look at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shown {
    Null,
    Value(SharedString),
    /// It can't be used.
    Wrong(SharedString),
}

impl Shown {
    fn text(&self) -> &str {
        match self {
            Self::Null => "NULL",
            Self::Value(text) | Self::Wrong(text) => text,
        }
    }

    /// `007` is more likely to be a name of something.
    fn is_number(&self) -> bool {
        let text = self.text().trim_start_matches('-');
        let is_padded = text.len() > 1 && text.starts_with('0') && !text.starts_with("0.");
        !is_padded && text.starts_with(|c: char| c.is_ascii_digit()) && text.parse::<f64>().is_ok()
    }
}

/// A few rows of values.
pub fn rows_view(
    id: &'static str,
    columns: &[SharedString],
    rows: &[Vec<Shown>],
    cx: &App,
) -> impl IntoElement {
    let look = *cx.look();
    let cells = |ix: usize| rows.iter().filter_map(move |row| row.get(ix));
    let widths: Vec<_> = columns
        .iter()
        .enumerate()
        .map(|(ix, name)| {
            let longest = cells(ix).map(|cell| cell.text().chars().take(40).count());
            let chars = longest.max().unwrap_or(4);
            let chars = chars.max(name.chars().count()).clamp(4, 34);
            chars as f32 * 7.6 + 24.
        })
        .collect();
    let whole = size(widths.iter().sum());
    let are_numbers: Vec<_> = (0..columns.len())
        .map(|ix| {
            let mut values = cells(ix).filter(|cell| **cell != Shown::Null).peekable();
            values.peek().is_some() && values.all(Shown::is_number)
        })
        .collect();
    let cell = |ix: usize| {
        div()
            .w(size(widths[ix]))
            .flex_shrink_0()
            .px(size(10.))
            .truncate()
            .when(are_numbers[ix], |cell| cell.text_right())
    };
    // As wide as its cells, or what is cut off couldn't be scrolled to.
    let line = || h_flex().h(size(30.)).flex_shrink_0().w(whole).min_w_full();
    let head = line()
        .title_font()
        .text_size(size(12.5))
        .text_color(look.quiet)
        .children(
            columns
                .iter()
                .enumerate()
                .map(|(ix, name)| cell(ix).child(name.clone())),
        );
    let body = rows.iter().map(|row| {
        let cells = row.iter().take(columns.len()).enumerate();
        let cells = cells.map(|(ix, value)| {
            let line = value.text().lines().next().unwrap_or_default().to_owned();
            let cell = cell(ix).child(SharedString::from(line));
            match value {
                Shown::Null => cell.text_color(look.quiet).italic(),
                Shown::Value(_) => cell,
                Shown::Wrong(_) => cell.text_color(look.danger),
            }
        });
        line()
            .border_t_1()
            .border_color(look.row_line)
            .children(cells)
    });
    sheet(cx).max_h_full().child(
        div().id(id).min_h_0().body().overflow_scrollbar().child(
            v_flex()
                .flex_shrink_0()
                .w(whole)
                .min_w_full()
                // The bar for scrolling lies there.
                .pb(size(8.))
                .child(head)
                .children(body),
        ),
    )
}

/// What a path is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    Open,
    Save,
    Folder,
}

/// A path to type, with the names that fit below it, and a button for the
/// system's own dialog.
pub struct PathField {
    label: &'static str,
    pick: Pick,
    input: Entity<InputState>,
    names: Entity<ListState<Names>>,
    settling: Task<()>,
}

pub enum PathEvent {
    /// Something was typed.
    Changed,
    /// The user stopped typing for a moment, or picked a file.
    Settled,
}

impl EventEmitter<PathEvent> for PathField {}

impl PathField {
    pub fn new(
        label: &'static str,
        pick: Pick,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        cx.subscribe(&input, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.emit(PathEvent::Changed);
                this.settling = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(PAUSE).await;
                    let _ = this.update(cx, |_, cx| cx.emit(PathEvent::Settled));
                });
            }
        })
        .detach();
        let names = Names {
            input: input.clone(),
            from: From::Files {
                only_folders: pick == Pick::Folder,
            },
            found: Vec::new(),
            selected: None,
        };
        Self {
            label,
            pick,
            names: cx.new(|cx| ListState::new(names, window, cx)),
            input,
            settling: Task::ready(()),
        }
    }

    pub fn input(&self) -> &Entity<InputState> {
        &self.input
    }

    /// Files and folders are chosen in the same field, depending on the
    /// format.
    pub fn set_pick(&mut self, pick: Pick, cx: &mut Context<Self>) {
        if self.pick != pick {
            self.pick = pick;
            self.names.update(cx, |names, _| {
                names.delegate_mut().from = From::Files {
                    only_folders: pick == Pick::Folder,
                };
            });
            cx.notify();
        }
    }

    pub fn pick(&self) -> Pick {
        self.pick
    }

    /// `None` if nothing was entered.
    pub fn path(&self, cx: &App) -> Option<PathBuf> {
        text(&self.input, cx).map(|text| expand(&text))
    }

    pub fn set_path(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        set(&self.input, path.display().to_string(), window, cx);
        // The name matters more than the start.
        self.input.update(cx, |input, cx| {
            let end = input.value().len();
            input.set_selected_range(end..end, cx);
        });
        cx.emit(PathEvent::Settled);
        cx.notify();
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.path(cx);
        let folder = current.as_deref().and_then(Path::parent);
        let folder = folder.map_or_else(home, Path::to_owned);
        let name = current.as_deref().and_then(Path::file_name);
        let name = name.map(|name| name.to_string_lossy().into_owned());
        let options = PathPromptOptions {
            files: self.pick != Pick::Folder,
            directories: self.pick == Pick::Folder,
            multiple: false,
            prompt: None,
        };
        let (paths, new) = match self.pick {
            Pick::Save => (None, Some(cx.prompt_for_new_path(&folder, name.as_deref()))),
            _ => (Some(cx.prompt_for_paths(options)), None),
        };
        cx.spawn_in(window, async move |this, cx| {
            let picked = match (paths, new) {
                (Some(paths), _) => match paths.await {
                    Ok(Ok(paths)) => Ok(paths.and_then(|paths| paths.into_iter().next())),
                    Ok(Err(error)) => Err(error),
                    Err(_) => return,
                },
                (_, Some(new)) => match new.await {
                    Ok(path) => path,
                    Err(_) => return,
                },
                _ => return,
            };
            let _ = this.update_in(cx, |this, window, cx| match picked {
                Ok(Some(path)) => this.set_path(&path, window, cx),
                Ok(None) => {}
                Err(_) => notices::error(
                    "Your system has no dialog for files",
                    "Type the path instead. Names that fit appear below it.",
                    cx,
                ),
            });
        })
        .detach();
    }
}

impl Focusable for PathField {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for PathField {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let name = match self.pick {
            Pick::Folder => "Choose a folder",
            _ => "Choose a file",
        };
        let choose = ui::icon_button("choose", IconName::FolderOpen, name, cx)
            .text_color(cx.look().text)
            .on_click(cx.listener(|this, _, window, cx| this.choose(window, cx)));
        h_flex()
            .gap(size(4.))
            .child(
                div().flex_1().min_w_0().child(
                    ui::field(&self.input, cx)
                        .aria_label(self.label)
                        .list(&self.names),
                ),
            )
            .child(choose)
    }
}

pub fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// `~` is the home folder, and so is the start of anything without a `/`.
fn expand(text: &str) -> PathBuf {
    match text.strip_prefix('~') {
        Some("") => home(),
        Some(rest) if rest.starts_with(['/', '\\']) => home().join(&rest[1..]),
        _ => home().join(text),
    }
}

/// Offers what fits below a field. Anything else can be typed as well.
pub struct Names {
    input: Entity<InputState>,
    from: From,
    /// What the field says after choosing it, and whether it is a folder.
    found: Vec<(SharedString, bool)>,
    selected: Option<IndexPath>,
}

enum From {
    /// Files and folders whose names start with what was typed.
    Files { only_folders: bool },
    /// Any of these that contain it.
    List(Vec<SharedString>),
}

impl Names {
    pub fn of_list(
        input: &Entity<InputState>,
        names: Vec<SharedString>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<ListState<Self>> {
        let names = Self {
            input: input.clone(),
            from: From::List(names),
            found: Vec::new(),
            selected: None,
        };
        cx.new(|cx| ListState::new(names, window, cx))
    }
}

const MAX_NAMES: usize = 200;

fn names(typed: &str, only_folders: bool) -> Vec<(SharedString, bool)> {
    let cut = typed.rfind(std::path::is_separator).map_or(0, |at| at + 1);
    let (folder, start) = typed.split_at(cut);
    if folder.is_empty() {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(expand(folder)) else {
        return Vec::new();
    };
    let wanted = start.to_lowercase();
    let mut found: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let is_hidden = name.starts_with('.') && !start.starts_with('.');
            if is_hidden || !name.to_lowercase().starts_with(&wanted) {
                return None;
            }
            // Follows links.
            let is_folder = entry.path().is_dir();
            (is_folder || !only_folders).then_some((name, is_folder))
        })
        .collect();
    found.sort_by_key(|(name, is_folder)| (!is_folder, name.to_lowercase()));
    found.truncate(MAX_NAMES);
    let end = |is_folder| if is_folder { "/" } else { "" };
    let found = found.into_iter();
    found
        .map(|(name, is_folder)| {
            (
                format!("{folder}{name}{}", end(is_folder)).into(),
                is_folder,
            )
        })
        // Nothing is left to complete.
        .filter(|(path, _): &(SharedString, bool)| path.as_ref() != typed)
        .collect()
}

impl ListDelegate for Names {
    type Item = ListItem;

    fn perform_search(
        &mut self,
        typed: &str,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Task<()> {
        let typed = typed.to_owned();
        let only_folders = match &self.from {
            From::Files { only_folders } => *only_folders,
            From::List(names) => {
                let wanted = typed.to_lowercase();
                let fits = |name: &&SharedString| name.to_lowercase().contains(&wanted);
                let names = names.iter().filter(|name| **name != typed).filter(fits);
                self.found = names.take(MAX_NAMES).map(|n| (n.clone(), false)).collect();
                cx.notify();
                return Task::ready(());
            }
        };
        let found = cx.background_spawn(async move { names(&typed, only_folders) });
        cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |list, cx| {
                list.delegate_mut().found = found;
                cx.notify();
            });
        })
    }

    fn items_count(&self, _: usize, _: &App) -> usize {
        self.found.len()
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<Self::Item> {
        let (path, is_folder) = self.found.get(ix.row)?;
        let (icon, name) = match (&self.from, is_folder) {
            (From::List(_), _) => (IconName::Table2, path.to_string()),
            (From::Files { .. }, is_folder) => {
                let name = path.trim_end_matches('/');
                let name = name.rsplit('/').next().unwrap_or(name).to_owned();
                let icon = match is_folder {
                    true => IconName::Folder,
                    false => IconName::File,
                };
                (icon, name)
            }
        };
        let row = h_flex()
            .gap(size(8.))
            .body()
            .child(
                Icon::new(icon)
                    .size(size(15.))
                    .text_color(ui::icon_color(&icon, cx)),
            )
            .child(div().min_w_0().truncate().child(name));
        Some(
            ListItem::new(ix)
                .selected(self.selected == Some(ix))
                .child(row),
        )
    }

    fn item_accessibility_label(&self, ix: IndexPath, _: &App) -> Option<SharedString> {
        self.found.get(ix.row).map(|(path, _)| path.clone())
    }

    fn set_selected_index(
        &mut self,
        ix: Option<IndexPath>,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) {
        self.selected = ix;
        cx.notify();
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<ListState<Self>>) {
        let chosen = self.selected.and_then(|ix| self.found.get(ix.row));
        if let Some((path, _)) = chosen {
            let path = path.clone();
            // Unlike a value that is set, this counts as typed.
            self.input
                .update(cx, |input, cx| input.replace_all(path, window, cx));
        }
    }
}

/// Many things with a box to tick for each.
pub struct PickList<T> {
    label: SharedString,
    items: Vec<PickItem<T>>,
    /// Those that contain what the user looks for.
    shown: Vec<usize>,
    search: Entity<InputState>,
    scroll: UniformListScrollHandle,
}

pub struct PickItem<T> {
    pub value: T,
    pub name: SharedString,
    pub detail: SharedString,
    pub icon: IconName,
    pub picked: bool,
}

pub struct Picked;

impl<T: 'static> EventEmitter<Picked> for PickList<T> {}

impl<T: 'static> PickList<T> {
    pub fn new(
        label: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let label = label.into();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
        cx.subscribe(&search, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.filter(cx);
            }
        })
        .detach();
        Self {
            label,
            items: Vec::new(),
            shown: Vec::new(),
            search,
            scroll: UniformListScrollHandle::new(),
        }
    }

    pub fn set_items(&mut self, items: Vec<PickItem<T>>, cx: &mut Context<Self>) {
        self.items = items;
        self.filter(cx);
    }

    pub fn items(&self) -> &[PickItem<T>] {
        &self.items
    }

    pub fn picked(&self) -> impl Iterator<Item = &T> {
        let items = self.items.iter().filter(|item| item.picked);
        items.map(|item| &item.value)
    }

    fn filter(&mut self, cx: &mut Context<Self>) {
        let wanted = self.search.read(cx).value().trim().to_lowercase();
        let fits = |item: &PickItem<T>| {
            item.name.to_lowercase().contains(&wanted)
                || item.detail.to_lowercase().contains(&wanted)
        };
        let items = self.items.iter().enumerate();
        self.shown = items.filter(|(_, i)| fits(i)).map(|(ix, _)| ix).collect();
        cx.notify();
    }

    /// Ticks or clears all that are shown.
    pub fn pick_all(&mut self, picked: bool, cx: &mut Context<Self>) {
        for ix in &self.shown {
            self.items[*ix].picked = picked;
        }
        cx.emit(Picked);
        cx.notify();
    }
}

impl<T: 'static> Render for PickList<T> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = *cx.look();
        let picked = self.picked().count();
        let count = format!("{picked} of {}", self.items.len());
        let button = |id: &'static str, label: &'static str, picked: bool| {
            ui::ghost_button(id, label)
                .on_click(cx.listener(move |this, _, _, cx| this.pick_all(picked, cx)))
        };
        let header = h_flex()
            .flex_shrink_0()
            .gap(size(4.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(ui::search_field(&self.search, cx).aria_label("Filter")),
            )
            .child(button("all", "All", true))
            .child(button("none", "None", false))
            .child(
                div()
                    .min_w(size(64.))
                    .text_right()
                    .small_text()
                    .text_color(look.quiet)
                    .child(count),
            );
        let list = uniform_list(
            "items",
            self.shown.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                let range = range.start..range.end.min(this.shown.len());
                let rows = range.map(|at| {
                    let ix = this.shown[at];
                    let item = &this.items[ix];
                    h_flex()
                        .h(ROW_HEIGHT)
                        .px(size(12.))
                        .gap(size(10.))
                        .body()
                        .child(
                            Checkbox::new(ix)
                                .accessibility_label(item.name.clone())
                                .checked(item.picked)
                                .on_click(cx.listener(move |this, picked, _, cx| {
                                    this.items[ix].picked = *picked;
                                    cx.emit(Picked);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Icon::new(item.icon)
                                .size(size(15.))
                                .text_color(ui::icon_color(&item.icon, cx)),
                        )
                        .child(div().min_w_0().truncate().child(item.name.clone()))
                        .child(div().flex_1())
                        .child(
                            div()
                                .flex_shrink_0()
                                .small_text()
                                .text_color(look.quiet)
                                .child(item.detail.clone()),
                        )
                });
                rows.collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full();
        v_flex()
            .id(self.label.clone())
            .size_full()
            .gap(size(8.))
            .child(header)
            .child(
                sheet(cx)
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .py(size(6.))
                    .child(list)
                    .vertical_scrollbar(&self.scroll),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{PathBuf, expand, home, names};

    #[test]
    fn completes_paths() {
        let folder = tempfile::tempdir().unwrap();
        let root = format!("{}/", folder.path().display());
        std::fs::create_dir(folder.path().join("Data")).unwrap();
        for name in ["dates.csv", "other.csv", ".hidden"] {
            std::fs::write(folder.path().join(name), "").unwrap();
        }
        let found = |typed: &str, only_folders| {
            let found = names(&format!("{root}{typed}"), only_folders);
            let found = found.into_iter();
            found
                .map(|(path, _)| path.strip_prefix(&root).unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(found("", false), ["Data/", "dates.csv", "other.csv"]);
        assert_eq!(found("da", false), ["Data/", "dates.csv"]);
        assert_eq!(found("da", true), ["Data/"]);
        assert_eq!(found(".", false), [".hidden"]);
        assert!(found("dates.csv", false).is_empty());
        assert!(names("nothing", false).is_empty());
        assert_eq!(expand("~/a"), home().join("a"));
        let root = if cfg!(windows) { r"C:\a" } else { "/a" };
        assert_eq!(expand(root), PathBuf::from(root));
    }
}
