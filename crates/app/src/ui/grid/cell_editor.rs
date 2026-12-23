//! The field that opens inside a cell, with suggestions that fit its type.

use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _,
        calendar::{Calendar, CalendarEvent, CalendarState, Date},
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{TypeCategory, data::json};

use super::{GridView, edits::RowId};

pub const CONTEXT: &str = "CellEditor";

actions!(
    cell_editor,
    [Accept, AcceptUp, Next, Previous, Cancel, Up, Down]
);

pub fn bind(cx: &mut App) {
    let input = Some("CellEditor > Input");
    cx.bind_keys([
        KeyBinding::new("enter", Accept, input),
        KeyBinding::new("shift-enter", AcceptUp, input),
        KeyBinding::new("tab", Next, input),
        KeyBinding::new("shift-tab", Previous, input),
        KeyBinding::new("escape", Cancel, input),
        KeyBinding::new("up", Up, input),
        KeyBinding::new("down", Down, input),
    ]);
}

/// Where the selection goes once a value is accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Then {
    Stay,
    Down,
    Up,
    Right,
    Left,
}

pub struct CellEditor {
    row: RowId,
    column: usize,
    category: TypeCategory,
    type_name: String,
    view: WeakEntity<GridView>,
    /// Around the field and what pops up with it.
    handle: FocusHandle,
    pub input: Entity<InputState>,
    /// The text when it opened. If it is the same at the end, nothing was
    /// changed.
    before: SharedString,
    /// Something was typed, so an empty text is meant.
    is_touched: bool,
    choices: Vec<SharedString>,
    /// Only those that contain what was typed.
    matching: Vec<SharedString>,
    chosen: Option<usize>,
    calendar: Option<Entity<CalendarState>>,
    problem: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

/// What to open an editor with.
pub struct Opening {
    pub row: RowId,
    pub column: usize,
    pub category: TypeCategory,
    pub type_name: String,
    pub text: Option<String>,
    /// Typed over the cell, in place of its value.
    pub typed: Option<String>,
    pub choices: Vec<SharedString>,
}

impl CellEditor {
    pub fn new(
        opening: Opening,
        view: WeakEntity<GridView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let value = opening.text.unwrap_or_default();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(value.clone()));
        let before = input.read(cx).value();
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            match &opening.typed {
                Some(typed) => {
                    input.set_value(typed.clone(), window, cx);
                    let end = input.value().len();
                    input.set_selected_range(end..end, cx);
                }
                None => input.select_all(window, cx),
            }
        });
        let has_date =
            opening.type_name.starts_with("date") || opening.type_name.starts_with("timestamp");
        let calendar = (has_date && !opening.type_name.contains("range")).then(|| {
            cx.new(|cx| {
                let mut calendar = CalendarState::new(window, cx);
                if let Some(day) = value.get(..10).and_then(|day: &str| day.parse().ok()) {
                    calendar.set_date(Date::Single(Some(day)), window, cx);
                }
                calendar
            })
        });
        let mut subscriptions = vec![cx.subscribe_in(&input, window, |this, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.is_touched = true;
                this.problem = None;
                this.filter(cx);
            }
        })];
        let handle = cx.focus_handle();
        // Clicking elsewhere accepts, as in a spreadsheet. The calendar is
        // not elsewhere.
        subscriptions.push(cx.on_focus_out(&handle, window, |this, _, window, cx| {
            this.finish(Then::Stay, true, window, cx);
        }));
        if let Some(calendar) = &calendar {
            subscriptions.push(
                cx.subscribe_in(calendar, window, |this, _, event, window, cx| {
                    let CalendarEvent::Selected(date) = event;
                    if let Some(day) = date.format("%Y-%m-%d") {
                        this.pick_day(&day, window, cx);
                    }
                }),
            );
        }
        let mut this = Self {
            row: opening.row,
            column: opening.column,
            category: opening.category,
            type_name: opening.type_name,
            view,
            handle,
            input,
            before,
            is_touched: opening.typed.is_some(),
            matching: opening.choices.clone(),
            choices: opening.choices,
            chosen: None,
            calendar,
            problem: None,
            _subscriptions: subscriptions,
        };
        match opening.typed {
            Some(_) => this.filter(cx),
            None => {
                this.chosen = this
                    .matching
                    .iter()
                    .position(|choice| *choice == this.before);
            }
        }
        this
    }

    pub fn place(&self) -> (RowId, usize) {
        (self.row, self.column)
    }

    /// As if Enter was pressed, but the selection stays.
    pub fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish(Then::Stay, false, window, cx);
    }

    fn filter(&mut self, cx: &mut Context<Self>) {
        let typed = self.input.read(cx).value().to_lowercase();
        let matches = |choice: &&SharedString| choice.to_lowercase().contains(&typed);
        self.matching = self.choices.iter().filter(matches).cloned().collect();
        // Those that start with it are more likely what is meant.
        self.matching
            .sort_by_key(|choice| !choice.to_lowercase().starts_with(&typed));
        self.chosen = (!typed.is_empty() && !self.matching.is_empty()).then_some(0);
        cx.notify();
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        if self.matching.is_empty() {
            return;
        }
        let last = self.matching.len() - 1;
        self.chosen = Some(match self.chosen {
            Some(chosen) => chosen.saturating_add_signed(by).min(last),
            None if by > 0 => 0,
            None => last,
        });
        self.is_touched = true;
        cx.notify();
    }

    fn pick_day(&mut self, day: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            let old = input.value();
            let rest = old.get(..10).filter(|start| {
                start.char_indices().all(|(ix, c)| match ix {
                    4 | 7 => c == '-',
                    _ => c.is_ascii_digit(),
                })
            });
            let text = match rest {
                Some(_) => format!("{day}{}", &old[10..]),
                None if self.type_name.starts_with("timestamp") => format!("{day} 00:00:00"),
                None => day.to_owned(),
            };
            input.set_value(text, window, cx);
            input.focus(window, cx);
        });
        self.is_touched = true;
        cx.notify();
    }

    /// Hands the text to the grid, unless it can't be meant.
    fn finish(&mut self, then: Then, is_blur: bool, window: &mut Window, cx: &mut Context<Self>) {
        let mut text = self.input.read(cx).value();
        if !is_blur
            && self.is_touched
            && let Some(choice) = self.chosen.and_then(|ix| self.matching.get(ix))
        {
            text = choice.clone();
        }
        if !self.choices.is_empty() && !text.is_empty() && !self.choices.contains(&text) {
            self.problem = Some("Choose one of the values.".into());
        } else if self.category == TypeCategory::Number
            && !self.type_name.starts_with("money")
            && !is_number(&text)
        {
            self.problem = Some("This isn't a number.".into());
        } else if self.category == TypeCategory::Json
            && self.is_touched
            && !text.trim().is_empty()
            && let Err(problem) = json::check(&text)
        {
            self.problem = Some(format!("This isn't JSON. {problem}").into());
        }
        if self.problem.is_some() && !is_blur {
            return cx.notify();
        }
        let is_changed = self.is_touched && (text != self.before || self.before.is_empty());
        let value = (self.problem.is_none() && is_changed).then(|| text.to_string());
        let (view, place) = (self.view.clone(), self.place());
        // The grid drops this editor, so it can't be in use any more then.
        window.defer(cx, move |window, cx| {
            let _ = view.update(cx, |view, cx| {
                view.finish_edit(place, value, then, !is_blur, window, cx);
            });
        });
    }

    fn popup(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let theme = cx.theme();
        let frame = v_flex()
            .occlude()
            .mt_1()
            .p_1()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius)
            .shadow_md();
        let content = if let Some(problem) = &self.problem {
            frame
                .px_2()
                .text_sm()
                .text_color(theme.danger)
                .child(problem.clone())
                .into_any_element()
        } else if let Some(calendar) = &self.calendar {
            frame
                .child(Calendar::new(calendar).small())
                .into_any_element()
        } else if !self.matching.is_empty() {
            let choices = self.matching.iter().enumerate().map(|(ix, choice)| {
                let picked = choice.clone();
                div()
                    .id(("choice", ix))
                    .px_2()
                    .py_0p5()
                    .rounded(theme.radius / 2.)
                    .text_sm()
                    .when(self.chosen == Some(ix), |row| {
                        row.bg(theme.accent).text_color(theme.accent_foreground)
                    })
                    .hover(|row| row.bg(theme.accent))
                    .child(match choice.is_empty() {
                        true => "(empty)".into(),
                        false => choice.clone(),
                    })
                    // Before the input loses the focus.
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            this.is_touched = true;
                            this.chosen = this.matching.iter().position(|c| *c == picked);
                            this.finish(Then::Stay, false, window, cx);
                        }),
                    )
            });
            frame
                .id("choices")
                .min_w(px(140.))
                .max_h(px(260.))
                .overflow_y_scroll()
                .children(choices.collect::<Vec<_>>())
                .into_any_element()
        } else {
            return None;
        };
        Some(deferred(anchored().snap_to_window().child(content)).with_priority(1))
    }
}

