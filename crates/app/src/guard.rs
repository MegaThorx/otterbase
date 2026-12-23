//! Asks before SQL changes something it would be a pity about.
//!
//! Everything that changes data or a schema goes through [`confirm`] first,
//! whether the user wrote the SQL or a feature did.

use std::ops::Range;

use async_channel::{Receiver, Sender, bounded};
use gpui_kit::{
    component::{
        ActiveTheme as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::{DialogAction, DialogClose, DialogFooter},
        h_flex,
        input::{Input, InputState},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Environment,
    dialect::{Risk, risks},
    driver,
};
use uuid::Uuid;

use crate::{shell, state::State, ui};

/// Longer SQL is read on another thread.
const SMALL: usize = 64 * 1024;
/// How many statements the dialog quotes.
const SHOWN: usize = 4;
const SHOWN_CHARS: usize = 300;

type Risks = Vec<(Range<usize>, Risk)>;

/// Calls `run` right away if `sql` may run on this connection without asking.
/// Otherwise it asks the user first, and only calls `run` after a yes.
///
/// On production, every change needs a yes, and one that destroys something
/// needs the name of the connection typed in. On staging, only those that
/// destroy something need a yes. This is a safety net, not a lock: a query can
/// still change data through a function it calls. For a lock there is the
/// read-only mode.
pub fn confirm<T: 'static>(
    this: &mut T,
    connection: Uuid,
    sql: &str,
    cx: &mut Context<T>,
    run: impl FnOnce(&mut T, &mut Context<T>) + 'static,
) {
    let connections = State::global(cx).connections.read(cx);
    let Some(profile) = connections.profile(connection) else {
        return run(this, cx);
    };
    let environment = profile.environment;
    // An open connection keeps the settings it was opened with.
    let open = connections.connection(connection);
    let used = open.map_or(profile, |open| open.profile());
    let read_only = used.params.read_only;
    let dialect = driver::by_id(&profile.params.driver).map(|driver| driver.dialect());
    let (Some(dialect), Environment::Production | Environment::Staging, false) =
        // A read-only session refuses all of it anyway.
        (dialect, environment, read_only)
    else {
        return run(this, cx);
    };
    let name = SharedString::from(profile.name.clone());
    let ask = move |sql: &str, risks: &Risks| Request::new(environment, name, sql, risks);
    if sql.len() <= SMALL {
        let Some(request) = ask(sql, &risks(dialect, sql)) else {
            return run(this, cx);
        };
        let answer = request.show(cx);
        return after(answer, cx, run);
    }
    let sql = sql.to_owned();
    let read = cx.background_spawn(async move {
        let risks = risks(dialect, &sql);
        (sql, risks)
    });
    cx.spawn(async move |this, cx| {
        let (sql, risks) = read.await;
        let _ = this.update(cx, |this, cx| match ask(&sql, &risks) {
            None => run(this, cx),
            Some(request) => {
                let answer = request.show(cx);
                after(answer, cx, run);
            }
        });
    })
    .detach();
}

fn after<T: 'static>(
    answer: Receiver<()>,
    cx: &mut Context<T>,
    run: impl FnOnce(&mut T, &mut Context<T>) + 'static,
) {
    cx.spawn(async move |this, cx| {
        // An error means that the dialog was closed.
        if answer.recv().await.is_ok() {
            let _ = this.update(cx, run);
        }
    })
    .detach();
}

/// What the dialog says.
struct Request {
    environment: Environment,
    name: SharedString,
    title: SharedString,
    /// Why this is more than an ordinary change.
    warnings: Vec<SharedString>,
    statements: Vec<SharedString>,
    /// How many more there are.
    more: usize,
}

impl Request {
    /// `None` if there is nothing to ask.
    fn new(environment: Environment, name: SharedString, sql: &str, risks: &Risks) -> Option<Self> {
        let least = match environment {
            Environment::Production => Risk::Writes,
            _ => Risk::Destroys(otterbase_core::dialect::Destruction::UpdateAll),
        };
        let mut found: Vec<_> = risks.iter().filter(|(_, risk)| *risk >= least).collect();
        if found.is_empty() {
            return None;
        }
        // The worst first, in case not all of them fit.
        found.sort_by_key(|(_, risk)| !matches!(risk, Risk::Destroys(_)));
        let mut warnings: Vec<SharedString> = Vec::new();
        for (_, risk) in &found {
            if let Risk::Destroys(destruction) = risk {
                let warning = destruction.to_string().into();
                if !warnings.contains(&warning) {
                    warnings.push(warning);
                }
            }
        }
        let place = match environment {
            Environment::Production => "production",
            _ => "staging",
        };
        let title = match found.len() {
            1 => format!("Change {place}?"),
            count => format!("Run {count} changes on {place}?"),
        };
        let quote = |(range, _): &&(Range<usize>, Risk)| shorten(&sql[range.clone()]).into();
        Some(Self {
            environment,
            name,
            title: title.into(),
            warnings,
            statements: found.iter().take(SHOWN).map(quote).collect(),
            more: found.len().saturating_sub(SHOWN),
        })
    }

