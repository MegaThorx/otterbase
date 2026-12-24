//! The panel at the side: the current value in full, or the current row as a
//! form. It follows the selection.

use std::{path::PathBuf, sync::Arc};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Editor, EditorState, Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        tab::{Tab, TabBar},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Storage, Stored, TypeCategory,
    data::{ArrayText, ArrayValue, NewValue, json, parse_array, write_array},
};

use super::{
    GridView, Source,
    cell_editor::Then,
    delegate::preview,
    edits::RowId,
    model::{Cell, Model},
    values,
};
use crate::ui;

/// Longer text would make the editor slow. It can still be saved to a file.
const MAX_TEXT: usize = 1 << 20;

/// Longer JSON is read on another thread.
const MAX_JSON_AT_ONCE: usize = 16 << 10;

/// Longer binary values aren't taken from a file.
const MAX_FILE: u64 = 100 << 20;

/// Lines of a tree, and items of an array, that are shown.
const MAX_LINES: usize = 10_000;
const MAX_ITEMS: usize = 200;

/// More fields than this make a form useless.
const MAX_FIELDS: usize = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Text,
    Tree,
    Items,
    Picture,
    Hex,
}

impl Mode {
    fn title(self) -> &'static str {
        match self {
            Self::Text => "Text",
            Self::Tree => "Tree",
            Self::Items => "Items",
            Self::Picture => "Picture",
            Self::Hex => "Hex",
        }
    }
}

/// The current value, taken apart for its viewer.
enum Shown {
    /// The editor has it.
    Text {
        is_whole: bool,
    },
    Bytes {
        bytes: Arc<Vec<u8>>,
        picture: Option<Arc<Image>>,
    },
    Nothing,
}

struct Item {
    input: Entity<InputState>,
    is_null: bool,
}

struct Field {
    column: usize,
    input: Entity<InputState>,
    /// What the input showed last without the user's doing.
    text: SharedString,
    _events: Subscription,
}

pub struct Panel {
    view: WeakEntity<GridView>,
    at: Option<(RowId, usize)>,
    model: Model,
    source: Option<Source>,
    fixed: Option<SharedString>,
    shows_row: bool,

    /// The value that is shown, to notice when it is another one.
    value: Option<NewValue>,
    is_cut: bool,
    mode: Mode,
    modes: Vec<Mode>,
    shown: Shown,
    editor: Entity<EditorState>,
    /// The text of the editor before the user changed it.
    before: SharedString,
    tree: Arc<Vec<json::JsonLine>>,
    tree_is_whole: bool,
    /// Lines of the tree whose content isn't shown.
    closed: std::collections::HashSet<usize>,
    array: Option<ArrayText>,
    items: Vec<Item>,
    items_changed: bool,
    problem: Option<SharedString>,
    /// Reads a value on another thread.
    reading: Task<()>,
    /// Gets the rest of a picture.
    loading: Task<()>,

    row: Option<RowId>,
    fields: Vec<Field>,
    _subscriptions: Vec<Subscription>,
}