/// Whether the server could read this as a number. It has the last word.
fn is_number(text: &str) -> bool {
    let text = text.trim().replace('_', "");
    let digits = text.trim_start_matches(['-', '+']).to_ascii_lowercase();
    let based = |prefix: &str, base: u32| {
        digits
            .strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_digit(base)))
    };
    text.is_empty()
        || text.parse::<f64>().is_ok()
        || based("0x", 16)
        || based("0o", 8)
        || based("0b", 2)
}

impl Render for CellEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let color = match self.problem.is_some() {
            true => theme.danger,
            false => theme.ring,
        };
        div()
            .id("cell-editor")
            .key_context(CONTEXT)
            .track_focus(&self.handle)
            .size_full()
            .flex()
            .items_center()
            .bg(theme.background)
            .border_1()
            .border_color(color)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_action(cx.listener(|this, _: &Accept, window, cx| {
                this.finish(Then::Down, false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &AcceptUp, window, cx| {
                this.finish(Then::Up, false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Next, window, cx| {
                this.finish(Then::Right, false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Previous, window, cx| {
                this.finish(Then::Left, false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Cancel, window, cx| {
                let (view, place) = (this.view.clone(), this.place());
                window.defer(cx, move |window, cx| {
                    let _ = view.update(cx, |view, cx| {
                        view.finish_edit(place, None, Then::Stay, true, window, cx);
                    });
                });
            }))
            .on_action(cx.listener(|this, _: &Up, _, cx| this.step(-1, cx)))
            .on_action(cx.listener(|this, _: &Down, _, cx| this.step(1, cx)))
            .child(
                Input::new(&self.input)
                    .small()
                    .appearance(false)
                    .aria_label("Value"),
            )
            .children(self.popup(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::is_number;

    #[test]
    fn knows_numbers() {
        for text in [
            "", "1", "-1.50", "1e400", "NaN", "Infinity", "0xFF", "1_000", " 3 ",
        ] {
            assert!(is_number(text), "{text}");
        }
        for text in ["abc", "1,5", "0x", "1.2.3", "--1"] {
            assert!(!is_number(text), "{text}");
        }
    }
}
