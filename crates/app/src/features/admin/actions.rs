use gpui_kit::{
    component::{ActiveTheme as _, WindowExt as _, button::ButtonVariant, h_flex, v_flex},
    prelude::*,
    *,
};
use otterbase_core::{Connection, QueryError, Rows, Session};
use uuid::Uuid;

use crate::{
    guard,
    state::{State, notices},
    ui,
};

/// Runs statements on a session of their own, after the guard had a look at
/// them. Several run in one transaction, so that all of them count or none, if
/// the server can do that. `None` if the user declined.
pub async fn change(
    connection: &Connection,
    statements: &[String],
    cx: &mut AsyncApp,
) -> Result<Option<Rows>, QueryError> {
    let sql = statements.join(";\n");
    let id = connection.profile().id;
    if !cx.update(|cx| guard::allows(id, &sql, cx)).await {
        return Ok(None);
    }
    let closed = || QueryError::new("The connection was closed.");
    let session = connection.open_session().recv().await;
    let session = session.map_err(|_| closed())?;
    let session = session.map_err(|error| QueryError::new(error.message))?;
    if statements.len() < 2 {
        return session.fetch(&sql).await.map(Some);
    }
    if !connection.capabilities().transactional_ddl {
        return one_by_one(&session, statements).await.map(Some);
    }
    // If one fails, the transaction ends with the session.
    let rows = session.fetch(&format!("begin;\n{sql};\ncommit")).await?;
    Ok(Some(rows))
}

/// Each of them counts at once, so whoever reads of a failure has to know how
/// far this came.
async fn one_by_one(session: &Session, statements: &[String]) -> Result<Rows, QueryError> {
    let mut rows = Rows::default();
    for (ix, sql) in statements.iter().enumerate() {
        rows = session.fetch(sql).await.map_err(|mut error| {
            let count = statements.len();
            error.message = match ix {
                0 => format!(
                    "{} None of the {count} statements counts.",
                    ended(&error.message)
                ),
                1 => format!(
                    "{} The first of the {count} statements already ran, and stays.",
                    ended(&error.message)
                ),
                _ => format!(
                    "{} The first {ix} of the {count} statements already ran, and stay.",
                    ended(&error.message)
                ),
            };
            error
        })?;
    }
    Ok(rows)
}

fn ended(message: &str) -> String {
    match message.trim_end() {
        text if text.ends_with(['.', '!', '?']) => text.to_owned(),
        text => format!("{text}."),
    }
}

/// How several statements count, for the previews of them.
pub fn how_they_count(connection: &Connection) -> &'static str {
    match connection.capabilities().transactional_ddl {
        true => "in one transaction",
        false => "each takes effect at once",
    }
}

/// Does the same from a view, tells the user if it failed, and calls `done` if
/// it worked.
pub fn run(
    title: &'static str,
    connection: Connection,
    statements: Vec<String>,
    cx: &mut App,
    done: impl FnOnce(Rows, &mut App) + 'static,
) {
    cx.spawn(async move |cx| {
        let result = change(&connection, &statements, cx).await;
        cx.update(|cx| match result {
            Ok(Some(rows)) => done(rows, cx),
            Ok(None) => {}
            Err(error) => notices::error(title, error.to_string(), cx),
        });
    })
    .detach();
}

/// A question before something that can't be taken back.
pub struct Question {
    pub title: SharedString,
    pub text: SharedString,
    /// What is about to stop or change, such as a statement.
    pub code: Option<SharedString>,
    pub yes: &'static str,
}

impl Question {
    pub fn ask(
        self,
        connection: Uuid,
        yes: impl Fn(&mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut App,
    ) {
        let connections = State::global(cx).connections.read(cx);
        let environment = connections.profile(connection);
        let environment = environment.map(|profile| (profile.name.clone(), profile.environment));
        let yes = std::rc::Rc::new(yes);
        window.open_alert_dialog(cx, move |alert, _, cx| {
            let yes = yes.clone();
            let theme = cx.theme();
            let place = environment.as_ref().map(|(name, environment)| {
                h_flex()
                    .gap_2()
                    .text_sm()
                    .child(name.clone())
                    .children(ui::environment_tag(*environment, cx))
            });
            let code = self.code.clone().map(|code| ui::code_block(code, cx));
            alert
                .title(self.title.clone())
                .child(
                    v_flex()
                        .gap_3()
                        .children(place)
                        .child(
                            div()
                                .text_sm()
                                .text_color(theme.muted_foreground)
                                .child(self.text.clone()),
                        )
                        .children(code),
                )
                .ok_text(self.yes)
                .ok_variant(ButtonVariant::Danger)
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    yes(window, cx);
                    true
                })
        });
        ui::hold_focus(window, cx);
    }
}

/// `12 s`, `3 min`, `2 h 5 min`, `4 d`: seconds as a length that is read at a
/// glance.
pub fn age(seconds: f64) -> String {
    let whole = seconds.max(0.) as u64;
    match whole {
        0 => format!("{:.0} ms", seconds.max(0.) * 1000.),
        1..60 => format!("{whole} s"),
        60..3600 => format!("{} min {} s", whole / 60, whole % 60),
        3600..86400 => format!("{} h {} min", whole / 3600, whole % 3600 / 60),
        _ => format!("{} d {} h", whole / 86400, whole % 86400 / 3600),
    }
}
