use std::{ops::Range, time::Duration};

use gpui_kit::{
    assets::IconName,
    base::dock::DockPlacement,
    component::{
        Icon, WindowExt as _,
        button::ButtonVariant,
        h_flex,
        input::{InputEvent, InputState},
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_store::{HistoryEntry, HistoryFilter};
use uuid::Uuid;

use super::{Changes, changed, log::StatementLog};
use crate::{
    features::query::{self, QueryEditor, one_line},
    registry::Tool,
    shell,
    state::{
        State,
        notices::{self, Level, Notice},
    },
    ui::{self, ActiveLook as _, Letters as _, StatementRow, size},
};

/// Entries read at once. More follow at the end of the list.
const PAGE: u32 = 200;
/// How long typing pauses before the search starts.
const SEARCH_AFTER: Duration = Duration::from_millis(150);

/// What the panel shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum View {
    /// Kept for good.
    #[default]
    Mine,
    /// What Otterbase sent by itself as well, since it started.
    Everything,
    Notices,
}

impl View {
    const ALL: [Self; 3] = [Self::Mine, Self::Everything, Self::Notices];

    fn title(self) -> &'static str {
        match self {
            Self::Mine => "Statements I ran",
            Self::Everything => "Everything",
            Self::Notices => "Notices",
        }
    }
}

pub struct History {
    pub(super) view: View,
    /// Made once somebody wants to see it.
    log: Option<Entity<StatementLog>>,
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
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
        cx.subscribe(&search, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.look_for(cx);
            }
        })
        .detach();
        let notices = State::global(cx).notices.clone();
        cx.subscribe(&notices, |_, _, _: &Notice, cx| cx.notify())
            .detach();
        cx.observe_global::<Changes>(|this, cx| this.read(Duration::ZERO, cx))
            .detach();
        let mut this = Self {
            view: View::default(),
            log: None,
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
    pub fn show(&mut self, view: View, cx: &mut Context<Self>) {
        self.view = view;
        if view == View::Everything && self.log.is_none() {
            self.log = Some(cx.new(StatementLog::new));
        }
        self.look_for(cx);
        cx.notify();
    }

    fn look_for(&mut self, cx: &mut Context<Self>) {
        match (self.view, &self.log) {
            (View::Mine, _) => self.read(SEARCH_AFTER, cx),
            (View::Everything, Some(log)) => {
                let text = self.search.read(cx).value();
                log.update(cx, |log, cx| log.look_for(&text, cx));
            }
            _ => cx.notify(),
        }
    }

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

    fn bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        let is_mine = self.view == View::Mine;
        let can_clear = match (self.view, &self.log) {
            (View::Mine, _) => !self.entries.is_empty(),
            (View::Everything, _) => true,
            (View::Notices, _) => false,
        };
        let has_selection = is_mine && self.selected().is_some();
        let act = |id: &'static str, label: &'static str, act: Act, cx: &mut Context<Self>| {
            ui::ghost_button(id, label)
                .on_click(cx.listener(move |this, _, window, cx| this.act(act, window, cx)))
        };
        ui::bar()
            .child(
                div()
                    .flex_shrink_0()
                    .px(size(2.))
                    .part_title()
                    .child("History"),
            )
            .child(ui::segments(
                "history-view",
                View::ALL.map(View::title),
                View::ALL.iter().position(|view| *view == self.view),
                move |ix, _, cx| {
                    let _ = this.update(cx, |this, cx| this.show(View::ALL[ix], cx));
                },
            ))
            .child(
                div()
                    .w(size(220.))
                    .flex_shrink(1.)
                    .min_w(size(80.))
                    .child(ui::search_field(&self.search, cx).aria_label("Filter the history")),
            )
            .when(is_mine, |bar| bar.child(self.connections(cx)))
            .child(ui::gap())
            .when(has_selection, |bar| {
                bar.child(act("insert", "Insert", insert, cx)).child(act(
                    "again",
                    "Run again",
                    run_again,
                    cx,
                ))
            })
            .children(
                self.log
                    .clone()
                    .filter(|_| self.view == View::Everything)
                    .map(|log| {
                        ui::menus::more_button(
                            "log-more",
                            move |_, cx| StatementLog::more(&log, cx),
                            cx,
                        )
                    }),
            )
            .when(can_clear, |bar| {
                bar.child(
                    ui::icon_button("clear", IconName::Trash, "Clear the history", cx).on_click(
                        cx.listener(|this, _, window, cx| match (this.view, &this.log) {
                            (View::Everything, Some(log)) => {
                                log.update(cx, |log, cx| log.clear(cx));
                            }
                            _ => confirm_clear(window, cx),
                        }),
                    ),
                )
            })
    }

    fn connections(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        let connections = State::global(cx).connections.read(cx);
        let chosen = self.connection.and_then(|id| connections.profile(id));
        let chosen = chosen.map_or("All connections".into(), |profile| profile.name.clone());
        ui::select_button("history-connection", chosen, cx)
            .tooltip("Show only one connection")
            .dropdown_menu(move |mut menu, _, cx| {
                let current = this.read_with(cx, |this, _| this.connection).ok().flatten();
                let item = |label: String, id: Option<Uuid>| {
                    let this = this.clone();
                    PopupMenuItem::new(label)
                        .checked(current == id)
                        .on_click(move |_, _, cx| {
                            let _ = this.update(cx, |this, cx| this.choose(id, cx));
                        })
                };
                menu = menu.item(item("All connections".into(), None)).separator();
                for profile in State::global(cx).connections.read(cx).profiles() {
                    menu = menu.item(item(profile.name.clone(), Some(profile.id)));
                }
                menu
            })
    }

    fn mine(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.entries.is_empty() {
            let is_whole = self.search.read(cx).value().is_empty() && self.connection.is_none();
            let text = match is_whole {
                _ if self.reading.is_some() => "",
                true => "Statements you run appear here.",
                false => "Nothing found.",
            };
            return nothing(text, cx).into_any_element();
        }
        let selected = self.selected();
        let details =
            selected.map(|entry| ui::statement_details(&entry.sql, entry.error.as_deref(), cx));
        let rows = cx.processor(|this, range, _, cx| this.rows(range, cx));
        v_flex()
            .size_full()
            .child(ui::statement_head(false, cx))
            .child(
                div().flex_1().min_h_0().child(
                    uniform_list("history", self.entries.len(), rows)
                        .track_scroll(&self.scroll)
                        .size_full(),
                ),
            )
            .children(details)
            .into_any_element()
    }

    fn notices(&self, cx: &App) -> AnyElement {
        let text = self.search.read(cx).value().trim().to_lowercase();
        let fits = |notice: &&Notice| {
            let contains = |field: &str| field.to_lowercase().contains(&text);
            contains(&notice.title) || contains(&notice.message)
        };
        let recent = State::global(cx).notices.read(cx).recent().filter(fits);
        let rows: Vec<_> = recent
            .enumerate()
            .map(|(ix, notice)| notice_row(ix, notice, cx))
            .collect();
        if rows.is_empty() {
            return nothing("What Otterbase told you appears here.", cx).into_any_element();
        }
        v_flex()
            .id("notices")
            .size_full()
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }
}

