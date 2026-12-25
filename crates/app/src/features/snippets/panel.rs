use std::{collections::HashSet, ops::Range};

use gpui_kit::{
    assets::IconName,
    base::dock::DockPlacement,
    component::{
        Icon, WindowExt as _, h_flex,
        input::{InputEvent, InputState},
        menu::ContextMenuExt as _,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_store::Snippet;
use uuid::Uuid;

use super::{Loaded, all, delete, edit, insert, new, open};
use crate::{
    registry::Tool,
    ui::{
        self, ActiveLook as _, Letters as _,
        menus::{self, Entry},
        size,
    },
};

pub struct SavedQueries {
    search: Entity<InputState>,
    closed: HashSet<String>,
    selected: Option<Uuid>,
    rows: Vec<Row>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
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
            scroll: UniformListScrollHandle::new(),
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

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.rows.iter().find_map(|row| match row {
            Row::Snippet(snippet) if Some(snippet.id) == self.selected => Some(snippet.clone()),
            _ => None,
        });
        match (event.keystroke.key.as_str(), selected) {
            ("up", _) => self.step(false, cx),
            ("down", _) => self.step(true, cx),
            ("enter", Some(snippet)) => insert(&snippet, window, cx),
            ("f2", Some(snippet)) => edit::show(snippet, window, cx),
            ("delete", Some(snippet)) => confirm_delete(&snippet, false, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Selects the next saved query, or the one before.
    fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        let all = self.rows.iter().enumerate();
        let all: Vec<_> = all
            .filter_map(|(ix, row)| match row {
                Row::Snippet(snippet) => Some((ix, snippet.id)),
                Row::Folder { .. } => None,
            })
            .collect();
        let now = all.iter().position(|(_, id)| Some(*id) == self.selected);
        let next = match (now, down) {
            (None, _) => 0,
            (Some(now), true) => (now + 1).min(all.len().saturating_sub(1)),
            (Some(now), false) => now.saturating_sub(1),
        };
        if let Some((ix, id)) = all.get(next) {
            self.selected = Some(*id);
            self.scroll.scroll_to_item(*ix, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn row(&self, ix: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let look = *cx.look();
        let muted = look.quiet;
        let line = |selected: bool, name: &str| {
            h_flex()
                .id(ix)
                .role(Role::ListItem)
                .aria_label(SharedString::from(name.to_owned()))
                .w_full()
                .h(size(28.))
                .px(size(8.))
                .gap(size(6.))
                .body()
                .rounded(size(10.))
                .when(selected, |this| this.bg(look.chosen))
                .when(!selected, |this| {
                    this.hover(move |this| this.bg(look.chosen.opacity(0.35)))
                })
        };
        let row = match self.rows.get(ix)?.clone() {
            Row::Folder { name, open } => {
                let arrow = match open {
                    true => IconName::ChevronDown,
                    false => IconName::ChevronRight,
                };
                line(false, &name)
                    .child(Icon::new(arrow).size(size(14.)).text_color(muted))
                    .child(
                        Icon::new(IconName::Folder)
                            .size(size(15.))
                            .text_color(look.key),
                    )
                    .child(div().min_w_0().truncate().title_font().child(name.clone()))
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
                let is_selected = self.selected == Some(id);
                // The quieter one can't be read on a chosen row.
                let muted = if is_selected { look.text } else { muted };
                line(is_selected, &snippet.name)
                    .when(in_folder, |this| this.pl(size(42.)))
                    .child(
                        Icon::new(IconName::Bookmark)
                            .size(size(14.))
                            .text_color(muted),
                    )
                    .child(div().min_w_0().truncate().title_font().child(snippet.name))
                    .children(snippet.abbreviation.map(|text| {
                        div()
                            .flex_shrink_0()
                            .small_text()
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
                    .context_menu(move |menu, window, cx| {
                        menus::fill(menu, entries(&menu_snippet), window, cx)
                    })
                    .into_any_element()
            }
        };
        Some(row)
    }
}

/// What can be done with a saved query.
fn entries(snippet: &Snippet) -> Vec<Entry> {
    let entry = |title: &'static str, group, act: fn(&Snippet, &mut Window, &mut App)| {
        let snippet = snippet.clone();
        Entry::new(title, group, move |window, cx| act(&snippet, window, cx))
    };
    vec![
        entry("Insert into the editor", "1 use", insert),
        entry("Open in a new tab", "1 use", open),
        entry("Edit…", "2 edit", |snippet, window, cx| {
            edit::show(snippet.clone(), window, cx);
        }),
        entry("Delete…", "3 delete", |snippet, window, cx| {
            confirm_delete(snippet, false, window, cx);
        })
        .danger(),
    ]
}

/// `in_drawer` if the query is being edited. The drawer stays open unless it is
/// deleted.
pub(super) fn confirm_delete(
    snippet: &Snippet,
    in_drawer: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let (id, name) = (snippet.id, snippet.name.clone());
    ui::open_dialog(window, cx, move |dialog, _, _| {
        dialog
            .title("Delete the saved query?")
            .w(px(420.))
            .child(format!("“{name}” is deleted for good."))
            .footer(ui::danger_footer("ok", "Delete"))
            .on_ok(move |_, window, cx| {
                delete(id, cx);
                // The question, and with the next one the drawer.
                if in_drawer {
                    window.close_dialog(cx);
                }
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
            .child(
                h_flex()
                    .flex_shrink_0()
                    .px(size(8.))
                    .pb(size(6.))
                    .gap(size(4.))
                    .child(div().flex_1().min_w_0().child(
                        ui::search_field(&self.search, cx).aria_label("Search saved queries"),
                    ))
                    .child(
                        ui::icon_button("new", IconName::Plus, "New saved query", cx)
                            .on_click(|_, window, cx| edit::show(new(String::new()), window, cx)),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .track_focus(&self.focus)
                    .on_key_down(cx.listener(Self::on_key))
                    .when(self.rows.is_empty(), |this| {
                        this.p(size(16.))
                            .body()
                            .text_center()
                            .text_color(cx.look().quiet)
                            .child(empty)
                    })
                    .when(!self.rows.is_empty(), |this| {
                        let rows = cx.processor(|this, range: Range<usize>, _, cx| {
                            range.filter_map(|ix| this.row(ix, cx)).collect::<Vec<_>>()
                        });
                        this.px(size(8.)).child(
                            uniform_list("saved", self.rows.len(), rows)
                                .track_scroll(&self.scroll)
                                .size_full(),
                        )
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

    #[gpui_kit::test]
    fn the_keyboard_is_enough(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{component::WindowExt as _, test::TestWindowExt as _};

        use super::SavedQueries;
        use crate::{shell, tests::TestApp};

        let store = otterbase_store::Store::in_memory();
        for name in ["a", "b"] {
            let snippet = Snippet {
                name: name.into(),
                ..crate::features::snippets::new("select 1".into())
            };
            store.snippets().save(&snippet).recv_blocking().unwrap();
        }
        let mut app = TestApp::start(store, cx);
        app.update(|window, cx| {
            shell::show_tool::<SavedQueries>(window, cx);
            shell::focus_tool::<SavedQueries>(window, cx);
        });
        let names = |cx: &gpui_kit::App| {
            let all = super::all(cx);
            all.iter().map(|one| one.name.clone()).collect::<Vec<_>>()
        };
        app.wait(move |_, cx| names(cx) == ["a", "b"]);
        app.press("down");
        app.press("down");
        app.press("delete");
        app.wait(|window, _| window.try_find("ok").is_some());
        // Enter would press “Cancel”.
        app.update(|window, cx| window.click("ok", cx));
        app.wait(move |_, cx| names(cx) == ["a"]);
        // The list gets the focus back after the question has faded out.
        app.wait(|window, cx| {
            let tool = shell::tool::<SavedQueries>(cx).unwrap();
            tool.read(cx).focus.is_focused(window)
        });
        app.press("down");
        app.press("f2");
        app.wait(|window, cx| window.has_active_dialog(cx));
    }
}
