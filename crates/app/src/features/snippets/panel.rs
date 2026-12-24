use std::{collections::HashSet, ops::Range};

use gpui_kit::{
    assets::IconName,
    base::dock::DockPlacement,
    component::{
        ActiveTheme as _, Icon, Sizable as _, WindowExt as _,
        button::{ButtonVariant, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{ContextMenuExt as _, PopupMenuItem},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_store::Snippet;
use uuid::Uuid;

use super::{Loaded, all, delete, edit, insert, new, open};
use crate::registry::Tool;

pub struct SavedQueries {
    search: Entity<InputState>,
    closed: HashSet<String>,
    selected: Option<Uuid>,
    rows: Vec<Row>,
    focus: FocusHandle,
}

#[derive(Debug, Clone, PartialEq)]
enum Row {
    Folder { name: String, open: bool },
    Snippet(Snippet),
}

impl Tool for SavedQueries {
    const ID: &'static str = "saved_queries";
    const TITLE: &'static str = "Saved queries";
    const PLACEMENT: DockPlacement = DockPlacement::Left;
    const OPEN: bool = true;
    const SIZE: Pixels = px(264.);

    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search saved queries"));
        cx.subscribe(&search, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.build(cx);
            }
        })
        .detach();
        cx.observe_global::<Loaded>(Self::build).detach();
        let mut this = Self {
            search,
            closed: HashSet::new(),
            selected: None,
            rows: Vec::new(),
            focus: cx.focus_handle(),
        };
        this.build(cx);
        this
    }
}

/// `text` is in lower case. A search opens all folders.
fn rows(snippets: &[Snippet], closed: &HashSet<String>, text: &str) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut folder = "";
    for snippet in snippets {
        let fields = [&snippet.name, &snippet.folder, &snippet.sql];
        let mut fields = fields.into_iter().chain(&snippet.abbreviation);
        if !text.is_empty() && !fields.any(|field| field.to_lowercase().contains(text)) {
            continue;
        }
        let open = !text.is_empty() || !closed.contains(&snippet.folder);
        if snippet.folder != folder {
            folder = &snippet.folder;
            let name = folder.to_owned();
            rows.push(Row::Folder { name, open });
        }
        if open || folder.is_empty() {
            rows.push(Row::Snippet(snippet.clone()));
        }
    }
    rows
}

impl SavedQueries {
    fn build(&mut self, cx: &mut Context<Self>) {
        let text = self.search.read(cx).value().trim().to_lowercase();
        self.rows = rows(&all(cx), &self.closed, &text);
        cx.notify();
    }

    fn row(&self, ix: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let line = |selected: bool| {
            h_flex()
                .id(ix)
                .w_full()
                .h(px(28.))
                .px_2()
                .gap_1p5()
                .text_sm()
                .rounded(theme.radius)
                .when(selected, |this| this.bg(theme.list_active))
                .when(!selected, |this| {
                    this.hover(|this| this.bg(theme.list_hover))
                })
        };
        let row = match self.rows.get(ix)?.clone() {
            Row::Folder { name, open } => {
                let arrow = match open {
                    true => IconName::ChevronDown,
                    false => IconName::ChevronRight,
                };
                line(false)
                    .child(Icon::new(arrow).xsmall().text_color(muted))
                    .child(Icon::new(IconName::Folder).xsmall().text_color(muted))
                    .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.closed.remove(&name) {
                            this.closed.insert(name.clone());
                        }
                        this.build(cx);
                    }))
                    .into_any_element()
            }
            Row::Snippet(snippet) => {
                let id = snippet.id;
                let in_folder = !snippet.folder.is_empty();
                let (clicked, menu_snippet) = (snippet.clone(), snippet.clone());
                line(self.selected == Some(id))
                    .when(in_folder, |this| this.pl(px(28.)))
                    .child(Icon::new(IconName::SquareCode).xsmall().text_color(muted))
                    .child(div().flex_1().min_w_0().truncate().child(snippet.name))
                    .children(snippet.abbreviation.map(|text| {
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(muted)
                            .child(text)
                    }))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.selected = Some(id);
                        if event.click_count() == 2 {
                            insert(&clicked, window, cx);
                        }
                        cx.notify();
                    }))
                    .context_menu(move |menu, _, _| {
                        let item =
                            |label: &'static str, act: fn(&Snippet, &mut Window, &mut App)| {
                                let snippet = menu_snippet.clone();
                                PopupMenuItem::new(label)
                                    .on_click(move |_, window, cx| act(&snippet, window, cx))
                            };
                        menu.item(item("Insert into the editor", insert))
                            .item(item("Open in a new tab", open))
                            .separator()
                            .item(item("Edit…", |snippet, window, cx| {
                                edit::show(snippet.clone(), window, cx);
                            }))
                            .item(item("Delete…", confirm_delete))
                    })
                    .into_any_element()
            }
        };
        Some(row)
    }
}

fn confirm_delete(snippet: &Snippet, window: &mut Window, cx: &mut App) {
    let (id, name) = (snippet.id, snippet.name.clone());
    window.open_alert_dialog(cx, move |alert, _, _| {
        alert
            .title("Delete the saved query?")
            .description(format!("“{name}” is deleted for good."))
            .ok_text("Delete")
            .ok_variant(ButtonVariant::Danger)
            .show_cancel(true)
            .on_ok(move |_, _, cx| {
                delete(id, cx);
                true
            })
    });
}

impl Focusable for SavedQueries {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SavedQueries {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = match self.search.read(cx).value().is_empty() {
            true => {
                "Save queries you need often. Give them an abbreviation to insert them while typing."
            }
            false => "Nothing found.",
        };
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .child(
                h_flex()
                    .flex_shrink_0()
                    .p_1()
                    .gap_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        Input::new(&self.search)
                            .small()
                            .cleanable(true)
                            .aria_label("Search saved queries"),
                    )
                    .child(
                        crate::ui::button("new")
                            .icon(IconName::Plus)
                            .small()
                            .ghost()
                            .tooltip("New saved query")
                            .on_click(|_, window, cx| edit::show(new(String::new()), window, cx)),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .when(self.rows.is_empty(), |this| {
                        this.p_4()
                            .text_sm()
                            .text_center()
                            .text_color(cx.theme().muted_foreground)
                            .child(empty)
                    })
                    .when(!self.rows.is_empty(), |this| {
                        let rows = cx.processor(|this, range: Range<usize>, _, cx| {
                            range.filter_map(|ix| this.row(ix, cx)).collect::<Vec<_>>()
                        });
                        this.p_1()
                            .child(uniform_list("saved", self.rows.len(), rows).size_full())
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use otterbase_store::Snippet;

    use super::{Row, new, rows};

    #[test]
    fn lists_folders() {
        let snippet = |folder: &str, name: &str| Snippet {
            folder: folder.into(),
            name: name.into(),
            ..new("select 1".into())
        };
        let snippets = [
            snippet("", "Loose"),
            snippet("Orders", "Today"),
            snippet("Orders", "Yesterday"),
        ];
        let folder = |open| Row::Folder {
            name: "Orders".into(),
            open,
        };
        let item = |ix: usize| Row::Snippet(snippets[ix].clone());
        let none = HashSet::new();
        assert_eq!(
            rows(&snippets, &none, ""),
            [item(0), folder(true), item(1), item(2)]
        );
        let closed = HashSet::from(["Orders".to_owned()]);
        assert_eq!(rows(&snippets, &closed, ""), [item(0), folder(false)]);
        assert_eq!(rows(&snippets, &closed, "yest"), [folder(true), item(2)]);
    }
}