impl Panel {
    pub fn new(view: WeakEntity<GridView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| EditorState::new(window, cx).language("json"));
        let subscriptions = vec![
            cx.subscribe_in(&editor, window, |this, _, event, window, cx| match event {
                InputEvent::Change => {
                    this.problem = None;
                    cx.notify();
                }
                InputEvent::Blur => this.apply_soon(window, cx),
                InputEvent::PressEnter {
                    secondary: true, ..
                } => this.apply_soon(window, cx),
                _ => {}
            }),
        ];
        Self {
            view,
            at: None,
            model: Model::default(),
            source: None,
            fixed: None,
            shows_row: false,
            value: None,
            is_cut: false,
            mode: Mode::Text,
            modes: Vec::new(),
            shown: Shown::Nothing,
            editor,
            before: SharedString::default(),
            tree: Arc::default(),
            tree_is_whole: true,
            closed: Default::default(),
            array: None,
            items: Vec::new(),
            items_changed: false,
            problem: None,
            reading: Task::ready(()),
            loading: Task::ready(()),
            row: None,
            fields: Vec::new(),
            _subscriptions: subscriptions,
        }
    }

    /// Shows this cell and its row.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        at: Option<(RowId, usize)>,
        model: Model,
        source: Option<Source>,
        fixed: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.model = model;
        self.source = source;
        self.fixed = fixed;
        let value = at.map(|(row, column)| self.model.value(row, column));
        let is_cut = at.is_some_and(|(row, column)| self.model.is_cut(row, column));
        let is_other = self.at != at || self.value != value || self.is_cut != is_cut;
        if is_other {
            let is_same_column = self.at.map(|at| at.1) == at.map(|at| at.1);
            self.at = at;
            self.value = value;
            self.is_cut = is_cut;
            self.loading = Task::ready(());
            self.read_value(is_same_column, window, cx);
        }
        if self.shows_row {
            self.fill_form(window, cx);
        }
        cx.notify();
    }

    fn category(&self) -> TypeCategory {
        let Some((row, column)) = self.at else {
            return TypeCategory::Other;
        };
        let category = self.model.category(column);
        // Where each value has a type of its own, the column only has a wish.
        match self.model.exact(row, column).storage {
            Some(Storage::Blob) => TypeCategory::Binary,
            Some(_) if category == TypeCategory::Binary => TypeCategory::Text,
            _ => category,
        }
    }

    fn is_nullable(&self, column: usize) -> bool {
        let known = self
            .source
            .as_ref()
            .and_then(|source| source.column(column));
        known.is_none_or(|known| known.nullable)
    }

    fn type_name(&self) -> &str {
        let column = self.at.map(|(_, column)| column);
        column.map_or("", |column| &self.model.columns[column].info.type_name)
    }

    /// Why the value can't be changed here.
    fn locked(&self) -> Option<SharedString> {
        let (row, column) = self.at?;
        if let Some(why) = &self.fixed {
            return Some(why.clone());
        }
        if self.model.edits.is_deleted(row) {
            return Some("This row will be deleted.".into());
        }
        let is_new = matches!(row, RowId::New(_));
        self.source.as_ref()?.locked(column, is_new)
    }

    fn read_value(&mut self, keep_mode: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.problem = None;
        self.shown = Shown::Nothing;
        self.tree = Arc::default();
        self.closed.clear();
        self.array = None;
        self.items.clear();
        self.items_changed = false;
        self.modes.clear();
        self.reading = Task::ready(());
        let category = self.category();
        let text = match &self.value {
            Some(value) => value.text().unwrap_or_default().to_owned(),
            None => String::new(),
        };
        if category == TypeCategory::Binary && (text.is_empty() || values::is_hex(&text)) {
            self.modes = vec![Mode::Hex];
            self.mode = Mode::Hex;
            if self.value.as_ref().and_then(NewValue::text).is_some() {
                self.read_bytes(text, window, cx);
            }
            return;
        }
        let is_whole = text.len() <= MAX_TEXT;
        let looks_like_json = looks_like_json(category, &text);
        if !is_whole || self.is_cut || !looks_like_json {
            return self.show_text(text, None, keep_mode, window, cx);
        }
        let is_json = category == TypeCategory::Json;
        if text.len() <= MAX_JSON_AT_ONCE {
            let read = read_json(&text, is_json);
            return self.show_text(text, read, keep_mode, window, cx);
        }
        let at = self.at;
        self.reading = cx.spawn_in(window, async move |this, cx| {
            let read = cx.background_spawn(async move {
                let read = read_json(&text, is_json);
                (text, read)
            });
            let (text, read) = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.at == at {
                    this.show_text(text, read, keep_mode, window, cx);
                    cx.notify();
                }
            });
        });
    }

    /// Shows a value that isn't binary, with what was found if it is JSON.
    fn show_text(
        &mut self,
        text: String,
        json: Option<ReadJson>,
        keep_mode: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let category = self.category();
        let is_whole = text.len() <= MAX_TEXT;
        let looks_like_json = looks_like_json(category, &text);
        let mut shown = None;
        self.modes.push(Mode::Text);
        if let Some(json) = json {
            if let Some((lines, is_whole)) = json.tree {
                self.tree = Arc::new(lines);
                self.tree_is_whole = is_whole;
                self.modes.push(Mode::Tree);
            }
            shown = json.formatted;
        }
        let shown = shown.unwrap_or_else(|| {
            let mut end = text.len().min(MAX_TEXT);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text[..end].to_owned()
        });
        if category == TypeCategory::Array && is_whole && !self.is_cut {
            self.read_items(&text, window, cx);
        }
        self.shown = Shown::Text { is_whole };
        if !keep_mode || !self.modes.contains(&self.mode) {
            self.mode = match self.modes.contains(&Mode::Items) {
                true => Mode::Items,
                false => Mode::Text,
            };
        }
        let language = match looks_like_json {
            true => "json",
            false => "text",
        };
        self.editor.update(cx, |editor, cx| {
            editor.set_highlighter(language, cx);
            editor.set_value(shown, window, cx);
        });
        self.before = self.editor.read(cx).value();
    }

    /// Bytes are read on another thread, because there can be many.
    fn read_bytes(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.at;
        let is_cut = self.is_cut;
        self.reading = cx.spawn_in(window, async move |this, cx| {
            let read = cx.background_spawn(async move {
                let bytes = values::decode(&text)?;
                let format = values::picture(&bytes);
                let goes_on = is_cut && format.is_some();
                let picture = format
                    .filter(|_| !is_cut)
                    .map(|format| Arc::new(Image::from_bytes(format, bytes.clone())));
                Some((Arc::new(bytes), picture, goes_on))
            });
            let read = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.at != at {
                    return;
                }
                if let Some((bytes, picture, goes_on)) = read {
                    if goes_on && let Some((RowId::Read(row), column)) = at {
                        let view = this.view.clone();
                        let loading =
                            view.update(cx, |view, cx| view.load_picture(row, column, cx));
                        this.loading = loading.unwrap_or_else(|_| Task::ready(()));
                    }
                    if picture.is_some() {
                        this.modes = vec![Mode::Picture, Mode::Hex];
                        this.mode = Mode::Picture;
                    }
                    this.shown = Shown::Bytes { bytes, picture };
                }
                cx.notify();
            });
        });
    }

    fn read_items(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let is_box = self.type_name().starts_with("box");
        let array = match text.is_empty() {
            true => Some(ArrayText {
                bounds: None,
                items: Vec::new(),
            }),
            false => parse_array(text, if is_box { ';' } else { ',' }),
        };
        let Some(array) = array.filter(|array| array.items.len() <= MAX_ITEMS) else {
            return;
        };
        let is_flat = |item: &ArrayValue| !matches!(item, ArrayValue::List(_));
        if !array.items.iter().all(is_flat) {
            return;
        }
        for item in &array.items {
            let text = match item {
                ArrayValue::Item(text) => Some(text.as_str()),
                _ => None,
            };
            // A field of one line would lose the line breaks.
            if text.is_some_and(|text| text.contains(['\n', '\r', '\t'])) {
                self.items.clear();
                return;
            }
            self.add_item(text, window, cx);
        }
        self.items_changed = false;
        self.array = Some(array);
        self.modes.insert(0, Mode::Items);
    }

    fn add_item(&mut self, text: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let value = text.unwrap_or_default().to_owned();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(item_hint(text.is_none()))
                .default_value(value)
        });
        cx.subscribe_in(&input, window, |this, input, event, window, cx| {
            if matches!(event, InputEvent::Change) {
                this.items_changed = true;
                let item = this.items.iter_mut().find(|item| item.input == *input);
                if let Some(item) = item.filter(|item| item.is_null) {
                    item.is_null = false;
                    input.update(cx, |input, cx| {
                        input.set_placeholder(item_hint(false), window, cx);
                    });
                }
                cx.notify();
            }
        })
        .detach();
        self.items.push(Item {
            input,
            is_null: text.is_none(),
        });
        self.items_changed = true;
    }

    /// Whether there is something that isn't handed to the grid yet.
    fn is_touched(&self, cx: &App) -> bool {
        match self.mode {
            Mode::Text => {
                matches!(self.shown, Shown::Text { is_whole: true })
                    && self.editor.read(cx).value() != self.before
            }
            Mode::Items => self.items_changed,
            _ => false,
        }
    }

    /// The new value, if the user changed it and it can be meant.
    pub(super) fn take_value(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<Option<(RowId, usize, NewValue)>, SharedString> {
        let Some((row, column)) = self.at.filter(|_| self.is_touched(cx)) else {
            return Ok(None);
        };
        if self.locked().is_some() {
            return Ok(None);
        }
        let text = match (self.mode, &self.array) {
            (Mode::Items, Some(array)) => {
                let items = self.items.iter().map(|item| match item.is_null {
                    true => ArrayValue::Null,
                    false => ArrayValue::Item(item.input.read(cx).value().to_string()),
                });
                let items: Vec<_> = items.collect();
                // Bounds that don't fit the number of items would be refused.
                let bounds = array
                    .bounds
                    .clone()
                    .filter(|_| items.len() == array.items.len());
                let is_box = self.type_name().starts_with("box");
                write_array(&ArrayText { bounds, items }, if is_box { ';' } else { ',' })
            }
            _ => {
                let text = self.editor.read(cx).value().to_string();
                if self.category() == TypeCategory::Json && !text.trim().is_empty() {
                    json::check(&text)?;
                    let was = self.value.as_ref().and_then(NewValue::text);
                    // Keep it as short as it was, instead of how it is shown.
                    match was.is_some_and(|was| !was.contains('\n')) {
                        true => json::compact(&text),
                        false => text,
                    }
                } else {
                    text
                }
            }
        };
        self.before = self.editor.read(cx).value();
        self.items_changed = false;
        let value = super::editing::entered(self.category(), text);
        Ok(Some((row, column, value)))
    }

    /// Hands the value to the grid after the current event.
    fn apply_soon(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_touched(cx) {
            return;
        }
        let this = cx.entity();
        window.defer(cx, move |_, cx| {
            let taken = this.update(cx, |this, cx| {
                let taken = this.take_value(cx);
                this.problem = taken.as_ref().err().cloned();
                cx.notify();
                taken
            });
            let view = this.read(cx).view.clone();
            if let Ok(Some(value)) = taken {
                let _ = view.update(cx, |view, cx| view.set_values(vec![value], cx));
            }
        });
    }

    /// Hands over whatever is still being typed.
    pub fn settle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.shows_row {
            true => (0..self.fields.len()).for_each(|ix| self.field_done(ix, window, cx)),
            false => self.apply_soon(window, cx),
        }
    }

    pub fn has_problem(&self) -> bool {
        self.problem.is_some()
    }

    fn set(&mut self, value: NewValue, cx: &mut Context<Self>) {
        if let Some((row, column)) = self.at {
            let view = self.view.clone();
            cx.defer(move |cx| {
                let _ = view.update(cx, |view, cx| {
                    view.set_values(vec![(row, column, value)], cx)
                });
            });
        }
    }

    /// Puts the cursor into the value.
    pub fn edit_value(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shows_row = false;
        match (self.mode, self.items.first()) {
            (Mode::Items, Some(item)) => {
                item.input.update(cx, |input, cx| input.focus(window, cx));
            }
            (Mode::Tree, _) => self.mode = Mode::Text,
            _ => {}
        }
        if self.mode == Mode::Text {
            self.editor
                .update(cx, |editor, cx| editor.focus(window, cx));
        }
        cx.notify();
    }

    fn load_whole(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.at {
            let view = self.view.clone();
            window.defer(cx, move |window, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.with_whole_values(vec![at], window, cx, |_, _, _| {});
                });
            });
        }
    }

    /// The value as the bytes of a file, with a name for it.
    fn file(&self) -> Option<(Arc<Vec<u8>>, String)> {
        let (_, column) = self.at?;
        let name = &self.model.columns[column].info.name;
        let name: String = name
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '_' })
            .collect();
        match &self.shown {
            Shown::Bytes { bytes, .. } => {
                let extension = values::extension(bytes);
                Some((bytes.clone(), format!("{name}.{extension}")))
            }
            _ => {
                let text = self.value.as_ref()?.text()?;
                let extension = match self.category() {
                    TypeCategory::Json => "json",
                    TypeCategory::Xml => "xml",
                    _ => "txt",
                };
                Some((
                    Arc::new(text.as_bytes().to_vec()),
                    format!("{name}.{extension}"),
                ))
            }
        }
    }

    fn save_file(&mut self, cx: &mut Context<Self>) {
        let Some((bytes, name)) = self.file() else {
            return;
        };
        let folder = std::env::home_dir().unwrap_or_default();
        let chosen = cx.prompt_for_new_path(&folder, Some(&name));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = chosen.await else {
                return;
            };
            let written = cx
                .background_spawn(async move { std::fs::write(&path, &*bytes).map(|()| path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let (status, is_failure) = match written {
                    Ok(path) => (format!("Saved to {}.", path.display()), false),
                    Err(error) => (format!("The file can't be written: {error}."), true),
                };
                let _ = this.view.update(cx, |view, cx| {
                    view.set_status(status, is_failure, cx);
                });
            });
        })
        .detach();
    }

    fn load_file(&mut self, cx: &mut Context<Self>) {
        let at = self.at;
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Load".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if this.at == at {
                    this.load(path, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn load(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let at = self.at;
        let source = self.source.as_ref();
        let prefix = source.map_or("\\x", |source| source.dialect.bytes_prefix());
        let column = at.map(|(_, column)| self.model.category(column));
        let is_binary = [Some(self.category()), column].contains(&Some(TypeCategory::Binary));
        let is_dynamic = source.is_some_and(|source| source.dialect.has_dynamic_types());
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move { read_file(path, prefix, is_binary, is_dynamic) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match read {
                    Ok(value) if this.at == at => this.set(value, cx),
                    // Another cell must not get it.
                    Ok(_) => {}
                    Err(problem) => this.problem = Some(problem.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    // The form.

    fn fill_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.at.map(|(row, _)| row);
        let count = self.model.columns.len().min(MAX_FIELDS);
        if self.fields.len() != count {
            self.fields = (0..count)
                .map(|column| {
                    let input = cx.new(|cx| InputState::new(window, cx).placeholder("NULL"));
                    let events = cx.subscribe_in(
                        &input,
                        window,
                        move |this: &mut Self, _, event, window, cx| {
                            if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                                this.field_done(column, window, cx);
                            }
                        },
                    );
                    Field {
                        column,
                        input,
                        text: SharedString::default(),
                        _events: events,
                    }
                })
                .collect();
        }
        self.row = row;
        for field in &mut self.fields {
            let cell = row.map(|row| self.model.cell(row, field.column));
            let is_boolean = self.model.category(field.column) == TypeCategory::Boolean;
            let text = match cell {
                Some(Cell::Text("t")) if is_boolean => "true".to_owned(),
                Some(Cell::Text("f")) if is_boolean => "false".to_owned(),
                Some(Cell::Text(text)) if is_long(text) => preview(text),
                Some(Cell::Text(text)) => text.to_owned(),
                _ => String::new(),
            };
            let placeholder = match cell {
                Some(Cell::Default) => "DEFAULT",
                Some(Cell::Text(_)) => "",
                _ => "NULL",
            };
            field.input.update(cx, |input, cx| {
                if input.value() != text {
                    input.set_value(text, window, cx);
                }
                if input.presentation().placeholder().as_ref() != placeholder {
                    input.set_placeholder(placeholder, window, cx);
                }
            });
            field.text = field.input.read(cx).value();
        }
    }

    fn field_done(&mut self, column: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.row else {
            return;
        };
        let field = &mut self.fields[column];
        let text = field.input.read(cx).value();
        if text == field.text {
            return;
        }
        field.text = text.clone();
        let value = super::editing::entered(self.model.category(column), text.to_string());
        let view = self.view.clone();
        window.defer(cx, move |_, cx| {
            let _ = view.update(cx, |view, cx| {
                view.set_values(vec![(row, column, value)], cx)
            });
        });
    }

    fn step(&mut self, then: Then, window: &mut Window, cx: &mut Context<Self>) {
        let view = self.view.clone();
        window.defer(cx, move |_, cx| {
            let _ = view.update(cx, |view, cx| view.go(then, false, cx));
        });
    }

    fn form(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let Some(row) = self.row else {
            return div()
                .p_3()
                .text_sm()
                .text_color(muted)
                .child("Select a row to see it here.")
                .into_any_element();
        };
        let is_new = matches!(row, RowId::New(_));
        let is_deleted = self.model.edits.is_deleted(row);
        let place = self.model.place(row).unwrap_or_default() + 1;
        let title = match row {
            RowId::New(_) => "New row".to_owned(),
            RowId::Read(_) => format!(
                "Row {} of {}",
                ui::grouped(place),
                ui::grouped(self.model.rows())
            ),
        };
        let fields = self.fields.iter().map(|field| {
            let column = field.column;
            let info = &self.model.columns[column].info;
            let locked = match (&self.fixed, &self.source) {
                (Some(why), _) => Some(why.clone()),
                (None, Some(source)) => source.locked(column, is_new),
                (None, None) => None,
            };
            let is_locked = locked.is_some() || is_deleted;
            let text = self.model.cell(row, column).text();
            let opens = self.model.is_cut(row, column) || text.is_some_and(is_long);
            let is_changed = self.model.is_changed(row, column);
            let is_nullable = self.is_nullable(column);
            let labels = self
                .source
                .as_ref()
                .and_then(|source| source.labels(column));
            let choices: Vec<SharedString> = match info.category {
                TypeCategory::Boolean => vec!["true".into(), "false".into()],
                _ => labels
                    .into_iter()
                    .flatten()
                    .map(|label| label.clone().into())
                    .collect(),
            };
            let input = Input::new(&field.input)
                .small()
                .readonly(is_locked || opens || !choices.is_empty())
                .aria_label(info.name.clone());
            let set = |value: fn() -> NewValue| {
                let view = self.view.clone();
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    let _ = view.update(cx, |view, cx| {
                        view.set_values(vec![(row, column, value())], cx);
                    });
                }
            };
            v_flex()
                .id(("field", column))
                .gap_0p5()
                .child(
                    h_flex()
                        .gap_2()
                        .text_xs()
                        .child(
                            div()
                                .text_sm()
                                .when(is_changed, |name| name.text_color(theme.warning))
                                .child(info.name.clone()),
                        )
                        .child(div().text_color(muted).child(info.type_name.clone()))
                        .child(div().flex_1())
                        .when(!is_locked && is_nullable && text.is_some(), |line| {
                            line.child(
                                Button::new(("field-null", column))
                                    .label("NULL")
                                    .xsmall()
                                    .ghost()
                                    .tooltip("Set to NULL")
                                    .on_click(set(|| NewValue::Null)),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .child(div().flex_1().min_w_0().child(input))
                        .when(!choices.is_empty() && !is_locked, |line| {
                            let view = self.view.clone();
                            line.child(
                                Button::new(("field-choose", column))
                                    .icon(IconName::ChevronDown)
                                    .small()
                                    .accessibility_label("Choose a value")
                                    .dropdown_menu_with_anchor(
                                        Anchor::TopRight,
                                        move |mut menu, _, _| {
                                            for choice in &choices {
                                                let (view, choice) = (view.clone(), choice.clone());
                                                menu = menu.item(
                                                    PopupMenuItem::new(choice.clone()).on_click(
                                                        move |_, _, cx| {
                                                            let _ = view.update(cx, |view, cx| {
                                                                view.choose(
                                                                    row, column, &choice, cx,
                                                                );
                                                            });
                                                        },
                                                    ),
                                                );
                                            }
                                            menu
                                        },
                                    ),
                            )
                        })
                        .when(opens, |line| {
                            line.child(
                                Button::new(("field-open", column))
                                    .label("Open")
                                    .small()
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_field(column, window, cx);
                                    })),
                            )
                        }),
                )
        });
        let fields: Vec<_> = fields.collect();
        let hidden = self.model.columns.len() - self.fields.len();
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .px_3()
                    .py_1()
                    .gap_1()
                    .text_sm()
                    .child(div().flex_1().child(title))
                    .child(
                        Button::new("row-previous")
                            .icon(IconName::ChevronUp)
                            .xsmall()
                            .ghost()
                            .tooltip("Previous row")
                            .accessibility_label("Previous row")
                            .disabled(place <= 1)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.step(Then::Up, window, cx)),
                            ),
                    )
                    .child(
                        Button::new("row-next")
                            .icon(IconName::ChevronDown)
                            .xsmall()
                            .ghost()
                            .tooltip("Next row")
                            .accessibility_label("Next row")
                            .disabled(place >= self.model.rows())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.step(Then::Down, window, cx);
                            })),
                    ),
            )
            .child(
                v_flex()
                    .id("fields")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_3()
                    .pb_3()
                    .gap_2()
                    .children(fields)
                    .when(hidden > 0, |form| {
                        form.child(div().text_sm().text_color(muted).child(format!(
                            "{} more aren't shown here.",
                            ui::count(hidden, "column", "columns")
                        )))
                    }),
            )
            .into_any_element()
    }

    fn open_field(&mut self, column: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.shows_row = false;
        let (view, row) = (self.view.clone(), self.row);
        window.defer(cx, move |_, cx| {
            let _ = view.update(cx, |view, cx| {
                let row = row.and_then(|row| view.model(cx).place(row));
                let place = view.place_of(column, cx);
                match (row, place) {
                    (Some(row), Some(place)) => view.select_cell(row, place, cx),
                    _ => view.refuse("Show the column first to open its value.", cx),
                }
            });
        });
        cx.notify();
    }

    // The value.

    fn tree_lines(&self) -> Vec<usize> {
        let mut lines = Vec::new();
        let mut skip = None;
        for (ix, line) in self.tree.iter().enumerate() {
            if skip.is_some_and(|depth| line.depth > depth) {
                continue;
            }
            skip = None;
            lines.push(ix);
            if self.closed.contains(&ix) {
                skip = Some(line.depth);
            }
        }
        lines
    }

    fn tree_view(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let lines = self.tree_lines();
        let count = lines.len();
        let tree = self.tree.clone();
        let closed = self.closed.clone();
        let this = cx.weak_entity();
        uniform_list("json-tree", count, move |range, _, cx| {
            let theme = cx.theme();
            range
                .map(|place| {
                    let ix = lines[place];
                    let line = &tree[ix];
                    let is_closed = closed.contains(&ix);
                    let this = this.clone();
                    let (key, value) = (line.key.clone(), line.value.clone());
                    let color = match value.as_deref() {
                        Some(text) if text.starts_with('"') => theme.green,
                        Some("null") => theme.muted_foreground,
                        Some("true" | "false") => theme.magenta,
                        Some(_) => theme.blue,
                        None => theme.muted_foreground,
                    };
                    let text = value.as_deref().map(preview).unwrap_or_else(|| {
                        let count = line.children;
                        match line.is_array {
                            true => ui::count(count, "item", "items"),
                            false => ui::count(count, "field", "fields"),
                        }
                    });
                    h_flex()
                        .id(ix)
                        .h(px(24.))
                        .px_2()
                        .pl(px(8. + 16. * line.depth as f32))
                        .gap_1()
                        .text_sm()
                        .hover(|row| row.bg(theme.accent))
                        .child(div().w(px(14.)).flex_shrink_0().when(
                            value.is_none() && line.children > 0,
                            |space| {
                                space.child(
                                    gpui_kit::component::Icon::new(match is_closed {
                                        true => IconName::ChevronRight,
                                        false => IconName::ChevronDown,
                                    })
                                    .size_3(),
                                )
                            },
                        ))
                        .when(!key.is_empty(), |row| {
                            row.child(div().flex_shrink_0().child(format!("{key}:")))
                        })
                        .child(div().min_w_0().truncate().text_color(color).child(text))
                        .on_click(move |_, _, cx| {
                            let _ = this.update(cx, |this, cx| {
                                if !this.closed.remove(&ix) {
                                    this.closed.insert(ix);
                                }
                                cx.notify();
                            });
                        })
                })
                .collect::<Vec<_>>()
        })
        .size_full()
    }

    fn hex_view(&self, bytes: &Arc<Vec<u8>>, cx: &App) -> impl IntoElement + use<> {
        let bytes = bytes.clone();
        let count = bytes.len().div_ceil(values::PER_LINE);
        div()
            .id("hex")
            .size_full()
            .overflow_x_scroll()
            .font_family(cx.theme().mono_font_family.clone())
            .text_xs()
            .child(
                uniform_list("hex-lines", count, move |range, _, _| {
                    range
                        .map(|line| {
                            div()
                                .h(px(20.))
                                .px_3()
                                .whitespace_nowrap()
                                .child(values::hex_line(&bytes, line))
                        })
                        .collect::<Vec<_>>()
                })
                .h_full()
                .min_w(px(330.)),
            )
    }

    fn items_view(&self, is_locked: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        let last = self.items.len().saturating_sub(1);
        let items = self.items.iter().enumerate().map(|(ix, item)| {
            let button = |name: &'static str, icon, label: &'static str| {
                Button::new((name, ix))
                    .icon(icon)
                    .xsmall()
                    .ghost()
                    .tooltip(label)
                    .accessibility_label(label)
            };
            h_flex()
                .gap_1()
                .child(
                    div()
                        .w(px(28.))
                        .text_right()
                        .text_xs()
                        .text_color(muted)
                        .child((ix + 1).to_string()),
                )
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(&item.input)
                            .small()
                            .readonly(is_locked)
                            .aria_label("Item"),
                    ),
                )
                .when(!is_locked, |line| {
                    line.when(!item.is_null, |line| {
                        line.child(
                            Button::new(("item-null", ix))
                                .label("NULL")
                                .xsmall()
                                .ghost()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let item = &mut this.items[ix];
                                    item.is_null = true;
                                    item.input.update(cx, |input, cx| {
                                        input.set_value("", window, cx);
                                        input.set_placeholder(item_hint(true), window, cx);
                                    });
                                    this.items_changed = true;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        button("item-up", IconName::ChevronUp, "Move up")
                            .disabled(ix == 0)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.items.swap(ix, ix - 1);
                                this.items_changed = true;
                                cx.notify();
                            })),
                    )
                    .child(
                        button("item-down", IconName::ChevronDown, "Move down")
                            .disabled(ix == last)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.items.swap(ix, ix + 1);
                                this.items_changed = true;
                                cx.notify();
                            })),
                    )
                    .child(
                        button("item-remove", IconName::X, "Remove").on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.items.remove(ix);
                                this.items_changed = true;
                                cx.notify();
                            },
                        )),
                    )
                })
        });
        let items: Vec<_> = items.collect();
        v_flex()
            .id("items")
            .size_full()
            .overflow_y_scroll()
            .px_3()
            .py_2()
            .gap_1()
            .when(items.is_empty(), |list| {
                list.child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child("The array is empty."),
                )
            })
            .children(items)
            .when(!is_locked, |list| {
                list.child(
                    h_flex().child(
                        Button::new("item-add")
                            .icon(IconName::Plus)
                            .label("Item")
                            .xsmall()
                            .ghost()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_item(Some(""), window, cx);
                                if let Some(item) = this.items.last() {
                                    item.input.update(cx, |input, cx| input.focus(window, cx));
                                }
                                cx.notify();
                            })),
                    ),
                )
            })
    }

    fn value_view(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (muted, border) = (cx.theme().muted_foreground, cx.theme().border);
        let Some((_, column)) = self.at else {
            return div()
                .p_3()
                .text_sm()
                .text_color(muted)
                .child("Select a cell to see its value here.")
                .into_any_element();
        };
        let info = &self.model.columns[column].info;
        let locked = self.locked();
        let is_locked = locked.is_some() || self.is_cut;
        let is_binary = self.category() == TypeCategory::Binary;
        let is_null = self.value.as_ref().and_then(NewValue::text).is_none();
        let size = match (&self.shown, &self.value) {
            // Only the size of the start is known.
            _ if self.is_cut => String::new(),
            (Shown::Bytes { bytes, .. }, _) => values::size(bytes.len()),
            (_, Some(NewValue::Text(_) | NewValue::Stored(_)))
                if is_binary && self.mode == Mode::Hex =>
            {
                "Reading…".into()
            }
            (_, Some(NewValue::Text(text) | NewValue::Stored(Stored { text, .. }))) => {
                ui::count(text.chars().count(), "character", "characters")
            }
            (_, Some(NewValue::Default)) => "DEFAULT".into(),
            _ => "NULL".into(),
        };
        let is_touched = self.is_touched(cx);
        let content = match (self.mode, &self.shown) {
            _ if is_null && is_binary => div()
                .p_3()
                .text_sm()
                .text_color(muted)
                .child("There is no value. Load one from a file.")
                .into_any_element(),
            (Mode::Tree, _) => self.tree_view(cx).into_any_element(),
            (Mode::Items, _) => self.items_view(is_locked, cx).into_any_element(),
            (
                Mode::Picture,
                Shown::Bytes {
                    picture: Some(picture),
                    ..
                },
            ) => div()
                .size_full()
                .p_3()
                .child(
                    img(picture.clone())
                        .size_full()
                        .object_fit(ObjectFit::ScaleDown)
                        .with_fallback(move || {
                            div()
                                .text_sm()
                                .child("This picture can't be shown.")
                                .into_any_element()
                        }),
                )
                .into_any_element(),
            (_, Shown::Bytes { bytes, .. }) => self.hex_view(bytes, cx).into_any_element(),
            (_, Shown::Text { is_whole }) => div()
                .size_full()
                .child(
                    Editor::new(&self.editor)
                        .bordered(false)
                        .h(relative(1.))
                        .readonly(is_locked || !is_whole)
                        .aria_label("Value"),
                )
                .into_any_element(),
            (_, Shown::Nothing) => div().into_any_element(),
        };
        let is_long = matches!(self.shown, Shown::Text { is_whole: false });
        let note = if self.is_cut {
            Some("Only the start of this value was read.".into())
        } else if is_long {
            Some("Only the first part is shown. Save it to a file to see all.".into())
        } else {
            locked.clone()
        };
        let modes = self.modes.clone();
        let selected = modes.iter().position(|mode| *mode == self.mode);
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .text_sm()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(info.name.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(muted)
                            .child(info.type_name.clone()),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(muted)
                            .child(size),
                    ),
            )
            .when(modes.len() > 1, |view| {
                let modes = modes.clone();
                view.child(
                    div().px_3().pb_1().child(
                        TabBar::new("value-modes")
                            .segmented()
                            .xsmall()
                            .selected_index(selected.unwrap_or_default())
                            .children(modes.iter().map(|mode| Tab::new().label(mode.title())))
                            .on_click(cx.listener(move |this, ix: &usize, window, cx| {
                                this.apply_soon(window, cx);
                                this.mode = modes[*ix];
                                cx.notify();
                            })),
                    ),
                )
            })
            .children(note.map(|note: SharedString| {
                h_flex()
                    .px_3()
                    .pb_1()
                    .gap_2()
                    .text_xs()
                    .text_color(muted)
                    .child(div().flex_1().min_w_0().child(note))
                    .when(self.is_cut, |line| {
                        line.child(
                            Button::new("value-load")
                                .label("Load all of it")
                                .xsmall()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.load_whole(window, cx);
                                })),
                        )
                    })
            }))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .border_t_1()
                    .border_color(border)
                    .child(content),
            )
            .children(self.problem.clone().map(|problem| {
                div()
                    .px_3()
                    .py_1()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(problem)
            }))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .flex_wrap()
                    .px_3()
                    .py_1p5()
                    .gap_1()
                    .border_t_1()
                    .border_color(border)
                    .when(is_touched, |bar| {
                        bar.child(
                            Button::new("value-apply")
                                .label("Apply")
                                .xsmall()
                                .primary()
                                .tooltip("Take over the value. It isn't saved yet.")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.apply_soon(window, cx);
                                })),
                        )
                    })
                    .when(!is_locked && !is_null && self.is_nullable(column), |bar| {
                        bar.child(
                            Button::new("value-null")
                                .label("Set to NULL")
                                .xsmall()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set(NewValue::Null, cx);
                                })),
                        )
                    })
                    .child(div().flex_1())
                    .when(!is_locked || (self.is_cut && locked.is_none()), |bar| {
                        bar.child(
                            Button::new("value-load-file")
                                .label("Load file…")
                                .xsmall()
                                .on_click(cx.listener(|this, _, _, cx| this.load_file(cx))),
                        )
                    })
                    .when(!is_null && !self.is_cut, |bar| {
                        bar.child(
                            Button::new("value-save-file")
                                .label("Save to file…")
                                .xsmall()
                                .on_click(cx.listener(|this, _, _, cx| this.save_file(cx))),
                        )
                    }),
            )
            .into_any_element()
    }

    #[cfg(test)]
    pub fn text(&self, cx: &App) -> String {
        self.editor.read(cx).value().to_string()
    }

    #[cfg(test)]
    pub fn bytes(&self) -> Option<&[u8]> {
        match &self.shown {
            Shown::Bytes { bytes, .. } => Some(bytes),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn editor(&self) -> Entity<EditorState> {
        self.editor.clone()
    }

    #[cfg(test)]
    pub fn field(&self, column: usize) -> Entity<InputState> {
        self.fields[column].input.clone()
    }

    #[cfg(test)]
    pub fn item(&self, ix: usize) -> Entity<InputState> {
        self.items[ix].input.clone()
    }

    pub fn show_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shows_row = true;
        self.fill_form(window, cx);
        cx.notify();
    }
}

