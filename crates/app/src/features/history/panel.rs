use std::{ops::Range, time::Duration};

use gpui_kit::{
    assets::IconName,
    base::dock::DockPlacement,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
        button::{ButtonVariant, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_store::{HistoryEntry, HistoryFilter};
use uuid::Uuid;

use super::{Changes, changed};
use crate::{
    features::query::{self, QueryEditor, one_line},
    registry::Tool,
    shell,
    state::{State, notices},
    ui::{self, StatementRow},
};

/// Entries read at once. More follow at the end of the list.
const PAGE: u32 = 200;
/// How long typing pauses before the search starts.
const SEARCH_AFTER: Duration = Duration::from_millis(150);

pub struct History {
    search: Entity<InputState>,
    /// Only statements of this connection.
    connection: Option<Uuid>,
    entries: Vec<(HistoryEntry, StatementRow)>,
    /// There may be older ones.
    more: bool,
    selected: Option<i64>,
    reading: Option<Task<()>>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
}

impl Tool for History {
    const ID: &'static str = "history";
    const TITLE: &'static str = "History";
    const PLACEMENT: DockPlacement = DockPlacement::Bottom;
    const OFFERED: bool = true;
    const SIZE: Pixels = px(284.);
    const SHORTCUT: Option<&'static str> = Some("secondary-shift-h");

    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search history"));
        cx.subscribe(&search, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.read(SEARCH_AFTER, cx);
            }
        })
        .detach();
        cx.observe_global::<Changes>(|this, cx| this.read(Duration::ZERO, cx))
            .detach();
        let mut this = Self {
            search,
            connection: None,
            entries: Vec::new(),
            more: false,
            selected: None,
            reading: None,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
        };
        this.read(Duration::ZERO, cx);
        this
    }
}

impl History {
    fn filter(&self, before: Option<i64>, limit: u32, cx: &App) -> HistoryFilter {
        HistoryFilter {
            connection_id: self.connection,
            text: self.search.read(cx).value().trim().to_owned(),
            before,
            limit,
        }
    }

    /// Reads the list anew, as long as it is now.
    fn read(&mut self, after: Duration, cx: &mut Context<Self>) {
        self.reading = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(after).await;
            let reply = this.read_with(cx, |this, cx| {
                let limit = PAGE.max(this.entries.len() as u32);
                let filter = this.filter(None, limit, cx);
                (limit, State::global(cx).store.history().list(filter))
            });
            let Ok((limit, reply)) = reply else { return };
            let entries = reply.recv().await;
            let _ = this.update(cx, |this, cx| {
                this.entries.clear();
                this.add(entries, limit, cx);
            });
        }));
    }

    fn read_more(&mut self, cx: &mut Context<Self>) {
        let Some((last, _)) = self.entries.last() else {
            return;
        };
        if !self.more || self.reading.is_some() {
            return;
        }
        let filter = self.filter(Some(last.id), PAGE, cx);
        let reply = State::global(cx).store.history().list(filter);
        self.reading = Some(cx.spawn(async move |this, cx| {
            let entries = reply.recv().await;
            let _ = this.update(cx, |this, cx| this.add(entries, PAGE, cx));
        }));
    }

    fn add(
        &mut self,
        entries: Result<Vec<HistoryEntry>, otterbase_store::StoreError>,
        limit: u32,
        cx: &mut Context<Self>,
    ) {
        self.reading = None;
        match entries {
            Ok(entries) => {
                self.more = entries.len() as u32 == limit;
                let connections = State::global(cx).connections.read(cx);
                let rows = entries.into_iter().map(|entry| {
                    let profile = entry.connection_id.and_then(|id| connections.profile(id));
                    let connection = profile.map_or(&entry.connection, |profile| &profile.name);
                    let row = row(&entry, connection);
                    (entry, row)
                });
                self.entries.extend(rows);
            }
            Err(error) => notices::error("The history can't be read", error.to_string(), cx),
        }
        cx.notify();
    }

    fn selected(&self) -> Option<&HistoryEntry> {
        let id = self.selected?;
        let found = self.entries.iter().find(|(entry, _)| entry.id == id);
        found.map(|(entry, _)| entry)
    }

    fn move_selection(&mut self, by: isize, cx: &mut Context<Self>) {
        let now = self
            .entries
            .iter()
            .position(|(entry, _)| Some(entry.id) == self.selected);
        let last = self.entries.len().saturating_sub(1);
        let next = now.map_or(0, |now| now.saturating_add_signed(by).min(last));
        if let Some((entry, _)) = self.entries.get(next) {
            self.selected = Some(entry.id);
            self.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn act(&self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(entry) = self.selected() {
            act(entry, window, cx);
        }
    }

    fn choose(&mut self, connection: Option<Uuid>, cx: &mut Context<Self>) {
        self.connection = connection;
        self.entries.clear();
        self.read(Duration::ZERO, cx);
    }

    fn rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if range.end + 20 > self.entries.len() {
            self.read_more(cx);
        }
        range
            .filter_map(|ix| {
                let (entry, row) = self.entries.get(ix)?;
                let id = entry.id;
                let select = cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.selected = Some(id);
                    this.focus.focus(window, cx);
                    if event.click_count == 2 {
                        this.act(open, window, cx);
                    }
                    cx.notify();
                });
                let menu_entry = entry.clone();
                let row = ui::statement_row(ix, row, self.selected == Some(id), cx)
                    .on_mouse_down(MouseButton::Left, select)
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _, _, cx| {
                            this.selected = Some(id);
                            cx.notify();
                        }),
                    )
                    .context_menu(move |menu, _, _| {
                        let item = |label: &'static str, act: Act| {
                            let entry = menu_entry.clone();
                            PopupMenuItem::new(label)
                                .on_click(move |_, window, cx| act(&entry, window, cx))
                        };
                        menu.item(item("Insert into the editor", insert))
                            .item(item("Open in a new tab", open))
                            .item(item("Run again", run_again))
                            .separator()
                            .item(item("Copy", copy))
                            .item(item("Delete", delete))
                    });
                Some(row.into_any_element())
            })
            .collect()
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        h_flex()
            .flex_shrink_0()
            .p_1()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Input::new(&self.search)
                    .small()
                    .cleanable(true)
                    .aria_label("Search history"),
            )
            .child(
                ui::button("filter")
                    .icon(IconName::ListFilter)
                    .small()
                    .ghost()
                    .when(self.connection.is_some(), |this| this.primary())
                    .tooltip("Show only one connection")
                    .dropdown_menu(move |mut menu, _, cx| {
                        let current = this.read_with(cx, |this, _| this.connection).ok().flatten();
                        let item = |label: String, id: Option<Uuid>| {
                            let this = this.clone();
                            PopupMenuItem::new(label).checked(current == id).on_click(
                                move |_, _, cx| {
                                    let _ = this.update(cx, |this, cx| this.choose(id, cx));
                                },
                            )
                        };
                        menu = menu.item(item("All connections".into(), None)).separator();
                        for profile in State::global(cx).connections.read(cx).profiles() {
                            menu = menu.item(item(profile.name.clone(), Some(profile.id)));
                        }
                        menu
                    }),
            )
            .child(
                ui::button("clear")
                    .icon(IconName::Trash)
                    .small()
                    .ghost()
                    .disabled(self.entries.is_empty())
                    .tooltip("Clear the history")
                    .on_click(|_, window, cx| confirm_clear(window, cx)),
            )
    }
}

