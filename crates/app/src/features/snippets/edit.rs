//! The drawer to add or change a saved query.

use gpui_kit::{
    assets::IconName,
    component::{
        input::{Editor, EditorState, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_store::Snippet;
use uuid::Uuid;

use super::{all, panel, save};
use crate::{
    state::State,
    ui::{self, ActiveLook as _, Letters as _, NoteKind},
};

struct Form {
    id: Uuid,
    name: Entity<InputState>,
    folder: Entity<InputState>,
    abbreviation: Entity<InputState>,
    sql: Entity<EditorState>,
    connection: Option<Uuid>,
    error: Option<SharedString>,
}

pub fn show(snippet: Snippet, window: &mut Window, cx: &mut App) {
    let title = match snippet.name.is_empty() {
        true => "Save query",
        false => "Edit saved query",
    };
    // Only what is there already can be deleted.
    let known = all(cx).iter().find(|other| other.id == snippet.id).cloned();
    let form = cx.new(|cx| {
        let mut input = |text: String, placeholder: &'static str| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(text)
            })
        };
        Form {
            id: snippet.id,
            name: input(snippet.name, "Orders of a day"),
            folder: input(snippet.folder, "None"),
            abbreviation: input(snippet.abbreviation.unwrap_or_default(), "None"),
            sql: cx.new(|cx| {
                EditorState::new(window, cx)
                    .language("sql")
                    .line_number(false)
                    .default_value(snippet.sql)
            }),
            connection: snippet.connection_id,
            error: None,
        }
    });
    let (shown, submitted) = (form.clone(), form.clone());
    let mut drawer = ui::Drawer::new(title, move |_, _| shown.clone())
        .width(640.)
        .buttons(|_, _| ui::drawer_buttons("Save"))
        .on_ok(move |_, cx| submitted.update(cx, Form::submit));
    if let Some(known) = known {
        drawer = drawer.left(move |_, _| {
            let known = known.clone();
            ui::ghost_button("delete", "Delete…")
                .icon(IconName::Trash)
                .on_click(move |_, window, cx| {
                    panel::confirm_delete(&known, true, window, cx);
                })
        });
    }
    ui::open_drawer(drawer, window, cx);
    let name = form.read(cx).name.clone();
    name.update(cx, |name, cx| name.focus(window, cx));
    ui::hold_focus(window, cx);
}

impl Form {
    fn submit(&mut self, cx: &mut Context<Self>) -> bool {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let abbreviation = text(&self.abbreviation);
        let snippet = Snippet {
            id: self.id,
            name: text(&self.name),
            folder: text(&self.folder),
            abbreviation: Some(abbreviation).filter(|text| !text.is_empty()),
            sql: self.sql.read(cx).value().to_string(),
            connection_id: self.connection,
        };
        match problem(&snippet, &all(cx)) {
            Some(problem) => {
                self.error = Some(problem.into());
                cx.notify();
                false
            }
            None => {
                save(&snippet, cx);
                true
            }
        }
    }

    fn connection_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let connections = State::global(cx).connections.read(cx);
        let profile = self.connection.and_then(|id| connections.profile(id));
        let label = profile.map_or("Any connection".to_owned(), |profile| profile.name.clone());
        let this = cx.weak_entity();
        ui::select_button("connection", label, cx)
            .w_full()
            .dropdown_menu(move |mut menu, _, cx| {
                let current = this.read_with(cx, |this, _| this.connection).ok().flatten();
                let item = |label: String, id: Option<Uuid>| {
                    let this = this.clone();
                    PopupMenuItem::new(label)
                        .checked(current == id)
                        .on_click(move |_, _, cx| {
                            let _ = this.update(cx, |this, cx| {
                                this.connection = id;
                                cx.notify();
                            });
                        })
                };
                menu = menu.item(item("Any connection".into(), None));
                for profile in State::global(cx).connections.read(cx).profiles() {
                    menu = menu.item(item(profile.name.clone(), Some(profile.id)));
                }
                menu
            })
    }
}

/// Why this can't be saved.
fn problem(snippet: &Snippet, others: &[Snippet]) -> Option<String> {
    if snippet.name.is_empty() {
        return Some("Enter a name.".into());
    }
    if snippet.sql.trim().is_empty() {
        return Some("Enter some SQL.".into());
    }
    let abbreviation = snippet.abbreviation.as_ref()?;
    // The editor only completes whole words.
    if !abbreviation
        .chars()
        .all(|c| c.is_alphanumeric() || c == '_')
    {
        return Some("Use only letters, digits, and _ in the abbreviation.".into());
    }
    let same = others
        .iter()
        .find(|other| other.id != snippet.id && other.abbreviation.as_ref() == Some(abbreviation));
    same.map(|other| format!("“{}” has this abbreviation already.", other.name))
}