/// Whether a field of one line can't show the text well.
fn is_long(text: &str) -> bool {
    text.len() > 200 || text.contains(char::is_control)
}

/// A file as the text of a value. Bytes are written as hex, after `prefix`.
/// Reads what a cell gets. With `is_dynamic`, a cell takes anything, and its
/// value says what it is.
fn read_file(
    path: PathBuf,
    prefix: &str,
    is_binary: bool,
    is_dynamic: bool,
) -> Result<NewValue, String> {
    let fail = |error: std::io::Error| format!("The file can't be read: {error}.");
    let size = std::fs::metadata(&path).map_err(fail)?.len();
    if size > MAX_FILE {
        return Err(format!(
            "The file is too large. {} is the most.",
            values::size(MAX_FILE as usize)
        ));
    }
    let bytes = std::fs::read(&path).map_err(fail)?;
    let (text, storage) = match is_binary {
        true => (values::encode(&bytes, prefix), Storage::Blob),
        false => match String::from_utf8(bytes) {
            Ok(text) => (text, Storage::Text),
            Err(error) if is_dynamic => (values::encode(error.as_bytes(), prefix), Storage::Blob),
            Err(_) => return Err("The file isn't text in UTF-8.".to_owned()),
        },
    };
    Ok(match is_dynamic {
        true => NewValue::Stored(Stored::new(&text, Some(storage))),
        false => NewValue::Text(text),
    })
}