fn row(entry: &HistoryEntry, connection: &str) -> StatementRow {
    let mut details = ui::moment(entry.started);
    details.push_str(&format!(" · {}", ui::duration(entry.elapsed)));
    match (&entry.error, entry.rows) {
        (Some(error), _) => details.push_str(&format!(" · {}", one_line(error))),
        (None, Some(rows)) => {
            details.push_str(&format!(" · {}", ui::count(rows as usize, "row", "rows")));
        }
        (None, None) => {}
    }
    details.push_str(&format!(" · {connection}"));
    StatementRow {
        sql: one_line(&entry.sql).into(),
        details: details.into(),
        failed: entry.error.is_some(),
    }
}

type Act = fn(&HistoryEntry, &mut Window, &mut App);

/// The connection it ran on, if that still exists.
fn connection_of(entry: &HistoryEntry, cx: &App) -> Option<Uuid> {
    let connections = State::global(cx).connections.read(cx);
    entry
        .connection_id
        .filter(|id| connections.profile(*id).is_some())
}

fn insert(entry: &HistoryEntry, window: &mut Window, cx: &mut App) {
    match shell::active::<QueryEditor>(cx) {
        Some(editor) => editor.update(cx, |editor, cx| editor.insert(&entry.sql, window, cx)),
        None => open(entry, window, cx),
    }
}

fn open(entry: &HistoryEntry, window: &mut Window, cx: &mut App) {
    query::open(&entry.sql, connection_of(entry, cx), window, cx);
}

/// Whether this is all of the statement. The log hides passwords and cuts off
/// very long texts, and running what is left would do something else.
fn is_complete(sql: &str) -> bool {
    !sql.contains("***") && !sql.ends_with(" …")
}

/// In a new tab with the same connection, never on another server.
fn run_again(entry: &HistoryEntry, window: &mut Window, cx: &mut App) {
    if !is_complete(&entry.sql) {
        open(entry, window, cx);
        let text = "The history hides passwords and cuts off long statements. \
                    Complete it, then run it.";
        return notices::info("This statement isn't complete", text, cx);
    }
    let Some(connection) = connection_of(entry, cx) else {
        let text = "Open the statement in a new tab and choose another connection there.";
        return notices::info("Its connection is gone", text, cx);
    };
    let editor = query::open(&entry.sql, Some(connection), window, cx);
    editor.update(cx, |editor, cx| editor.run_part(query::What::All, cx));
}

fn copy(entry: &HistoryEntry, _: &mut Window, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(entry.sql.clone()));
}

fn delete(entry: &HistoryEntry, _: &mut Window, cx: &mut App) {
    let reply = State::global(cx).store.history().delete(entry.id);
    notices::report(reply, cx);
    changed(cx);
}