impl Render for Form {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = *cx.look();
        let field = |label: &'static str, input: &Entity<InputState>| {
            ui::form_row(label, ui::field(input, cx).aria_label(label), cx)
        };
        let hint = |text: &'static str| div().small_text().text_color(look.quiet).child(text);
        let abbreviation = div()
            .w(ui::size(120.))
            .child(ui::field(&self.abbreviation, cx).aria_label("Abbreviation"));
        // Under the fields, after their labels.
        let abbreviation = v_flex()
            .gap(ui::size(6.))
            .child(ui::form_row("Abbreviation", abbreviation, cx))
            .child(hint("Type it in an editor to insert the SQL.").pl(ui::size(144.)));
        v_flex()
            // For the ring around the first field.
            .pt(ui::size(4.))
            .gap(ui::size(16.))
            .children(
                self.error
                    .clone()
                    .map(|error| ui::note(NoteKind::Danger, error, cx)),
            )
            .child(field("Name", &self.name))
            .child(field("Folder", &self.folder))
            .child(abbreviation)
            .child(ui::form_row("Connection", self.connection_button(cx), cx))
            .child(
                div()
                    .py(ui::size(6.))
                    .rounded(ui::size(14.))
                    .overflow_hidden()
                    .bg(look.field)
                    .child(
                        Editor::new(&self.sql)
                            .h(ui::size(230.))
                            .bordered(false)
                            .bg(look.field)
                            .aria_label("SQL"),
                    ),
            )
            .child(hint(
                "In an editor, Tab goes through placeholders such as ${day} and ends at \
                 ${cursor}.",
            ))
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{TestAppContext, component::WindowExt as _};
    use otterbase_store::{Snippet, Store};
    use uuid::Uuid;

    use super::{problem, show};
    use crate::{features::snippets, tests::TestApp};

    #[gpui_kit::test]
    fn the_drawer_edits_and_deletes(cx: &mut TestAppContext) {
        let mut app = TestApp::start(Store::in_memory(), cx);
        app.update(|window, cx| snippets::save_new("select 1".into(), window, cx));
        // Nothing to delete yet, and no name.
        app.click_label("Save");
        app.update(|window, cx| {
            assert!(window.has_active_dialog(cx));
            assert!(snippets::all(cx).is_empty());
        });
        app.input("One");
        app.click_label("SQL");
        app.press("ctrl-end");
        app.press("enter");
        app.input("-- two");
        app.click_label("Save");
        app.wait(|_, cx| !snippets::all(cx).is_empty());
        let saved = app.update(|window, cx| {
            assert!(!window.has_active_dialog(cx));
            snippets::all(cx)[0].clone()
        });
        assert_eq!(saved.name, "One");
        // Enter is a new line there, and doesn't save.
        assert_eq!(saved.sql, "select 1\n-- two");

        app.update(|window, cx| show(saved, window, cx));
        app.click_label("Delete…");
        app.update(|_, cx| assert_eq!(snippets::all(cx).len(), 1));
        // Whoever thinks better of it keeps what they wrote.
        app.press("escape");
        // Until it has faded away.
        app.pass(std::time::Duration::from_secs(1));
        app.update(|_, _| {});
        app.update(|window, cx| {
            assert!(window.has_active_dialog(cx));
            assert_eq!(snippets::all(cx).len(), 1);
        });
        app.click_label("Delete…");
        app.click_label("Delete");
        app.wait(|_, cx| snippets::all(cx).is_empty());
        app.update(|window, cx| assert!(!window.has_active_dialog(cx)));
    }

    #[test]
    fn finds_problems() {
        let mut snippet = super::super::new("select 1".into());
        assert_eq!(problem(&snippet, &[]).as_deref(), Some("Enter a name."));
        snippet.name = "One".into();
        assert_eq!(problem(&snippet, &[]), None);
        snippet.abbreviation = Some("a b".into());
        assert!(problem(&snippet, &[]).is_some());
        snippet.abbreviation = Some("one".into());
        assert_eq!(problem(&snippet, &[snippet.clone()]), None);
        let other = Snippet {
            id: Uuid::new_v4(),
            ..snippet.clone()
        };
        assert!(problem(&snippet, &[other]).is_some());
        snippet.sql = " ".into();
        assert!(problem(&snippet, &[]).is_some());
    }
}
