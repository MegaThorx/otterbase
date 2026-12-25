//! Asks for a file, and shows once more what is about to change.

use std::{path::PathBuf, rc::Rc};

use gpui_kit::{
    component::{
        dialog::DialogAction,
        h_flex,
        input::{Editor, EditorState},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::transfer::IfExists;
use uuid::Uuid;

use crate::{
    features::transfer::{
        parts::{self, PathEvent, PathField, Pick},
        run,
    },
    state::State,
    ui::{self, ActiveLook as _, NoteKind, size},
};

type Save = Rc<dyn Fn(Saving, &mut App)>;

/// What the user said about a file to write.
pub struct Saving {
    pub path: PathBuf,
    pub if_exists: IfExists,
    /// Whether the extra box is ticked.
    pub extra: bool,
}

pub struct AskFile {
    pub title: SharedString,
    /// Proposed, in the folder of the user.
    pub name: String,
    pub note: &'static str,
    /// One more box to tick.
    pub extra: Option<&'static str>,
    /// Whether it can be done again and again. Then `save` ends in
    /// [`run::run`].
    pub can_repeat: bool,
    pub save: Save,
}

struct FileForm {
    path: Entity<PathField>,
    exists: bool,
    replace: bool,
    extra: bool,
    ask: AskFile,
    looking: Task<()>,
    error: Option<SharedString>,
    _changes: Subscription,
}

pub fn ask_file(ask: AskFile, window: &mut Window, cx: &mut App) {
    let (title, can_repeat) = (ask.title.clone(), ask.can_repeat);
    let form = cx.new(|cx| {
        let path = cx.new(|cx| PathField::new("File", Pick::Save, "Path", window, cx));
        let changes = cx.subscribe(&path, |this: &mut FileForm, _, event, cx| {
            this.error = None;
            if matches!(event, PathEvent::Settled) {
                this.look(cx);
            }
            cx.notify();
        });
        let start = parts::home().join(&ask.name);
        path.update(cx, |path, cx| path.set_path(&start, window, cx));
        FileForm {
            path,
            exists: false,
            replace: false,
            extra: false,
            ask,
            looking: Task::ready(()),
            error: None,
            _changes: changes,
        }
    });
    let input = form.read(cx).path.clone();
    ui::open_dialog(window, cx, move |dialog, _, _| {
        let (submitted, repeated) = (form.clone(), form.clone());
        dialog
            .title(title.clone())
            .w(px(560.))
            .overlay_closable(false)
            .child(form.clone())
            .footer(match can_repeat {
                true => ui::dialog_footer("Save").left(run::schedule_button(move |cx| {
                    repeated.update(cx, FileForm::submit)
                })),
                false => ui::dialog_footer("Save"),
            })
            .on_ok(move |_, _, cx| submitted.update(cx, FileForm::submit))
    });
    input.focus_handle(cx).focus(window, cx);
    ui::hold_focus(window, cx);
}

impl FileForm {
    /// Whether something with this name is there already.
    fn look(&mut self, cx: &mut Context<Self>) {
        self.replace = false;
        let Some(path) = self.path.read(cx).path(cx) else {
            self.exists = false;
            return;
        };
        let exists = cx.background_spawn(async move { path.exists() });
        self.looking = cx.spawn(async move |this, cx| {
            let exists = exists.await;
            let _ = this.update(cx, |this, cx| {
                this.exists = exists;
                cx.notify();
            });
        });
    }

    fn submit(&mut self, cx: &mut Context<Self>) -> bool {
        cx.notify();
        let Some(path) = self.path.read(cx).path(cx) else {
            self.error = Some("Enter where the file goes.".into());
            return false;
        };
        if self.exists && !self.replace && !run::is_scheduled(cx) {
            self.error = Some("There is a file with this name already.".into());
            return false;
        }
        let saving = Saving {
            path,
            // One that runs again and again finds its own file.
            if_exists: match self.replace || run::is_scheduled(cx) {
                true => IfExists::Replace,
                false => IfExists::Fail,
            },
            extra: self.extra,
        };
        let save = self.ask.save.clone();
        cx.defer(move |cx| save(saving, cx));
        true
    }
}

impl Render for FileForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap(size(12.))
            .child(parts::note(self.ask.note, cx))
            .child(parts::row("File", self.path.clone()))
            .when(self.exists, |form| {
                form.child(parts::indented(
                    ui::checkbox("replace", "Replace the file that is there")
                        .checked(self.replace)
                        .on_click(cx.listener(|this, on, _, cx| {
                            this.replace = *on;
                            this.error = None;
                            cx.notify();
                        })),
                ))
            })
            .children(self.ask.extra.map(|label| {
                parts::indented(ui::checkbox("extra", label).checked(self.extra).on_click(
                    cx.listener(|this, on, _, cx| {
                        this.extra = *on;
                        cx.notify();
                    }),
                ))
            }))
            .child(parts::problem(self.error.clone(), cx))
    }
}

