//! The variables and callers beside the code.

use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    assets::IconName,
    base::actions::{SelectDown, SelectUp},
    component::{
        Icon, Sizable as _, WindowExt as _, h_flex,
        input::{Editor, EditorState, InputEvent},
        list::ListItem,
        resizable::{resizable_panel, v_resizable},
        scroll::ScrollableElement as _,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::debug::{Command, Variable};

use super::DebuggerTab;
use crate::{
    registry::RunCommand,
    ui::{self, ActiveLook as _, Letters as _, size},
};

const ROW: Pixels = px(30.);

/// The shares of the columns.
const NAME: f32 = 0.34;
const VALUE: f32 = 0.33;
const TYPE: f32 = 0.33;

fn cell(share: f32) -> Div {
    div()
        .w(relative(share))
        .flex_shrink_0()
        .px(size(10.))
        .truncate()
}

/// The variables in the order they are shown, with titles between them.
pub(super) enum Row {
    Title(&'static str),
    /// What the columns below are.
    Head,
    Variable(usize),
    Unreadable(SharedString),
    /// What the marked values are.
    Changed,
}

fn title(text: &'static str) -> Div {
    h_flex().h(ROW).px(size(16.)).part_title().child(text)
}

impl DebuggerTab {
    pub(super) fn arrange(&mut self) {
        self.rows.clear();
        let Some(stop) = &self.stop else {
            return;
        };
        let all = || stop.variables.iter().enumerate();
        for (name, is_argument) in [("Arguments", true), ("Variables", false)] {
            let mut some = all()
                .filter(|(_, variable)| variable.is_argument == is_argument)
                .peekable();
            if some.peek().is_some() {
                self.rows.extend([Row::Title(name), Row::Head]);
                self.rows.extend(some.map(|(ix, _)| Row::Variable(ix)));
            }
        }
        if stop.variables.iter().any(|variable| variable.has_changed) {
            self.rows.push(Row::Changed);
        }
        if !stop.unreadable.is_empty() {
            self.rows.push(Row::Title("The server doesn't show these"));
            let names = stop.unreadable.iter();
            self.rows
                .extend(names.map(|name| Row::Unreadable(name.clone().into())));
        }
        let is_there = |ix: &usize| matches!(self.rows.get(*ix), Some(Row::Variable(_)));
        self.selected = self.selected.filter(is_there);
    }

    fn step_row(&mut self, down: bool, cx: &mut Context<Self>) {
        let is_row = |ix: &usize| matches!(self.rows[*ix], Row::Variable(_));
        let next = match (self.selected, down) {
            (Some(ix), true) => (ix + 1..self.rows.len()).find(is_row),
            (Some(ix), false) => (0..ix).rev().find(is_row),
            (None, _) => (0..self.rows.len()).find(is_row),
        };
        if let Some(ix) = next {
            self.selected = Some(ix);
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let look = *cx.look();
        let muted = look.quiet;
        let variable = match &self.rows[ix] {
            Row::Title(text) => return title(text).into_any_element(),
            Row::Head => {
                let cells = [("Name", NAME), ("Value", VALUE), ("Type", TYPE)];
                let head = h_flex()
                    .w_full()
                    .h(ROW)
                    .rounded_t(size(14.))
                    .bg(look.window)
                    .small_text()
                    .title_font()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .children(cells.map(|(name, share)| cell(share).child(name)));
                return div().w_full().px(size(16.)).child(head).into_any_element();
            }
            Row::Changed | Row::Unreadable(_) => {
                let text = match &self.rows[ix] {
                    Row::Unreadable(name) => name.clone(),
                    _ => "Marked values were changed by the last step.".into(),
                };
                return h_flex()
                    .h(ROW)
                    .px(size(16.))
                    .small_text()
                    .text_color(muted)
                    .child(text)
                    .into_any_element();
            }
            Row::Variable(ix) => self.stop.as_ref().and_then(|stop| stop.variables.get(*ix)),
        };
        let Some(variable) = variable else {
            return div().into_any_element();
        };
        let value: SharedString = match &variable.value {
            // Only the first line fits, and long ones take time to lay out.
            Some(value) => {
                let start: String = value.chars().take(300).collect();
                start.replace(['\n', '\t'], " ").into()
            }
            None => "NULL".into(),
        };
        let is_last = !matches!(self.rows.get(ix + 1), Some(Row::Variable(_)));
        let line = h_flex()
            .size_full()
            .min_w_0()
            .body()
            .child(cell(NAME).child(variable.name.clone()))
            .child(
                cell(VALUE)
                    .h_full()
                    .line_height(ROW)
                    .when(variable.has_changed, |this| this.bg(look.changed))
                    .when(variable.value.is_none(), |this| this.text_color(muted))
                    .child(value),
            )
            .child(
                cell(TYPE)
                    .text_color(muted)
                    .child(variable.type_name.clone()),
            );
        let row = ListItem::new(ix)
            .w_full()
            .h(ROW - px(1.))
            .p_0()
            .rounded_none()
            .when(is_last, |this| this.rounded_b(size(14.)))
            .selected(self.selected == Some(ix))
            .accessibility_label(SharedString::from(variable.name.clone()))
            .child(line)
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.selected = Some(ix);
                this.list_focus.focus(window, cx);
                if event.click_count() == 2 {
                    this.edit_variable(ix, window, cx);
                }
                cx.notify();
            }));
        let row = div()
            .w_full()
            .h(ROW)
            .border_t_1()
            .border_color(look.row_line)
            .bg(look.window)
            .when(is_last, |this| this.rounded_b(size(14.)))
            .child(row);
        div().w_full().px(size(16.)).child(row).into_any_element()
    }

    /// Shows the whole value, to change it if that is possible.
    fn edit_variable(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Row::Variable(ix)) = self.rows.get(ix) else {
            return;
        };
        let variable = self.stop.as_ref().and_then(|stop| stop.variables.get(*ix));
        if let (Some(variable), true) = (variable.cloned(), self.is_stopped()) {
            show_value(cx.weak_entity(), variable, window, cx);
        }
    }

    pub(super) fn set_value(
        &mut self,
        variable: &Variable,
        value: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if value != variable.value {
            self.send(Command::SetValue {
                name: variable.name.clone(),
                line: variable.line,
                value,
            });
            cx.notify();
        }
    }

    fn variables(&self, cx: &mut Context<Self>) -> AnyElement {
        let hint = |text: &'static str| {
            div()
                .px(size(16.))
                .py(size(12.))
                .body()
                .text_color(cx.look().quiet)
                .child(text)
        };
        let body = match &self.stop {
            None => {
                hint("Variables are shown here while the routine stands still.").into_any_element()
            }
            Some(_) if self.rows.is_empty() => hint("There are none.").into_any_element(),
            Some(_) => uniform_list(
                "variables",
                self.rows.len(),
                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    let range = range.start..range.end.min(this.rows.len());
                    range.map(|ix| this.row(ix, cx)).collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.scroll)
            .size_full()
            .into_any_element(),
        };
        div()
            .id("variables-list")
            .key_context("Tree")
            .track_focus(&self.list_focus)
            .relative()
            .size_full()
            .on_action(cx.listener(|this, _: &SelectUp, _, cx| this.step_row(false, cx)))
            .on_action(cx.listener(|this, _: &SelectDown, _, cx| this.step_row(true, cx)))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if let ("enter", Some(ix)) = (event.keystroke.key.as_str(), this.selected) {
                    this.edit_variable(ix, window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(body)
            .vertical_scrollbar(&self.scroll)
            .into_any_element()
    }

    fn callers(&self, cx: &mut Context<Self>) -> AnyElement {
        let look = *cx.look();
        let frames = self.stop.iter().flat_map(|stop| {
            let shown = stop.frame;
            stop.frames
                .iter()
                .enumerate()
                .map(move |(ix, frame)| (ix, frame, ix == shown))
        });
        let rows = frames.map(|(ix, frame, is_shown)| {
            let is_selected = match self.looked_at {
                Some(other) => other == ix,
                None => is_shown,
            };
            let label = SharedString::from(format!("{}, line {}", frame.name, frame.line));
            let arguments: String = frame.arguments.chars().take(300).collect();
            ListItem::new(ix)
                .w_full()
                .h(px(34.))
                .px(size(12.))
                .rounded(size(12.))
                .when(!is_selected, |this| this.bg(look.window))
                .selected(is_selected)
                .accessibility_label(label)
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap(size(8.))
                        .body()
                        .child(
                            Icon::new(match ix {
                                0 => IconName::ArrowRight,
                                _ => IconName::CornerDownRight,
                            })
                            .xsmall()
                            .text_color(look.quiet),
                        )
                        .child(div().flex_shrink_0().child(frame.name.clone()))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .small_text()
                                .text_color(look.quiet)
                                .child(arguments.replace(['\n', '\t'], " ")),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .small_text()
                                .text_color(look.quiet)
                                .child(format!("line {}", frame.line)),
                        ),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.select_frame(ix, window, cx);
                }))
        });
        let rows: Vec<_> = rows.collect();
        v_flex()
            .size_full()
            .child(title("Call stack"))
            .child(
                div()
                    .id("callers")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(size(16.))
                    .pb(size(12.))
                    .child(v_flex().gap(size(8.)).children(rows)),
            )
            .into_any_element()
    }

    pub(super) fn side(&self, cx: &mut Context<Self>) -> AnyElement {
        let is_hidden = self.stop.as_ref().zip(self.looked_at).is_some();
        let variables = match is_hidden {
            true => div()
                .px(size(16.))
                .py(size(12.))
                .body()
                .text_color(cx.look().quiet)
                .child(
                    "The variables of this caller can't be read, because the debugger never \
                     stopped in it. Step into a call to see those of its caller.",
                )
                .into_any_element(),
            false => self.variables(cx),
        };
        div()
            .size_full()
            .border_l_1()
            .border_color(cx.look().line)
            .when(self.is_stale, |this| this.opacity(0.5))
            .child(
                v_resizable("debugger-side")
                    .child(resizable_panel().child(variables))
                    .child(resizable_panel().size(px(170.)).child(self.callers(cx))),
            )
            .into_any_element()
    }
}