impl GridView {
    /// Gives a cell one of the values from a list.
    fn choose(&mut self, row: RowId, column: usize, choice: &str, cx: &mut Context<Self>) {
        let value = super::editing::entered(self.model(cx).category(column), choice.to_owned());
        self.set_values(vec![(row, column, value)], cx);
    }
}

impl Render for Panel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.shows_row {
            true => self.form(cx).into_any_element(),
            false => self.value_view(cx).into_any_element(),
        };
        let theme = cx.theme();
        v_flex()
            .id("grid-panel-view")
            .size_full()
            .border_l_1()
            .border_color(theme.border)
            .child(
                div().flex_shrink_0().px_3().py_1p5().child(
                    TabBar::new("panel-tabs")
                        .segmented()
                        .small()
                        .selected_index(usize::from(self.shows_row))
                        .child(Tab::new().label("Value"))
                        .child(Tab::new().label("Row"))
                        .on_click(cx.listener(|this, ix: &usize, window, cx| match ix {
                            0 => {
                                this.shows_row = false;
                                cx.notify();
                            }
                            _ => this.show_row(window, cx),
                        })),
                ),
            )
            .child(div().flex_1().min_h_0().child(content))
    }
}

fn looks_like_json(category: TypeCategory, text: &str) -> bool {
    category == TypeCategory::Json
        || (category == TypeCategory::Text && text.starts_with(['{', '[']))
}