/// Instead of the rows, as long as there are none.
pub(super) fn nothing(text: &'static str, cx: &App) -> Div {
    h_flex()
        .size_full()
        .p(size(16.))
        .justify_center()
        .body()
        .text_color(cx.look().quiet)
        .child(text)
}

fn notice_row(ix: usize, notice: &Notice, cx: &App) -> impl IntoElement + use<> {
    let look = cx.look();
    let (icon, color) = match notice.level {
        Level::Info => (IconName::Info, look.info),
        Level::Error => (IconName::TriangleAlert, look.danger),
    };
    let text = format!("{}\n{}", notice.title, notice.message);
    ui::list_row(ix, false, cx)
        .flex_shrink_0()
        .items_start()
        .py(size(7.))
        .child(
            Icon::new(icon)
                .size(size(16.))
                .mt(size(2.))
                .text_color(color),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(notice.title.clone())
                .when(!notice.message.is_empty(), |it| {
                    it.child(
                        div()
                            .small_text()
                            .text_color(look.quiet)
                            .child(notice.message.clone()),
                    )
                }),
        )
        .child(
            div()
                .flex_shrink_0()
                .small_text()
                .text_color(look.quiet)
                .child(ui::moment(notice.at)),
        )
        .child(ui::copy_button(("copy-notice", ix), text.trim_end().into()))
}

fn row(entry: &HistoryEntry, connection: &str) -> StatementRow {
    let rows = entry.rows.map(|rows| ui::grouped(rows as usize));
    StatementRow {
        time: ui::moment(entry.started).into(),
        connection: connection.to_owned().into(),
        took: ui::duration(entry.elapsed).into(),
        rows: match entry.error.is_some() {
            true => "Failed".into(),
            false => rows.unwrap_or_default().into(),
        },
        sql: one_line(&entry.sql).into(),
        from: None,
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
        let body = match (self.view, self.log.clone()) {
            (View::Everything, Some(log)) => log.into_any_element(),
            (View::Notices, _) => self.notices(cx),
            _ => self.mine(cx),
        };
        v_flex().size_full().child(self.bar(cx)).child(
            div()
                .track_focus(&self.focus)
                .flex_1()
                .min_h_0()
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if this.view != View::Mine {
                        return;
                    }
                    match event.keystroke.key.as_str() {
                        "up" => this.move_selection(-1, cx),
                        "down" => this.move_selection(1, cx),
                        "enter" => this.act(insert, window, cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                }))
                .child(body),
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
        assert_eq!((&*shown.took, &*shown.rows), ("12 ms", "3"));
        assert_eq!(shown.connection, "me@host/shop");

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