fn confirm_clear(window: &mut Window, cx: &mut App) {
    window.open_alert_dialog(cx, |alert, _, _| {
        alert
            .title("Clear the history?")
            .description("All statements in it are deleted, of every connection.")
            .ok_text("Clear")
            .ok_variant(ButtonVariant::Danger)
            .show_cancel(true)
            .on_ok(|_, _, cx| {
                let reply = State::global(cx).store.history().clear();
                notices::report(reply, cx);
                changed(cx);
                true
            })
    });
}

impl Focusable for History {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for History {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = match self.search.read(cx).value().is_empty() && self.connection.is_none() {
            _ if self.reading.is_some() => "",
            true => "Statements you run appear here.",
            false => "Nothing found.",
        };
        let selected = self.selected();
        let has_selection = selected.is_some();
        let details =
            selected.map(|entry| ui::statement_details(&entry.sql, entry.error.as_deref(), cx));
        let button = |id: &'static str, label: &'static str, act: Act, cx: &mut Context<Self>| {
            ui::button(id)
                .label(label)
                .small()
                .disabled(!has_selection)
                .on_click(cx.listener(move |this, _, window, cx| this.act(act, window, cx)))
        };
        v_flex()
            .size_full()
            .child(self.header(cx))
            .child(
                div()
                    .track_focus(&self.focus)
                    .flex_1()
                    .min_h_0()
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        match event.keystroke.key.as_str() {
                            "up" => this.move_selection(-1, cx),
                            "down" => this.move_selection(1, cx),
                            "enter" => this.act(insert, window, cx),
                            _ => return,
                        }
                        cx.stop_propagation();
                    }))
                    .when(self.entries.is_empty(), |this| {
                        this.p_4()
                            .text_sm()
                            .text_center()
                            .text_color(cx.theme().muted_foreground)
                            .child(empty)
                    })
                    .when(!self.entries.is_empty(), |this| {
                        let rows = cx.processor(|this, range, _, cx| this.rows(range, cx));
                        this.child(
                            uniform_list("history", self.entries.len(), rows)
                                .track_scroll(&self.scroll)
                                .size_full(),
                        )
                    }),
            )
            .children(details)
            .child(
                h_flex()
                    .flex_shrink_0()
                    .p_1()
                    .gap_1()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(button("insert", "Insert", insert, cx))
                    .child(button("open", "Open", open, cx))
                    .child(button("again", "Run again", run_again, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use gpui_kit::TestAppContext;
    use otterbase_core::{LogEntry, Origin};
    use otterbase_store::{HistoryFilter, Store};

    use super::{delete, insert, is_complete, row, run_again};
    use crate::{features::query::QueryEditor, registry::commands, shell, tests::TestApp};

    #[test]
    fn hidden_and_cut_statements_are_not_complete() {
        assert!(is_complete("select '*'"));
        assert!(!is_complete("alter role a password '***'"));
        assert!(!is_complete("insert into a values (1 …"));
    }

    #[gpui_kit::test]
    fn entries_can_be_used_and_deleted(cx: &mut TestAppContext) {
        let store = Store::in_memory();
        let entry = LogEntry {
            session: 1,
            profile: None,
            connection: "me@host/shop".into(),
            origin: Origin::User,
            sql: "select 1\nfrom a".into(),
            started: SystemTime::now(),
            elapsed: Duration::from_millis(12),
            rows: Some(3),
            error: None,
        };
        drop(store.history().add(&entry));
        let mut app = TestApp::start(store.clone(), cx);
        app.update(|window, cx| commands::run("history", window, cx));
        let list = || {
            let list = store.history().list(HistoryFilter::default());
            list.recv_blocking().unwrap()
        };
        let entry = list().remove(0);
        let shown = row(&entry, &entry.connection);
        assert_eq!(shown.sql, "select 1 from a");
        assert!(shown.details.ends_with("12 ms · 3 rows · me@host/shop"));

        // Without a tab in front it opens one, otherwise it adds to that.
        app.update(|window, cx| insert(&entry, window, cx));
        app.update(|window, cx| insert(&entry, window, cx));
        let text = app.update(|_, cx| {
            let editor = shell::active::<QueryEditor>(cx).unwrap();
            editor.read(cx).editor.read(cx).value().to_string()
        });
        assert_eq!(text.matches("select 1").count(), 2);

        // Its connection is gone, so it doesn't run on another one.
        app.update(|window, cx| run_again(&entry, window, cx));
        let tabs = app.store.documents().list();
        assert!(tabs.recv_blocking().unwrap().len() <= 1);

        // Without its password it only opens.
        let mut hidden = entry.clone();
        hidden.sql = "alter role a password '***'".into();
        app.update(|window, cx| run_again(&hidden, window, cx));
        app.update(|_, cx| {
            let editor = shell::active::<QueryEditor>(cx).unwrap();
            assert_eq!(editor.read(cx).editor.read(cx).value(), hidden.sql);
            assert!(!editor.read(cx).is_running(cx));
        });

        app.update(|window, cx| delete(&entry, window, cx));
        assert!(list().is_empty());
    }
}
