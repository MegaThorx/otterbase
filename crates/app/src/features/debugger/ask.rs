//! Asks how to call a routine before it is debugged.

use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    component::{ActiveTheme as _, WindowExt as _, h_flex, v_flex},
    prelude::*,
    *,
};
use otterbase_core::{ConnectionProfile, debug::Launch};

use super::DebuggerTab;
use crate::{
    features::design::execute::{self, Arguments, Call, Loaded},
    state::State,
    ui,
};

const RUNS: &str = "The routine really runs, as it is saved on the server. At the end you \
                    choose whether to keep what it did to the database.";
const WAITS: &str = "Otterbase waits until something calls the function, in one of your tabs or in \
                     another program. That session then stands still for as long as you look, and \
                     keeps its locks.";
const TRIGGER: &str = "Only a trigger can call this function. Change a row that fires it.";

impl DebuggerTab {
    /// Reads the routine again, and asks for its arguments.
    pub fn ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_start() {
            self.load(true, window, cx);
        }
    }

    pub(super) fn show_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((connection, object)) = self.target() else {
            return;
        };
        let tab = cx.weak_entity();
        let name = object.name.to_string();
        execute::load(connection, object, window, cx, move |loaded, window, cx| {
            let connections = State::global(cx).connections.read(cx);
            let Some(profile) = connections.profile(connection).cloned() else {
                return;
            };
            match loaded {
                Loaded::Call(call) => ask_call(tab, call, name, profile, window, cx),
                Loaded::Trigger => ask_wait(tab, name, profile, window, cx),
            }
        });
    }
}

fn place(profile: &ConnectionProfile, cx: &App) -> impl IntoElement + use<> {
    h_flex()
        .gap_2()
        .text_sm()
        .child(profile.name.clone())
        .children(ui::environment_tag(profile.environment, cx))
}

fn note(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

fn flag(
    id: &'static str,
    label: &'static str,
    value: &Rc<Cell<bool>>,
) -> gpui_kit::component::checkbox::Checkbox {
    let changed = value.clone();
    ui::checkbox(id, label)
        .checked(value.get())
        .on_click(move |on, window, _| {
            changed.set(*on);
            window.refresh();
        })
}

fn ask_call(
    tab: WeakEntity<DebuggerTab>,
    call: Call,
    name: String,
    profile: ConnectionProfile,
    window: &mut Window,
    cx: &mut App,
) {
    let is_procedure = call.is_procedure();
    let arguments = Arguments::new(call, window, cx);
    let title = SharedString::from(format!("Debug {name}"));
    let asked = arguments.clone();
    let (at_first, by_itself) = (Rc::new(Cell::new(true)), Rc::new(Cell::new(false)));
    // On the first checkbox, Enter would clear it instead of starting.
    let rest = cx.focus_handle();
    let held = rest.clone();
    ui::open_dialog(window, cx, move |dialog, _, cx| {
        let waits = (tab.clone(), at_first.clone());
        let wait = ui::button("wait")
            .label("Wait for a call")
            .tooltip(WAITS)
            .on_click(move |_, window, cx| {
                window.close_dialog(cx);
                let (tab, first) = &waits;
                let _ = tab.update(cx, |tab, cx| {
                    tab.start(Launch::Wait, first.get(), true, window, cx)
                });
            });
        let (tab, run) = (tab.clone(), arguments.clone());
        let (first, outside) = (at_first.clone(), by_itself.clone());
        let is_outside = by_itself.get();
        let runs = match is_outside {
            true => {
                "The routine really runs, as it is saved on the server. Whatever it does to the \
                 database stays."
            }
            false => RUNS,
        };
        dialog
            .title(title.clone())
            .w(px(600.))
            .child(
                v_flex()
                    .track_focus(&held)
                    .gap_3()
                    .child(place(&profile, cx))
                    .child(note(runs, cx))
                    .child(arguments.view(cx))
                    .child(flag("at-first", "Stop at the first statement", &at_first))
                    .when(is_procedure, |this| {
                        this.child(flag(
                            "by-itself",
                            "Run outside a transaction, for a procedure that commits by itself",
                            &by_itself,
                        ))
                    }),
            )
            .footer(ui::dialog_footer_with(wait, "Debug"))
            .on_ok(move |_, window, cx| {
                let launch = Launch::Call {
                    sql: run.sql(cx),
                    in_transaction: !outside.get(),
                };
                let (tab, first) = (tab.clone(), first.get());
                window.defer(cx, move |window, cx| {
                    let _ = tab.update(cx, |tab, cx| tab.start(launch, first, true, window, cx));
                });
                true
            })
    });
    rest.focus(window, cx);
    asked.focus(window, cx);
    ui::hold_focus(window, cx);
}

fn ask_wait(
    tab: WeakEntity<DebuggerTab>,
    name: String,
    profile: ConnectionProfile,
    window: &mut Window,
    cx: &mut App,
) {
    let title = SharedString::from(format!("Debug {name}"));
    let at_first = Rc::new(Cell::new(true));
    // On the first checkbox, Enter would clear it instead of starting.
    let rest = cx.focus_handle();
    let held = rest.clone();
    ui::open_dialog(window, cx, move |dialog, _, cx| {
        let (tab, first) = (tab.clone(), at_first.clone());
        dialog
            .title(title.clone())
            .w(px(520.))
            .child(
                v_flex()
                    .track_focus(&held)
                    .gap_3()
                    .child(place(&profile, cx))
                    .child(note(TRIGGER, cx))
                    .child(note(WAITS, cx))
                    .child(flag("at-first", "Stop at the first statement", &at_first)),
            )
            .footer(ui::dialog_footer("Wait for a call"))
            .on_ok(move |_, window, cx| {
                let (tab, first) = (tab.clone(), first.get());
                window.defer(cx, move |window, cx| {
                    let _ = tab.update(cx, |tab, cx| {
                        tab.start(Launch::Wait, first, true, window, cx);
                    });
                });
                true
            })
    });
    rest.focus(window, cx);
    ui::hold_focus(window, cx);
}