pub(super) fn show_value(
    tab: WeakEntity<DebuggerTab>,
    variable: Variable,
    window: &mut Window,
    cx: &mut App,
) {
    let text = variable.value.clone().unwrap_or_default();
    let editor = cx.new(|cx| {
        EditorState::new(window, cx)
            .line_number(false)
            .soft_wrap(true)
            .default_value(text)
    });
    let is_null = Rc::new(Cell::new(variable.value.is_none()));
    let can_set = variable.can_set && !variable.is_cut;
    let title = SharedString::from(format!("{} {}", variable.name, variable.type_name));
    let shown = editor.clone();
    let typed = is_null.clone();
    let set: Rc<dyn Fn(&mut App)> = {
        let (variable, editor, is_null) = (variable.clone(), editor.clone(), is_null.clone());
        Rc::new(move |cx| {
            let value = (!is_null.get()).then(|| editor.read(cx).value().to_string());
            let _ = tab.update(cx, |tab, cx| tab.set_value(&variable, value, cx));
        })
    };
    window
        .subscribe(&editor, cx, move |_, event, window, _| {
            if matches!(event, InputEvent::Change) && typed.get() {
                typed.set(false);
                window.refresh();
            }
        })
        .detach();
    ui::open_dialog(window, cx, move |dialog, _, cx| {
        let look = *cx.look();
        let note = match (variable.is_cut, variable.can_set) {
            (true, _) => Some("This is only the start of the value, so it can't be changed here."),
            (_, false) => Some("This one can't be changed."),
            _ => None,
        };
        let changed = is_null.clone();
        let entered = set.clone();
        let content = v_flex()
            .gap(size(12.))
            .child(
                div()
                    .h(size(160.))
                    .border_1()
                    .border_color(look.line)
                    .rounded(size(8.))
                    .overflow_hidden()
                    // Enter adds a line, so the keys that run a query set it.
                    .on_action(move |action: &RunCommand, window, cx| {
                        if action.id != "query.run" || !can_set {
                            return cx.propagate();
                        }
                        entered(cx);
                        window.close_dialog(cx);
                    })
                    .child(
                        Editor::new(&editor)
                            .readonly(!can_set)
                            .bordered(false)
                            .h(relative(1.))
                            .aria_label("Value"),
                    ),
            )
            .children(note.map(|note| div().body().text_color(look.quiet).child(note)))
            .when(can_set, |this| {
                this.child(
                    ui::checkbox("null", "NULL")
                        .checked(is_null.get())
                        .on_click(move |on, window, _| {
                            changed.set(*on);
                            window.refresh();
                        }),
                )
            });
        let dialog = dialog.title(title.clone()).w(px(520.)).child(content);
        if !can_set {
            return dialog;
        }
        let set = set.clone();
        dialog
            .footer(ui::dialog_footer("Set"))
            .on_ok(move |_, _, cx| {
                set(cx);
                true
            })
    });
    shown.update(cx, |editor, cx| {
        editor.focus(window, cx);
        let end = editor.text().len();
        editor.set_selected_range(0..end, cx);
    });
    ui::hold_focus(window, cx);
}
