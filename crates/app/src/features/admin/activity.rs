use std::rc::Rc;

use gpui_kit::{
    assets::IconName,
    component::{
        button::Button,
        h_flex,
        input::{InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        table::TableEvent,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::admin::{
    Activity, LockRow, ServerSession, SessionState, WantedLock, lock_tree,
};

use super::{
    Section,
    actions::{Question, age, change},
    locks, open,
    poll::Poll,
    server::{Link, Server},
    view::interval,
};
use crate::{
    features::query,
    state::notices,
    ui::{
        self, ActiveLook as _, Letters as _, Record, RecordColumn, RecordTable,
        RecordTableExt as _, Scene, menus::Entry, record_table, record_view, size,
    },
};

/// After this many seconds, a statement or an open transaction is worth a
/// look.
const LONG: f64 = 60.;

/// Everyone on the server, as a list or as the tree of who waits for whom.
pub struct ActivityView {
    pub(super) server: Entity<Server>,
    poll: Poll,
    pub(super) activity: Rc<Activity>,
    pub(super) locks: Rc<Vec<LockRow>>,
    pub shows_locks: bool,
    pub(super) table: RecordTable<ServerSession>,
    /// What those that wait want.
    wanted: RecordTable<Wanted>,
    search: Entity<InputState>,
    which: Which,
    pub(super) selected_lock: Option<i64>,
    pub(super) scroll: ScrollHandle,
}

/// Who is in the list.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Which {
    only_busy: bool,
    /// Also the parts of the server itself.
    with_server: bool,
}

impl Which {
    fn fits(self, session: &ServerSession) -> bool {
        (session.is_client || self.with_server)
            && (session.state != SessionState::Idle || !self.only_busy)
    }
}

/// A lock that a session waits for.
struct Wanted(ServerSession);

impl Record for Wanted {
    fn key(&self) -> u64 {
        self.0.key()
    }

    fn columns() -> Vec<RecordColumn<Self>> {
        fn wanted(it: &Wanted) -> Option<&WantedLock> {
            it.0.wanted.as_ref()
        }
        vec![
            RecordColumn::new("Session", 90., |it: &Self| it.0.id.to_string())
                .number(|it| Some(it.0.id as f64)),
            RecordColumn::new("User", 150., |it: &Self| it.0.user.clone()),
            RecordColumn::new("Object", 320., |it: &Self| {
                wanted(it)
                    .map(|lock| lock.object.clone())
                    .unwrap_or_default()
            }),
            RecordColumn::new("Kind", 220., |it: &Self| {
                wanted(it).map(|lock| lock.mode.clone()).unwrap_or_default()
            }),
            RecordColumn::new("Waits for", 170., |it: &Self| waits_for(&it.0))
                .color(|_, cx| Some(cx.look().danger)),
            RecordColumn::new("For", 90., |it: &Self| {
                waiting(&it.0).map(age).unwrap_or_default()
            })
            .number(|it| waiting(&it.0)),
        ]
    }
}

/// For how many seconds it has been waiting.
fn waiting(session: &ServerSession) -> Option<f64> {
    let wanted = session.wanted.as_ref().and_then(|wanted| wanted.waiting);
    wanted.or(session.statement_age)
}

fn state_color(session: &ServerSession, cx: &App) -> Hsla {
    let look = cx.look();
    match session.state {
        _ if !session.blocked_by.is_empty() => look.danger,
        SessionState::Active => look.success,
        SessionState::IdleInTransaction | SessionState::FailedTransaction => look.warning,
        SessionState::Idle | SessionState::Unknown => look.quiet,
    }
}

fn state_name(session: &ServerSession) -> &'static str {
    match session.blocked_by.is_empty() {
        true => session.state.name(),
        false => "blocked",
    }
}

/// Whether it does this for suspiciously long.
fn is_long(session: &ServerSession) -> bool {
    let is_open = !matches!(session.state, SessionState::Idle | SessionState::Unknown);
    is_open && session.is_client && session.duration().is_some_and(|seconds| seconds >= LONG)
}

impl Record for ServerSession {
    fn key(&self) -> u64 {
        ui::record_key((self.id, &self.started))
    }

    fn columns() -> Vec<RecordColumn<Self>> {
        vec![
            RecordColumn::new("Id", 70., |session: &Self| session.id.to_string())
                .number(|session| Some(session.id as f64)),
            RecordColumn::new("User", 120., |session: &Self| session.user.clone()),
            RecordColumn::new("Database", 110., |session: &Self| session.database.clone()),
            RecordColumn::new("Application", 130., |session: &Self| {
                match session.is_client {
                    true => session.application.clone(),
                    false => session.kind.clone(),
                }
            }),
            RecordColumn::new("State", 160., |session: &Self| {
                state_name(session).to_owned()
            })
            .draw(|session, cx| {
                // The parts of the server itself have none.
                if state_name(session).is_empty() {
                    return div().into_any_element();
                }
                h_flex()
                    .gap(size(8.))
                    .child(
                        div()
                            .size(size(8.))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(state_color(session, cx)),
                    )
                    .child(div().truncate().child(state_name(session)))
                    .into_any_element()
            }),
            RecordColumn::new("Waits for", 130., waits_for)
                .color(|session, cx| (!session.blocked_by.is_empty()).then_some(cx.look().danger)),
            RecordColumn::new("For", 70., |session: &Self| {
                session.duration().map(age).unwrap_or_default()
            })
            .number(ServerSession::duration)
            .color(|session, cx| is_long(session).then_some(cx.look().warning)),
            RecordColumn::new("Statement", 420., |session: &Self| {
                session.statement.clone().unwrap_or_default()
            })
            .code()
            .color(|session, cx| {
                // The last one, which is over.
                let is_over = session.state != SessionState::Active;
                is_over.then_some(cx.look().quiet)
            }),
            RecordColumn::new("Client", 120., |session: &Self| session.client.clone()),
        ]
    }
}

fn waits_for(session: &ServerSession) -> String {
    if session.blocked_by.is_empty() {
        return session.wait.clone().unwrap_or_default();
    }
    let ids: Vec<_> = session.blocked_by.iter().map(i64::to_string).collect();
    match ids.as_slice() {
        [one] => format!("session {one}"),
        many => format!("sessions {}", many.join(", ")),
    }
}

impl ActivityView {
    pub fn new(server: Entity<Server>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter sessions"));
        cx.subscribe(&search, |this, search, event, cx| {
            if matches!(event, InputEvent::Change) {
                let text = search.read(cx).value();
                this.table.set_text(&text, cx);
                cx.notify();
            }
        })
        .detach();
        let this = cx.weak_entity();
        let table = record_table(
            move |session: &ServerSession, menu, window, cx| match this.upgrade() {
                Some(this) => {
                    let entries = this.read(cx).entries(session);
                    ui::menus::fill(menu, entries, window, cx)
                }
                None => menu,
            },
            window,
            cx,
        );
        cx.subscribe(&table, |_, _, event, cx| {
            if matches!(event, TableEvent::SelectRow(_) | TableEvent::ClearSelection) {
                cx.notify();
            }
        })
        .detach();
        table.set_filter(|session| Which::default().fits(session), cx);
        let this = cx.weak_entity();
        let wanted = record_table(
            move |wanted: &Wanted, menu, window, cx| match this.upgrade() {
                Some(this) => {
                    let entries = this.read(cx).entries(&wanted.0);
                    ui::menus::fill(menu, entries, window, cx)
                }
                None => menu,
            },
            window,
            cx,
        );
        cx.subscribe(&wanted, |this, wanted, event, cx| {
            if matches!(event, TableEvent::SelectRow(_)) {
                this.selected_lock = wanted.selected(cx).map(|wanted| wanted.0.id);
                cx.notify();
            }
        })
        .detach();
        Self {
            server,
            poll: Poll::default(),
            activity: Rc::default(),
            locks: Rc::default(),
            shows_locks: false,
            table,
            wanted,
            search,
            which: Which::default(),
            selected_lock: None,
            scroll: ScrollHandle::new(),
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.poll.restart();
        cx.notify();
    }

    #[cfg(test)]
    pub fn activity(&self) -> &Activity {
        &self.activity
    }

    fn got(&mut self, activity: Activity, cx: &mut Context<Self>) {
        self.locks = Rc::new(lock_tree(&activity.sessions));
        self.table.set_rows(activity.sessions.clone(), cx);
        let sessions = activity.sessions.iter();
        let waiting = sessions.filter(|session| !session.blocked_by.is_empty());
        self.wanted
            .set_rows(waiting.cloned().map(Wanted).collect(), cx);
        self.activity = Rc::new(activity);
    }

    fn show_only(&mut self, which: Which, cx: &mut Context<Self>) {
        self.which = which;
        self.table
            .set_filter(move |session| which.fits(session), cx);
        cx.notify();
    }

    /// What the menu of a session offers.
    fn entries(&self, session: &ServerSession) -> Vec<Entry> {
        let act = |label: &'static str, group: &'static str, act: Act| {
            let (session, server) = (session.clone(), self.server.clone());
            Entry::new(label, group, move |window, cx| {
                act(&server, session.clone(), window, cx);
            })
        };
        let mut entries = Vec::new();
        if session.statement.is_some() {
            entries.push(act("Open statement in editor", "statement", open_statement));
            entries.push(act("Copy statement", "statement", copy_statement));
        }
        if can_cancel(session) {
            entries.push(act("Cancel statement…", "session", cancel));
        }
        if can_end(session) {
            entries.push(act("End session…", "session", end).danger());
        }
        entries
    }

    /// Who the buttons and the panel at the bottom are about.
    fn selected(&self, cx: &App) -> Option<ServerSession> {
        if self.shows_locks {
            let id = self.selected_lock?;
            let mut sessions = self.activity.sessions.iter();
            return sessions.find(|session| session.id == id).cloned();
        }
        self.table.selected(cx).cloned()
    }

    fn details(&self, session: ServerSession, cx: &App) -> impl IntoElement + use<> {
        let look = cx.look();
        let fact = |name: &'static str, value: String| {
            (!value.is_empty()).then(|| {
                h_flex()
                    .gap(size(5.))
                    .child(div().text_color(look.quiet).child(name))
                    .child(value)
            })
        };
        let wanted = session.wanted.as_ref().map(|wanted| {
            let waiting = wanted.waiting.map(|time| format!(", for {}", age(time)));
            let waiting = waiting.unwrap_or_default();
            format!("{} on {}{waiting}", wanted.mode, wanted.object)
        });
        let facts = [
            fact("connected", session.age.map(age).unwrap_or_default()),
            fact(
                "in transaction",
                session.transaction_age.map(age).unwrap_or_default(),
            ),
            fact("waits for", waits_for(&session)),
            fact("wants", wanted.unwrap_or_default()),
        ];
        let id = self.server.read(cx).id;
        ui::card(cx)
            .flex_shrink_0()
            .m(size(12.))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_x(size(16.))
                    .body()
                    .child(div().part_title().child(format!("Session {}", session.id)))
                    .children(facts.into_iter().flatten())
                    .when(session.is_own, |this| {
                        this.child(
                            div()
                                .text_color(look.quiet)
                                .child("This is the session that reads this list."),
                        )
                    }),
            )
            .children(session.statement.map(|sql| {
                h_flex()
                    .items_start()
                    .gap(size(6.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(ui::code_block(sql.clone().into(), cx)),
                    )
                    .child(
                        ui::icon_button("open", IconName::SquarePen, "Open in editor", cx)
                            .on_click({
                                let sql = sql.clone();
                                move |_, window, cx| {
                                    query::open(&sql, Some(id), window, cx);
                                }
                            }),
                    )
                    .child(
                        ui::icon_button("copy", IconName::Copy, "Copy", cx).on_click(
                            move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(sql.clone()));
                            },
                        ),
                    )
            }))
    }

    /// Which sessions the list shows. The label says so while it is closed.
    fn which_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let which = self.which;
        let label = match (which.only_busy, which.with_server) {
            (false, false) => "Clients",
            (true, false) => "Busy clients",
            (false, true) => "Clients and server",
            (true, true) => "Busy ones",
        };
        let this = cx.weak_entity();
        ui::select_button("which", label, cx)
            .accessibility_label(label)
            .tooltip("Which sessions are listed")
            .dropdown_menu(move |menu, _, _| {
                let entry = |title: &'static str, is_on: bool, change: fn(&mut Which)| {
                    let this = this.clone();
                    PopupMenuItem::new(title)
                        .checked(is_on)
                        .on_click(move |_, _, cx| {
                            let _ = this.update(cx, |this, cx| {
                                change(&mut this.which);
                                this.show_only(this.which, cx);
                            });
                        })
                };
                menu.item(entry("Only busy ones", which.only_busy, |which| {
                    which.only_busy = !which.only_busy;
                }))
                .item(entry(
                    "With server processes",
                    which.with_server,
                    |which| {
                        which.with_server = !which.with_server;
                    },
                ))
            })
    }

    fn bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let look = *cx.look();
        let id = self.server.read(cx).id;
        let waiting = self.activity.sessions.iter();
        let waiting = waiting
            .filter(|session| !session.blocked_by.is_empty())
            .count();
        let waiting = match waiting {
            0 => "Waiting".into(),
            waiting => format!("Waiting {}", ui::grouped(waiting)),
        };
        let selected = self.selected(cx);
        let button = |button: Button, session: ServerSession, act: Act| {
            let server = self.server.clone();
            button.on_click(move |_, window, cx| act(&server, session.clone(), window, cx))
        };
        let cancelled = selected.clone().filter(can_cancel);
        let ended = selected.filter(can_end);
        let quiet = |text: String| {
            div()
                .min_w_0()
                .truncate()
                .body()
                .text_color(look.quiet)
                .child(text)
        };
        ui::bar()
            .child(ui::segments(
                "sessions-view",
                [SharedString::from("All"), waiting.into()],
                Some(usize::from(self.shows_locks)),
                move |ix, window, cx| {
                    let section = [Section::Sessions, Section::Locks][ix];
                    open(id, section, window, cx);
                },
            ))
            .map(|bar| match self.shows_locks {
                true => bar
                    .child(
                        div()
                            .flex_shrink_0()
                            .mx(size(8.))
                            .part_title()
                            .child("Who waits for whom"),
                    )
                    .child(quiet(locks::summary(&self.locks))),
                false => bar
                    .child(
                        div().w(size(260.)).min_w(size(100.)).child(
                            ui::search_field(&self.search, cx).aria_label("Filter sessions"),
                        ),
                    )
                    .child(self.which_button(cx))
                    .child(quiet(ui::count(
                        self.table.count(cx),
                        "session",
                        "sessions",
                    ))),
            })
            .child(ui::gap())
            .children(cancelled.map(|session| {
                button(
                    ui::plain_button("cancel", "Cancel statement…"),
                    session,
                    cancel,
                )
            }))
            .children(
                ended.map(|session| button(ui::danger_button("end", "End session…"), session, end)),
            )
    }

    fn waiting(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        const ROW: f32 = 34.;
        if self.locks.is_empty() {
            let (title, text) = match self.activity.hides_locks {
                _ if !self.poll.has_read() => return div().into_any_element(),
                true => (
                    "The server doesn't show who waits for a lock",
                    "What would change that stands above.",
                ),
                false => (
                    "Nobody waits for a lock",
                    "As soon as a session blocks another, both appear here.",
                ),
            };
            return ui::empty(Scene::Sleep, title, text).into_any_element();
        }
        let rows = self.wanted.count(cx).min(6) as f32;
        v_flex()
            .size_full()
            .child(div().flex_1().min_h_0().child(self.drawing(window, cx)))
            .child(
                div()
                    .flex_shrink_0()
                    .px(size(20.))
                    .py(size(8.))
                    .part_title()
                    .child("Locks they wait for"),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .h(size(ROW * (rows + 1.) + 8.))
                    .child(record_view(&self.wanted, "Locks they wait for")),
            )
            .into_any_element()
    }
}

