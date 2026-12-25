//! Shows the questions that come up while a connection is being opened.

use std::{cell::RefCell, rc::Rc};

use async_channel::{Sender, bounded};
use gpui_kit::{
    component::{
        WindowExt as _,
        dialog::{DialogAction, DialogId},
        h_flex,
        input::InputState,
        spinner::Spinner,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{Password, Prompt, Question, Remember};
use uuid::Uuid;

use crate::{
    state::{State, connections::ConnectionState},
    ui::{self, ActiveLook as _, Letters as _, Scene, size},
};

/// Shows them one after the other.
pub fn listen(window: &mut Window, cx: &mut App) {
    let connections = State::global(cx).connections.clone();
    let Some(asked) = connections.update(cx, |connections, _| connections.take_prompts()) else {
        return;
    };
    window
        .spawn(cx, async move |cx| {
            while let Ok(prompt) = asked.recv().await {
                let withdrawn = prompt.withdrawn();
                let (closed, wait) = bounded::<()>(1);
                let shown = cx.update(|window, cx| show(prompt, closed, window, cx));
                let Ok((dialog, prompt)) = shown else {
                    return;
                };
                // Whichever is first: the user answers, or nobody waits any more.
                let withdrawn = cx.background_spawn(withdrawn);
                let gone = async {
                    withdrawn.await;
                    true
                };
                let answered = async {
                    let _ = wait.recv().await;
                    false
                };
                if futures_lite::future::or(answered, gone).await {
                    // Or closing it would count as the user giving up.
                    prompt.borrow_mut().take();
                    let _ = cx.update(|window, cx| window.close_dialog_by_id(dialog, cx));
                }
            }
        })
        .detach();
}

struct PromptView {
    connection: Uuid,
    question: Question,
    is_outdated: bool,
    input: Entity<InputState>,
    /// `None` if there is nothing to keep, or nowhere to keep it.
    keep: Option<bool>,
}

impl PromptView {
    fn wants_text(&self) -> bool {
        matches!(
            self.question,
            Question::Password { .. } | Question::KeyPassphrase { .. } | Question::Ssh { .. }
        )
    }

    fn title(&self, cx: &App) -> String {
        let connections = State::global(cx).connections.read(cx);
        let name = connections
            .profile(self.connection)
            .map(|p| p.name.as_str());
        match (&self.question, name) {
            (Question::HostKey { .. }, _) => "Do you know this SSH server?".into(),
            (Question::Password { user, .. }, None) => format!("Password for {user}"),
            (Question::Password { .. }, Some(name)) => format!("Password for {name}"),
            (Question::KeyPassphrase { .. }, None) => "Passphrase of the client key".into(),
            (Question::KeyPassphrase { .. }, Some(name)) => {
                format!("Passphrase of the client key for {name}")
            }
            (_, Some(name)) => format!("SSH for {name}"),
            (_, None) => "SSH".into(),
        }
    }

    /// Moves the choice into the profile. The password follows once it has
    /// proved to be right.
    fn keep(&self, cx: &mut App) {
        let Some(keep) = self.keep else { return };
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| {
            let before = connections.profile(self.connection).map(|p| p.remember);
            let remember = match (keep, before) {
                (true, _) => Remember::Keychain,
                (false, Some(Remember::Keychain)) => Remember::Session,
                (false, _) => return,
            };
            connections.set_remember(self.connection, remember, cx);
        });
    }
}

/// `None` once it is answered.
type Unanswered = Rc<RefCell<Option<Prompt>>>;

/// `closed` is dropped with the dialog.
fn show(
    prompt: Prompt,
    closed: Sender<()>,
    window: &mut Window,
    cx: &mut App,
) -> (DialogId, Unanswered) {
    let connections = State::global(cx).connections.read(cx);
    let id = prompt.connection;
    let saved = connections
        .profile(id)
        .filter(|_| connections.has_keychain() && !connections.is_temporary(id));
    let keep = saved
        .filter(|_| prompt.question.is_lasting())
        .map(|profile| profile.remember == Remember::Keychain);
    let (ok, is_code) = match &prompt.question {
        Question::HostKey { .. } => ("Trust it", false),
        Question::Confirm { .. } => ("Yes", false),
        Question::Ssh { .. } => ("Go on", !prompt.question.is_lasting()),
        _ => ("Connect", false),
    };
    let view = cx.new(|cx| PromptView {
        connection: id,
        question: prompt.question.clone(),
        is_outdated: prompt.is_outdated,
        // One-time codes can be seen, everything else is hidden.
        input: cx.new(|cx| InputState::new(window, cx).masked(!is_code)),
        keep,
    });
    let title = view.read(cx).title(cx);
    let has_answer = !matches!(prompt.question, Question::Notice { .. });
    let wants_text = view.read(cx).wants_text();
    // Taken when it is answered. Closing the dialog drops, which declines.
    let prompt = Rc::new(RefCell::new(Some(prompt)));
    let closed = Rc::new(closed);
    let unanswered = prompt.clone();
    let input = view.read(cx).input.clone();
    let dialog = ui::open_dialog(window, cx, move |dialog, _, _| {
        let footer = ui::footer().when(has_answer, |this| {
            let button = ui::primary_button("ok", ok);
            // Around it, so that it keeps its width.
            this.child(div().child(DialogAction::new().child(button)))
        });
        let (answered, form) = (prompt.clone(), view.clone());
        let (dropped, closed) = (prompt.clone(), closed.clone());
        dialog
            .title(title.clone())
            .w(px(420.))
            .overlay_closable(false)
            .child(view.clone())
            .footer(footer)
            .on_ok(move |_, _, cx| {
                // Enter does nothing where there is nothing to answer.
                if !has_answer {
                    return false;
                }
                let form = form.read(cx);
                let answer = Password::new(form.input.read(cx).value().to_string());
                // An empty answer could be meant, but is mostly a slip.
                if wants_text && answer.reveal().is_empty() {
                    return false;
                }
                if let Some(prompt) = answered.borrow_mut().take() {
                    match wants_text {
                        true => prompt.answer(answer),
                        false => prompt.accept(),
                    }
                }
                let form = PromptView {
                    connection: form.connection,
                    question: form.question.clone(),
                    is_outdated: form.is_outdated,
                    input: form.input.clone(),
                    keep: form.keep,
                };
                form.keep(cx);
                true
            })
            .on_close(move |_, _, cx| {
                if dropped.borrow_mut().take().is_some() {
                    stop(id, cx);
                }
                closed.close();
            })
    });
    if wants_text {
        input.update(cx, |input, cx| input.focus(window, cx));
    }
    ui::hold_focus(window, cx);
    (dialog, unanswered)
}

/// Whoever doesn't answer doesn't want to connect, and needs no message that
/// it failed. An open connection of which only new settings are tested stays.
fn stop(id: Uuid, cx: &mut App) {
    let connections = State::global(cx).connections.clone();
    connections.update(cx, |connections, cx| {
        if connections.state(id) == ConnectionState::Connecting {
            connections.close(id, cx);
        }
    });
}

impl Render for PromptView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = *cx.look();
        let (muted, danger) = (look.quiet, look.danger);
        let refused = |text: String| div().text_color(danger).child(text);
        let label = |text: String| div().child(text);
        // Two hold paws while they wait for each other.
        let is_password = matches!(self.question, Question::Password { .. });
        let otters = is_password.then(|| ui::otter(Scene::Pair, 300., cx));
        let body = v_flex()
            .gap(size(12.))
            .body()
            .children(otters.flatten().map(|otters| div().mx_auto().child(otters)));
        let body = match &self.question {
            Question::Password { user, refused: why } => body
                .children(why.clone().map(refused))
                .child(label(format!("The server wants the password of {user}."))),
            Question::KeyPassphrase { file, refused: why } => body
                .when(*why, |this| {
                    this.child(refused("That passphrase doesn't open the key.".into()))
                })
                .child(label(format!("{file} is encrypted."))),
            Question::Ssh { text, refused: why } => body
                .when(*why, |this| {
                    this.child(refused("That was refused. Try again.".into()))
                })
                .child(label(text.trim().to_owned())),
            Question::HostKey { host, key } => body
                .child(label(format!(
                    "You connect to {host} for the first time from here."
                )))
                .child(ui::code_block(key.clone().into(), cx))
                .child(div().text_color(muted).child(
                    "Compare this with what the server's owner says. If you trust it, ssh \
                     remembers it.",
                )),
            Question::Confirm { text } => body.child(label(text.clone())),
            Question::Notice { text } => body.child(
                h_flex()
                    .gap(size(8.))
                    .child(Spinner::new())
                    .child(text.trim().to_owned()),
            ),
        };
        let moved = match &self.question {
            Question::Ssh { .. } => {
                "The SSH server or user of this connection has changed, so the saved password \
                 isn't used."
            }
            _ => {
                "The server or user of this connection has changed, so the saved password isn't \
                 used."
            }
        };
        body.when(self.is_outdated, |this| {
            this.child(
                div()
                    .id("outdated")
                    .test_support()
                    .text_color(muted)
                    .child(moved),
            )
        })
        .when(self.wants_text(), |this| {
            this.child(
                ui::field(&self.input, cx)
                    .aria_label("Answer")
                    .mask_toggle(),
            )
        })
        .children(self.keep.map(|keep| {
            ui::checkbox("keep", "Save in the system keychain")
                .checked(keep)
                .on_click(cx.listener(|this, checked, _, cx| {
                    this.keep = Some(*checked);
                    cx.notify();
                }))
        }))
    }
}
