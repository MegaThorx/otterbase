//! Everything wrong with the text of the tab on show, in a list.

use gpui_kit::{
    assets::IconName,
    base::{
        actions::{SelectDown, SelectUp},
        dock::DockPlacement,
    },
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::RopeExt as _,
        list::ListItem,
        scroll::ScrollableElement as _,
        v_flex,
    },
    prelude::*,
    *,
};

use super::QueryEditor;
use crate::{
    registry::{Registry, Side, StatusItem, Tool},
    shell::{self, Documents},
    ui,
};

pub(super) fn register(registry: &mut Registry) {
    registry.tool::<ProblemList>();
    registry.status(StatusItem {
        id: "problems",
        side: Side::Right,
        render: status,
    });
}

/// How many there are in the tab on show. A click opens the list.
fn status(_: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let editor = shell::active::<QueryEditor>(cx)?;
    let editor = editor.read(cx);
    let errors = editor.problems().filter(|one| one.is_error).count();
    let warnings = editor.problems().count() - errors;
    let text = match (errors, warnings) {
        (0, 0) => return None,
        (_, 0) => ui::count(errors, "error", "errors"),
        (0, _) => ui::count(warnings, "warning", "warnings"),
        _ => format!(
            "{}, {}",
            ui::count(errors, "error", "errors"),
            ui::count(warnings, "warning", "warnings")
        ),
    };
    let button = Button::new("problems")
        .xsmall()
        .ghost()
        .icon(icon(errors > 0, cx))
        .label(text)
        .tooltip("Show the list of problems")
        .on_click(|_, window, cx| {
            shell::show_tool::<ProblemList>(window, cx);
            window.defer(cx, shell::focus_tool::<ProblemList>);
        });
    Some(button.into_any_element())
}

fn icon(is_error: bool, cx: &App) -> Icon {
    let (name, color) = match is_error {
        true => (IconName::CircleX, cx.theme().danger),
        false => (IconName::TriangleAlert, cx.theme().warning),
    };
    Icon::new(name).xsmall().text_color(color)
}

pub struct ProblemList {
    /// The tab the list belongs to, and what tells about its changes.
    editor: Option<(WeakEntity<QueryEditor>, Subscription)>,
    rows: Vec<Row>,
    selected: Option<usize>,
    scroll: UniformListScrollHandle,
    focus_handle: FocusHandle,
    _documents: Subscription,
}

#[derive(Clone, PartialEq)]
struct Row {
    offset: usize,
    line: usize,
    message: SharedString,
    is_error: bool,
    has_fix: bool,
}

impl Tool for ProblemList {
    const ID: &'static str = "problems";
    const TITLE: &'static str = "Problems";
    const PLACEMENT: DockPlacement = DockPlacement::Bottom;
    const SIZE: Pixels = px(200.);

    fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
        let documents: Entity<Documents> = shell::documents(cx);
        let mut this = Self {
            editor: None,
            rows: Vec::new(),
            selected: None,
            scroll: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            _documents: cx.observe(&documents, |this, _, cx| this.follow(cx)),
        };
        this.follow(cx);
        this
    }
}

impl ProblemList {
    /// Shows the tab that is on show now.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let active = shell::active::<QueryEditor>(cx);
        let known = self.editor.as_ref().and_then(|(known, _)| known.upgrade());
        if active != known {
            self.selected = None;
            self.editor = active.map(|editor| {
                let changes = cx.observe(&editor, |this, _, cx| this.read(cx));
                (editor.downgrade(), changes)
            });
        }
        self.read(cx);
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        let editor = self
            .editor
            .as_ref()
            .and_then(|(editor, _)| editor.upgrade());
        let mut rows = Vec::new();
        if let Some(editor) = editor {
            let editor = editor.read(cx);
            let text = editor.editor.read(cx).text();
            rows.extend(editor.problems().map(|one| Row {
                offset: one.range.start,
                line: text.offset_to_point(one.range.start.min(text.len())).row + 1,
                message: one.message.clone(),
                is_error: one.is_error,
                has_fix: !one.fixes.is_empty(),
            }));
            rows.sort_by_key(|row| row.offset);
        }
        if rows != self.rows {
            self.rows = rows;
            self.selected = self.selected.filter(|ix| *ix < self.rows.len());
            cx.notify();
        }
    }

    #[cfg(test)]
    pub fn messages(&self) -> Vec<String> {
        self.rows
            .iter()
            .map(|row| row.message.to_string())
            .collect()
    }

    fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        let last = self.rows.len().saturating_sub(1);
        self.selected = match self.selected {
            _ if self.rows.is_empty() => None,
            None => Some(0),
            Some(ix) if down => Some((ix + 1).min(last)),
            Some(ix) => Some(ix.saturating_sub(1)),
        };
        if let Some(ix) = self.selected {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn open(&mut self, ix: usize, fix: bool, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self
            .editor
            .as_ref()
            .and_then(|(editor, _)| editor.upgrade());
        if let (Some(row), Some(editor)) = (self.rows.get(ix), editor) {
            let offset = row.offset;
            window.defer(cx, move |window, cx| {
                editor.update(cx, |editor, cx| {
                    editor.go_to(offset, window, cx);
                    if fix {
                        editor.show_fixes(window, cx);
                    }
                });
            });
        }
    }

    fn row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let row = &self.rows[ix];
        let line = h_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .text_sm()
            .child(icon(row.is_error, cx))
            .child(div().min_w_0().truncate().child(row.message.clone()))
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("line {}", row.line)),
            )
            .child(div().flex_1())
            .when(row.has_fix, |line| {
                line.child(
                    Button::new(("fix", ix))
                        .xsmall()
                        .ghost()
                        .label("Fix…")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.open(ix, true, window, cx);
                        })),
                )
            });
        ListItem::new(ix)
            .w_full()
            .h(px(26.))
            .px_3()
            .selected(self.selected == Some(ix))
            .accessibility_label(row.message.clone())
            .child(line)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.selected = Some(ix);
                cx.notify();
                this.open(ix, false, window, cx);
            }))
            .into_any_element()
    }
}

impl Focusable for ProblemList {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ProblemList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.rows.is_empty() {
            let text = match &self.editor {
                Some(_) => "No problems found in this tab.",
                None => "Problems in the text of a query show up here.",
            };
            return v_flex()
                .size_full()
                .p_4()
                .track_focus(&self.focus_handle)
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(text)
                .into_any_element();
        }
        let list = uniform_list(
            "problems",
            self.rows.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                let range = range.start..range.end.min(this.rows.len());
                range.map(|ix| this.row(ix, cx)).collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full();
        v_flex()
            .size_full()
            .key_context("Tree")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &SelectDown, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &SelectUp, _, cx| this.step(false, cx)))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if let ("enter", Some(ix)) = (event.keystroke.key.as_str(), this.selected) {
                    this.open(ix, false, window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(list)
                    .vertical_scrollbar(&self.scroll),
            )
            .into_any_element()
    }
}