type Act = fn(&Entity<Server>, ServerSession, &mut Window, &mut App);

fn can_cancel(session: &ServerSession) -> bool {
    session.state == SessionState::Active && !session.is_own && session.is_client
}

fn can_end(session: &ServerSession) -> bool {
    session.is_client && !session.is_own
}

fn copy_statement(_: &Entity<Server>, session: ServerSession, _: &mut Window, cx: &mut App) {
    if let Some(sql) = session.statement {
        cx.write_to_clipboard(ClipboardItem::new_string(sql));
    }
}

fn open_statement(
    server: &Entity<Server>,
    session: ServerSession,
    window: &mut Window,
    cx: &mut App,
) {
    let id = server.read(cx).id;
    query::open(&session.statement.unwrap_or_default(), Some(id), window, cx);
}

pub fn cancel(server: &Entity<Server>, session: ServerSession, window: &mut Window, cx: &mut App) {
    let question = Question {
        title: format!("Cancel the statement of session {}?", session.id).into(),
        text: "It ends with an error, and its changes are undone. The session stays.".into(),
        code: session.statement.clone().map(Into::into),
        yes: "Cancel statement",
    };
    let sql = |link: &Link, session: &ServerSession| link.admin.cancel_statement(session);
    signal(server, session, question, sql, window, cx);
}