    /// Whether a click is not enough.
    fn wants_name(&self) -> bool {
        self.environment == Environment::Production && !self.warnings.is_empty()
    }

    /// The receiver gets something if the user agrees. Otherwise it closes.
    fn show(self, cx: &mut App) -> Receiver<()> {
        let (yes, answer) = bounded(1);
        // The caller is being updated right now, and may be drawn by this.
        cx.defer(move |cx| {
            let Some(window) = shell::window(cx) else {
                return;
            };
            let _ = window.update(cx, |_, window, cx| self.open(yes, window, cx));
        });
        answer
    }

    fn open(self, yes: Sender<()>, window: &mut Window, cx: &mut App) {
        let wants_name = self.wants_name();
        let form = cx.new(|cx| Confirmation {
            name: cx.new(|cx| InputState::new(window, cx).placeholder(self.name.clone())),
            request: self,
            wrong: false,
        });
        let name = form.read(cx).name.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let (yes, submitted) = (yes.clone(), form.clone());
            dialog
                .title(form.read(cx).request.title.clone())
                .w(px(560.))
                .overlay_closable(false)
                .child(form.clone())
                .footer(
                    DialogFooter::new()
                        .child(DialogClose::new().trigger(|button| button.label("Cancel")))
                        .child(
                            DialogAction::new()
                                .child(Button::new("run-anyway").label("Run anyway").danger()),
                        ),
                )
                .on_ok(move |_, _, cx| {
                    let agreed = submitted.update(cx, |form, cx| form.check(cx));
                    if agreed {
                        let _ = yes.try_send(());
                    }
                    agreed
                })
        });
        // Opening the dialog takes the focus, so this comes after it.
        if wants_name {
            name.update(cx, |name, cx| name.focus(window, cx));
        }
        ui::hold_focus(window, cx);
    }
}

/// One statement on few lines.
fn shorten(sql: &str) -> String {
    match sql.char_indices().nth(SHOWN_CHARS) {
        Some((end, _)) => format!("{}…", &sql[..end]),
        None => sql.to_owned(),
    }
}

struct Confirmation {
    request: Request,
    name: Entity<InputState>,
    wrong: bool,
}

impl Confirmation {
    fn check(&mut self, cx: &mut Context<Self>) -> bool {
        let typed = self.name.read(cx).value();
        self.wrong = self.request.wants_name() && typed.trim() != self.request.name.trim();
        cx.notify();
        !self.wrong
    }
}

impl Render for Confirmation {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, danger) = (theme.muted_foreground, theme.danger);
        let request = &self.request;
        let quoted = request.statements.iter().map(|sql| {
            div()
                .p_2()
                .rounded(theme.radius)
                .bg(theme.muted)
                .font_family(theme.mono_font_family.clone())
                .text_sm()
                .max_h(px(110.))
                .overflow_hidden()
                .child(sql.clone())
        });
        v_flex()
            .gap_3()
            .text_sm()
            .child(
                h_flex()
                    .gap_2()
                    .children(ui::environment_tag(request.environment))
                    .child(div().min_w_0().truncate().child(request.name.clone())),
            )
            .children(
                request
                    .warnings
                    .iter()
                    .map(|warning| div().text_color(danger).child(warning.clone())),
            )
            .children(quoted)
            .when(request.more > 0, |this| {
                let more = ui::count(request.more, "more change", "more changes");
                this.child(div().text_color(muted).child(format!("and {more}")))
            })
            .when(request.wants_name(), |this| {
                this.child(
                    v_flex()
                        .gap_1p5()
                        .child("Type the name of the connection to go on.")
                        .child(Input::new(&self.name).aria_label("Name of the connection"))
                        .when(self.wrong, |this| {
                            this.child(
                                div()
                                    .text_color(danger)
                                    .child("This isn't the name of the connection."),
                            )
                        }),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{Environment, Request, SHOWN_CHARS, driver, risks, shorten};

    fn request(environment: Environment, sql: &str) -> Option<Request> {
        let dialect = driver::by_id("postgres").unwrap().dialect();
        Request::new(environment, "a".into(), sql, &risks(dialect, sql))
    }

    #[test]
    fn asks_more_the_more_is_at_stake() {
        use Environment::{Production, Staging};
        assert!(request(Production, "select 1; begin").is_none());
        assert!(request(Staging, "insert into a values (1)").is_none());
        let write = request(Production, "insert into a values (1)").unwrap();
        assert!(!write.wants_name());
        assert_eq!(write.title, "Change production?");
        let sql = "insert into a values (1); drop table b; drop table c";
        let drops = request(Production, sql).unwrap();
        assert!(drops.wants_name());
        assert_eq!(drops.warnings.len(), 1);
        assert_eq!(drops.statements[0], "drop table b");
        assert!(!request(Staging, sql).unwrap().wants_name());
        let many = "delete from a;".repeat(9);
        assert_eq!(request(Staging, &many).unwrap().more, 5);
    }

    #[test]
    fn long_statements_are_cut_between_characters() {
        let text = shorten(&"🦦".repeat(1000));
        assert_eq!(text.chars().count(), SHOWN_CHARS + 1);
    }
}