struct ReadJson {
    /// The lines, and whether these are all of them.
    tree: Option<(Vec<json::JsonLine>, bool)>,
    formatted: Option<String>,
}

/// `None` if it isn't JSON.
fn read_json(text: &str, with_format: bool) -> Option<ReadJson> {
    json::check(text).ok()?;
    Some(ReadJson {
        tree: json::tree(text, MAX_LINES),
        formatted: with_format.then(|| json::format(text)),
    })
}

/// Shown in an item without text, so that empty text doesn't look like NULL.
fn item_hint(is_null: bool) -> &'static str {
    match is_null {
        true => "NULL",
        false => "Empty text",
    }
}

#[cfg(test)]
mod tests {
    use super::read_file;

    #[test]
    fn reads_files_as_values() {
        let path = std::env::temp_dir().join(format!("otterbase-{}", std::process::id()));
        std::fs::write(&path, [0, 255]).unwrap();
        assert_eq!(
            read_file(path.clone(), "\\x", true, false).unwrap(),
            otterbase_core::data::NewValue::Text("\\x00ff".into())
        );
        assert!(
            read_file(path.clone(), "\\x", false, false)
                .unwrap_err()
                .contains("UTF-8")
        );
        std::fs::remove_file(&path).unwrap();
        assert!(read_file(path, "\\x", true, false).is_err());
    }
}