/// More SQL than this is cut off, as nobody reads it.
const SHOWN: usize = 200_000;

pub struct Review {
    pub title: SharedString,
    pub ok: &'static str,
    /// Whether rows or tables that are there go away.
    pub is_serious: bool,
    pub connection: Uuid,
    /// What to know before, and whether it is a warning.
    pub lines: Vec<(bool, SharedString)>,
    pub sql: String,
}

/// Shows what is about to run, and calls `yes` if the user agrees. It is told
/// whether all of the SQL was there to see.
pub fn review(review: Review, yes: impl Fn(bool, &mut App) + 'static, cx: &mut App) {
    let Some(window) = crate::shell::window(cx) else {
        return;
    };
    // A click is still using the window.
    cx.defer(move |cx| {
        let _ = window.update(cx, |_, window, cx| open_review(review, yes, window, cx));
    });
}

fn open_review(
    review: Review,
    yes: impl Fn(bool, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let mut sql = review.sql;
    let is_whole = sql.len() <= SHOWN;
    if !is_whole {
        sql.truncate(sql.floor_char_boundary(SHOWN));
        sql += "\n…";
    }
    let editor = cx.new(|cx| {
        EditorState::new(window, cx)
            .language("sql")
            .line_number(false)
            .default_value(sql)
    });
    let connections = State::global(cx).connections.read(cx);
    let environment = connections
        .profile(review.connection)
        .map(|p| p.environment);
    let yes = Rc::new(yes);
    ui::open_dialog(window, cx, move |dialog, _, cx| {
        let look = *cx.look();
        let yes = yes.clone();
        let button = match review.is_serious {
            true => ui::danger_button("ok", review.ok),
            false => ui::primary_button("ok", review.ok),
        };
        let lines = review.lines.iter().map(|(is_warning, text)| {
            let kind = match is_warning {
                true => NoteKind::Warning,
                false => NoteKind::Info,
            };
            ui::note(kind, text.clone(), cx)
        });
        dialog
            .title(review.title.clone())
            .w(px(760.))
            .overlay_closable(false)
            .child(
                v_flex()
                    .gap(size(12.))
                    .children(
                        environment
                            .and_then(|environment| ui::environment_tag(environment, cx))
                            .map(|tag| h_flex().child(tag)),
                    )
                    .child(
                        v_flex()
                            .id("lines")
                            .max_h(size(220.))
                            .overflow_y_scroll()
                            .gap(size(6.))
                            .children(lines),
                    )
                    .child(
                        div()
                            .h(size(300.))
                            .p(size(6.))
                            .rounded(size(12.))
                            .bg(look.field)
                            .overflow_hidden()
                            .child(
                                Editor::new(&editor)
                                    .readonly(true)
                                    .bordered(false)
                                    .bg(cx.look().field)
                                    .h(relative(1.))
                                    .aria_label("SQL"),
                            ),
                    ),
            )
            .footer(ui::footer().child(div().child(DialogAction::new().child(button))))
            .on_ok(move |_, _, cx| {
                let yes = yes.clone();
                cx.defer(move |cx| yes(is_whole, cx));
                true
            })
    });
}
