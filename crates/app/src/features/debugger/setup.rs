//! What a server needs before it can debug.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{catalog::Introspect, debug::Readiness};

use super::DebuggerTab;
use crate::{
    features::admin::actions::change,
    state::{State, notices},
    ui,
};

struct Step {
    is_done: bool,
    title: SharedString,
    text: SharedString,
    code: Option<String>,
    has_button: bool,
}

fn steps(ready: &Readiness) -> Vec<Step> {
    let mut steps = Vec::new();
    let mut add = |is_done, title: &str, text: String, code: Option<&String>| {
        steps.push(Step {
            is_done,
            title: title.to_owned().into(),
            text: text.into(),
            code: code.filter(|_| !is_done).cloned(),
            has_button: false,
        });
    };
    if let Some(version) = ready.needs_version {
        let text = format!("Debugging works with PostgreSQL {version} and newer.");
        add(false, "This server is too old", text, None);
        return steps;
    }
    match ready.preloaded {
        Some(true) => add(true, "The server loads the debugger", String::new(), None),
        Some(false) => add(
            false,
            "The server has to load the debugger when it starts",
            "An administrator of the server has to put this line into postgresql.conf and \
             restart the server. Many hosted databases don't allow that."
                .to_owned(),
            Some(&ready.setting),
        ),
        None => add(
            false,
            "The server has to load the debugger when it starts",
            format!(
                "{} isn't allowed to see whether it does. If not, an administrator has to put \
                 this line into postgresql.conf and restart the server.",
                ready.user
            ),
            Some(&ready.setting),
        ),
    }
    if ready.installed {
        add(
            true,
            "The extension is in the database",
            String::new(),
            None,
        );
    } else if ready.available {
        add(
            false,
            "The extension has to be in the database",
            format!("This creates it in {}.", ready.database),
            Some(&ready.install),
        );
    } else {
        add(
            false,
            "The extension has to be in the database",
            format!(
                "Its files aren't on the server yet. An administrator has to install them. The \
                 package is often called postgresql-NN-pldebugger. Then this creates it in {}.",
                ready.database
            ),
            Some(&ready.install),
        );
    }
    let (user, title) = (&ready.user, "Only a superuser can debug");
    match ready.allowed {
        true => add(true, &format!("{user} is a superuser"), String::new(), None),
        false => {
            let text = format!(
                "Breakpoints count for every session of the server, so PostgreSQL only lets \
                 superusers set them. {user} isn't one. Connect as another user."
            );
            add(false, title, text, None);
        }
    }
    let can_create = !ready.installed && ready.available && ready.preloaded != Some(false);
    if let Some(step) = steps.get_mut(1) {
        step.has_button = can_create && ready.allowed;
    }
    steps
}

impl DebuggerTab {
    pub(super) fn setup(&self, ready: &Readiness, cx: &mut Context<Self>) -> AnyElement {
        let install = ready.install.clone();
        let steps = steps(ready).into_iter().enumerate().map(|(ix, step)| {
            let theme = cx.theme();
            let (icon, color) = match step.is_done {
                true => (IconName::CircleCheck, theme.success),
                false => (IconName::Circle, theme.muted_foreground),
            };
            let code = step.code.clone().map(|code| {
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(ui::code_block(code.clone().into(), cx)),
                    )
                    .child(ui::copy_button(("copy", ix), code))
            });
            let install = install.clone();
            let button = step.has_button.then(|| {
                Button::new("install")
                    .label("Create extension")
                    .small()
                    .primary()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.install(install.clone(), window, cx);
                    }))
            });
            h_flex()
                .items_start()
                .gap_3()
                .child(Icon::new(icon).small().mt_1().text_color(color))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .child(step.title)
                        .when(!step.text.is_empty(), |this| {
                            this.child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(step.text),
                            )
                        })
                        .children(code)
                        .children(button.map(|button| h_flex().child(button))),
                )
        });
        let steps: Vec<_> = steps.collect();
        div()
            .id("setup")
            .size_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .max_w(px(640.))
                    .mx_auto()
                    .p_6()
                    .gap_5()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("This server can't debug yet"),
                    )
                    .children(steps)
                    .child(
                        h_flex().child(
                            Button::new("check")
                                .label("Check again")
                                .icon(IconName::RefreshCw)
                                .small()
                                .outline()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.load(false, window, cx);
                                })),
                        ),
                    ),
            )
            .into_any_element()
    }

    /// Creates the extension, if the guard has nothing against it.
    fn install(&mut self, sql: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(connection) = self.open_connection(cx) else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            // On a session of its own: the one that reads the catalog has no
            // search path, and so no schema for the extension.
            let result = change(&connection, &[sql], cx).await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(Some(_)) => {
                    let id = connection.profile().id;
                    let catalogs = State::global(cx).catalogs.clone();
                    let what = Introspect {
                        server_objects: true,
                        ..Introspect::default()
                    };
                    catalogs.update(cx, |catalogs, cx| catalogs.read(id, what, cx));
                    this.load(true, window, cx);
                }
                Ok(None) => {}
                Err(error) => {
                    notices::error("The extension wasn't created", error.message, cx);
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{Readiness, steps};

    #[test]
    fn says_what_is_missing() {
        let mut ready = Readiness {
            available: true,
            preloaded: Some(false),
            allowed: true,
            user: "otto".into(),
            ..Readiness::default()
        };
        let done = |ready: &Readiness| -> Vec<bool> {
            steps(ready).iter().map(|step| step.is_done).collect()
        };
        assert_eq!(done(&ready), [false, false, true]);
        // It would be of no use before the restart.
        assert!(!steps(&ready).iter().any(|step| step.has_button));
        ready.preloaded = Some(true);
        assert!(steps(&ready)[1].has_button);
        ready.installed = true;
        ready.allowed = false;
        assert_eq!(done(&ready), [true, true, false]);
        ready.needs_version = Some(14);
        assert_eq!(done(&ready), [false]);
    }
}