pub fn end(server: &Entity<Server>, session: ServerSession, window: &mut Window, cx: &mut App) {
    let place = match session.application.as_str() {
        "" => session.user.clone(),
        application => format!("{} in {application}", session.user),
    };
    let lost = match session.state {
        SessionState::Idle => "",
        _ => " and what its transaction changed is undone",
    };
    let question = Question {
        title: format!("End session {}?", session.id).into(),
        text: format!("This disconnects {place}{lost}.").into(),
        code: session.statement.clone().map(Into::into),
        yes: "End session",
    };
    let sql = |link: &Link, session: &ServerSession| link.admin.end_session(session);
    signal(server, session, question, sql, window, cx);
}

fn signal(
    server: &Entity<Server>,
    session: ServerSession,
    question: Question,
    sql: fn(&Link, &ServerSession) -> Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(link) = server.read(cx).link().cloned() else {
        return;
    };
    let Some(sql) = sql(&link, &session) else {
        let text = "A prepared transaction has no session. Commit or roll it back with COMMIT \
                    PREPARED or ROLLBACK PREPARED.";
        return notices::info("This can't be ended", text, cx);
    };
    let id = session.id;
    let ask = move |_: &mut Window, cx: &mut App| {
        let (link, sql) = (link.clone(), sql.clone());
        cx.spawn(async move |cx| {
            let answer = match change(&link.connection, &[sql], cx).await {
                Ok(None) => return,
                Ok(Some(rows)) => link.admin.signalled(Ok(rows)),
                Err(error) => link.admin.signalled(Err(error)),
            };
            cx.update(|cx| match answer {
                Ok(Some(true)) => {}
                Ok(None) => notices::info(format!("Session {id} is already gone"), "", cx),
                Ok(Some(false)) => {
                    let text = "The server didn't accept it.";
                    notices::error(format!("Session {id}"), text, cx);
                }
                Err(error) => notices::error("The server refused", error.to_string(), cx),
            });
        })
        .detach();
    };
    let connection = server.read(cx).id;
    question.ask(connection, ask, window, cx);
}

impl Render for ActivityView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let server = self.server.clone();
        let every = interval(cx);
        self.poll.look(
            &server,
            every,
            |this: &mut Self| &mut this.poll,
            async |link| link.admin.activity(&link.session).await,
            Self::got,
            cx,
        );
        let details = self.selected(cx).map(|session| self.details(session, cx));
        v_flex()
            .size_full()
            .children(
                self.poll
                    .error
                    .clone()
                    .map(|error| ui::banner(error, true, cx)),
            )
            .children(
                self.activity
                    .hidden
                    .clone()
                    .map(|text| ui::banner(text, false, cx)),
            )
            .child(self.bar(cx))
            .child(div().flex_1().min_h_0().child(match self.shows_locks {
                true => self.waiting(window, cx),
                false => record_view(&self.table, "Sessions").into_any_element(),
            }))
            .children(details)
    }
}
