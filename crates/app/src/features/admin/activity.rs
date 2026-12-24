use std::rc::Rc;

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{PopupMenu, PopupMenuItem},
        table::TableEvent,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::admin::{Activity, LockRow, ServerSession, SessionState, lock_tree};

use super::{
    actions::{Question, age, change},
    poll::Poll,
    server::{Link, Server},
    view::interval,
};
use crate::{
    features::query,
    state::notices,
    ui::{self, Record, RecordColumn, RecordTable, RecordTableExt as _, record_table, record_view},
};

/// After this many seconds, a statement or an open transaction is worth a
/// look.
const LONG: f64 = 60.;

/// Everyone on the server, as a list or as the tree of who waits for whom.
pub struct ActivityView {
    server: Entity<Server>,
    poll: Poll,
    activity: Rc<Activity>,
    locks: Rc<Vec<LockRow>>,
    pub shows_locks: bool,
    table: RecordTable<ServerSession>,
    search: Entity<InputState>,
    which: Which,
    selected_lock: Option<i64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Which {
    Clients,
    Busy,
    /// Also the parts of the server itself.
    All,
}

impl Which {
    fn fits(self, session: &ServerSession) -> bool {
        match self {
            Self::Clients => session.is_client,
            Self::Busy => session.is_client && session.state != SessionState::Idle,
            Self::All => true,
        }
    }
}

fn state_color(session: &ServerSession, cx: &App) -> Hsla {
    let theme = cx.theme();
    match session.state {
        _ if !session.blocked_by.is_empty() => theme.danger,
        SessionState::Active => theme.success,
        SessionState::IdleInTransaction | SessionState::FailedTransaction => theme.warning,
        SessionState::Idle | SessionState::Unknown => theme.muted_foreground.opacity(0.5),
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
            RecordColumn::new("State", 165., |session: &Self| {
                state_name(session).to_owned()
            })
            .draw(|session, cx| {
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .size_2()
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(state_color(session, cx)),
                    )
                    .child(div().truncate().child(state_name(session)))
                    .into_any_element()
            }),
            RecordColumn::new("For", 90., |session: &Self| {
                session.duration().map(age).unwrap_or_default()
            })
            .number(ServerSession::duration)
            .color(|session, cx| is_long(session).then_some(cx.theme().warning)),
            RecordColumn::new("Waits for", 170., waits_for)
                .color(|session, cx| (!session.blocked_by.is_empty()).then_some(cx.theme().danger)),
            RecordColumn::new("User", 110., |session: &Self| session.user.clone()),
            RecordColumn::new("Database", 110., |session: &Self| session.database.clone()),
            RecordColumn::new("Application", 150., |session: &Self| {
                match session.is_client {
                    true => session.application.clone(),
                    false => session.kind.clone(),
                }
            }),
            RecordColumn::new("Statement", 420., |session: &Self| {
                session.statement.clone().unwrap_or_default()
            })
            .code()
            .color(|session, cx| {
                // The last one, which is over.
                let is_over = session.state != SessionState::Active;
                is_over.then_some(cx.theme().muted_foreground)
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
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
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
            move |session: &ServerSession, menu, _, cx| match this.upgrade() {
                Some(this) => this.read(cx).menu(session, menu),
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
        table.set_filter(|session| Which::Clients.fits(session), cx);
        Self {
            server,
            poll: Poll::default(),
            activity: Rc::default(),
            locks: Rc::default(),
            shows_locks: false,
            table,
            search,
            which: Which::Clients,
            selected_lock: None,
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
        self.activity = Rc::new(activity);
    }

    fn show_only(&mut self, which: Which, cx: &mut Context<Self>) {
        self.which = which;
        self.table
            .set_filter(move |session| which.fits(session), cx);
        cx.notify();
    }

    fn menu(&self, session: &ServerSession, menu: PopupMenu) -> PopupMenu {
        let server = self.server.clone();
        let act =
            |label: &'static str,
             act: fn(&Entity<Server>, ServerSession, &mut Window, &mut App)| {
                let (session, server) = (session.clone(), server.clone());
                PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    act(&server, session.clone(), window, cx);
                })
            };
        let is_running = session.state == SessionState::Active;
        let has_sql = session.statement.is_some();
        menu.item(act("Cancel statement…", cancel).disabled(!is_running || session.is_own))
            .item(act("End session…", end).disabled(session.is_own || !session.is_client))
            .separator()
            .item(act("Open statement in editor", open_statement).disabled(!has_sql))
            .item(act("Copy statement", copy_statement).disabled(!has_sql))
    }

    /// Who the panel at the bottom is about.
    fn selected(&self, cx: &App) -> Option<ServerSession> {
        if self.shows_locks {
            let id = self.selected_lock?;
            let mut sessions = self.activity.sessions.iter();
            return sessions.find(|session| session.id == id).cloned();
        }
        self.table.selected(cx).cloned()
    }

    fn details(&self, session: ServerSession, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let fact = |name: &'static str, value: String| {
            (!value.is_empty()).then(|| {
                h_flex()
                    .gap_1()
                    .child(div().text_color(theme.muted_foreground).child(name))
                    .child(value)
            })
        };
        let wanted = session.wanted.as_ref().map(|wanted| {
            let waiting = wanted.waiting.map(age).unwrap_or_default();
            format!("{} on {} {waiting}", wanted.mode, wanted.object)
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
        let (cancelled, ended) = (session.clone(), session.clone());
        let server = self.server.clone();
        let other = self.server.clone();
        let opened = session.statement.clone();
        let id = self.server.read(cx).id;
        v_flex()
            .flex_shrink_0()
            .p_2()
            .gap_2()
            .border_t_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_3()
                    .text_sm()
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .child(format!("Session {}", session.id)),
                    )
                    .children(facts.into_iter().flatten())
                    .child(div().flex_1())
                    .when(session.is_own, |this| {
                        this.child(
                            div()
                                .text_color(theme.muted_foreground)
                                .child("This is the session that reads this list."),
                        )
                    })
                    .when(!session.is_own && session.is_client, |this| {
                        this.when(session.state == SessionState::Active, |this| {
                            this.child(
                                Button::new("cancel")
                                    .label("Cancel statement…")
                                    .small()
                                    .outline()
                                    .on_click(move |_, window, cx| {
                                        cancel(&server, cancelled.clone(), window, cx);
                                    }),
                            )
                        })
                        .child(
                            Button::new("end")
                                .label("End session…")
                                .small()
                                .outline()
                                .danger()
                                .on_click(move |_, window, cx| {
                                    end(&other, ended.clone(), window, cx);
                                }),
                        )
                    }),
            )
            .children(opened.map(|sql| {
                h_flex()
                    .items_start()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(ui::code_block(sql.clone().into(), cx)),
                    )
                    .child(
                        Button::new("open")
                            .icon(IconName::SquarePen)
                            .xsmall()
                            .ghost()
                            .tooltip("Open in editor")
                            .on_click({
                                let sql = sql.clone();
                                move |_, window, cx| {
                                    query::open(&sql, Some(id), window, cx);
                                }
                            }),
                    )
                    .child(ui::copy_button("copy", sql))
            }))
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let choices = [
            ("clients", "Clients", Which::Clients),
            ("busy", "Busy", Which::Busy),
            ("all", "With server processes", Which::All),
        ];
        let blocked = self.activity.sessions.iter();
        let blocked = blocked
            .filter(|session| !session.blocked_by.is_empty())
            .count();
        h_flex()
            .flex_shrink_0()
            .p_2()
            .gap_2()
            .child(
                div().w(px(280.)).child(
                    Input::new(&self.search)
                        .small()
                        .cleanable(true)
                        .aria_label("Filter sessions"),
                ),
            )
            .children(choices.map(|(id, label, which)| {
                Button::new(id)
                    .label(label)
                    .small()
                    .ghost()
                    .selected(self.which == which)
                    .on_click(cx.listener(move |this, _, _, cx| this.show_only(which, cx)))
            }))
            .child(div().flex_1())
            .when(blocked > 0, |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().danger)
                        .child(format!("{} blocked", ui::grouped(blocked))),
                )
            })
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(ui::count(self.table.count(cx), "session", "sessions")),
            )
    }

    fn lock_row(&self, ix: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let row = self.locks.get(ix)?.clone();
        let session = self.activity.sessions.get(row.session)?.clone();
        let theme = cx.theme();
        let is_root = session.blocked_by.is_empty();
        let what = match &session.wanted {
            _ if row.is_deadlock => "waits for one above: a deadlock".to_owned(),
            Some(wanted) => {
                let waiting = wanted.waiting.or(session.statement_age);
                format!(
                    "waits {} for {} on {}",
                    waiting.map(age).unwrap_or_default(),
                    wanted.mode,
                    wanted.object
                )
            }
            None if is_root => {
                let blocks = ui::count(row.blocks, "session", "sessions");
                let duration = session.duration().map(age).unwrap_or_default();
                format!("blocks {blocks}, {} for {duration}", session.state.name())
            }
            None => "waits".to_owned(),
        };
        let who = [&session.user, &session.database, &session.application];
        let who: Vec<_> = who.into_iter().filter(|part| !part.is_empty()).collect();
        let who = who.into_iter().cloned().collect::<Vec<_>>().join(" · ");
        let (id, server) = (session.id, self.server.clone());
        let sql = session.statement.clone().unwrap_or_default();
        let is_selected = self.selected_lock == Some(id);
        let can_end = session.is_client && !session.is_own;
        Some(
            h_flex()
                .id(ix)
                .w_full()
                .h(px(52.))
                .pl(px(12. + 28. * row.depth as f32))
                .pr_3()
                .gap_2()
                .border_b_1()
                .border_color(theme.border.opacity(0.5))
                .when(is_selected, |this| this.bg(theme.list_active))
                .when(!is_selected, |this| {
                    this.hover(|this| this.bg(theme.list_hover))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected_lock = Some(id);
                    cx.notify();
                }))
                .child(
                    Icon::new(match row.depth {
                        0 => IconName::Lock,
                        _ => IconName::CornerDownRight,
                    })
                    .small()
                    .text_color(match is_root {
                        true => theme.danger,
                        false => theme.muted_foreground,
                    }),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            h_flex()
                                .gap_2()
                                .text_sm()
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(session.id.to_string()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_color(match is_root || row.is_deadlock {
                                            true => theme.danger,
                                            false => theme.foreground,
                                        })
                                        .child(what),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(theme.muted_foreground)
                                        .child(who),
                                ),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .font_family(theme.mono_font_family.clone())
                                .text_color(theme.muted_foreground)
                                .child(query::one_line(&sql)),
                        ),
                )
                .when(is_root && can_end, |this| {
                    this.child(
                        Button::new(("end", ix))
                            .label("End session…")
                            .small()
                            .outline()
                            .danger()
                            .on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                end(&server, session.clone(), window, cx);
                            }),
                    )
                })
                .into_any_element(),
        )
    }

    fn lock_list(&self, cx: &mut Context<Self>) -> AnyElement {
        if !self.locks.is_empty() {
            let rows = cx.processor(|this: &mut Self, range: std::ops::Range<usize>, _, cx| {
                range.filter_map(|ix| this.lock_row(ix, cx)).collect()
            });
            return uniform_list("locks", self.locks.len(), rows)
                .size_full()
                .into_any_element();
        }
        let theme = cx.theme();
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_1()
            .when(self.poll.has_read(), |this| {
                this.child(
                    Icon::new(IconName::LockOpen)
                        .size_6()
                        .text_color(theme.muted_foreground),
                )
                .child(match self.activity.hides_locks {
                    true => "Who waits for a lock isn't shown to you",
                    false => "Nobody waits for a lock",
                })
                .child(div().text_sm().text_color(theme.muted_foreground).child(
                    match self.activity.hides_locks {
                        true => "The server only shows it to users with more privileges.",
                        false => "As soon as a session blocks another, both appear here.",
                    },
                ))
            })
            .into_any_element()
    }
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
            .map(|this| match self.shows_locks {
                true => this.child(div().flex_1().min_h_0().child(self.lock_list(cx))),
                false => this.child(self.toolbar(cx)).child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(record_view(&self.table, "Sessions")),
                ),
            })
            .children(details)
    }
}
