//! The dialog to add or change a saved query.

use std::cell::Cell;

use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _, WindowExt as _,
        button::Button,
        h_flex,
        input::{Editor, EditorState, Input, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_store::Snippet;
use uuid::Uuid;

use super::{all, save};
use crate::{state::State, ui};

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
    let first = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if first.replace(false) {
            let name = form.read(cx).name.clone();
            name.update(cx, |name, cx| name.focus(window, cx));
        }
        let submitted = form.clone();
        dialog
            .title(title)
            .w(px(560.))
            .child(form.clone())
            .footer(ui::dialog_footer("Save"))
            .on_ok(move |_, _, cx| submitted.update(cx, Form::submit))
    });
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
        Button::new("connection")
            .label(label)
            .small()
            .dropdown_caret(true)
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
        let theme = cx.theme();
        let (muted, danger, border) = (theme.muted_foreground, theme.danger, theme.border);
        let field = |label: &'static str, input: &Entity<InputState>| {
            v_flex()
                .flex_1()
                .gap_1()
                .child(div().text_sm().child(label))
                .child(Input::new(input).aria_label(label))
        };
        v_flex()
            .gap_3()
            .child(field("Name", &self.name))
            .child(
                h_flex()
                    .gap_3()
                    .child(field("Folder", &self.folder))
                    .child(field("Abbreviation", &self.abbreviation)),
            )
            .child(
                v_flex().gap_1().child(div().text_sm().child("SQL")).child(
                    div()
                        .border_1()
                        .border_color(border)
                        .rounded(cx.theme().radius)
                        .child(Editor::new(&self.sql).h(px(160.)).bordered(false)),
                ),
            )
            .child(div().text_sm().text_color(muted).child(
                "Type the abbreviation in an editor to insert the SQL. Tab goes through \
                 placeholders such as ${name} and ends at ${cursor}.",
            ))
            .child(
                h_flex()
                    .gap_2()
                    .text_sm()
                    .child("Use with")
                    .child(self.connection_button(cx)),
            )
            .children(
                self.error
                    .clone()
                    .map(|error| div().text_sm().text_color(danger).child(error)),
            )
    }
}

#[cfg(test)]
mod tests {
    use otterbase_store::Snippet;
    use uuid::Uuid;

    use super::problem;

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
