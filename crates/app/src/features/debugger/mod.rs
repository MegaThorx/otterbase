//! Going through a routine step by step: a tab with its code, breakpoints,
//! callers, and variables.

mod ask;
mod marks;
mod output;
mod setup;
#[cfg(test)]
mod tests;
mod variables;
mod view;

use gpui_kit::{App, Context, Window};
use otterbase_core::{
    catalog::{ObjectKind, ObjectRef, Routine},
    debug::Command as Step,
};
use uuid::Uuid;

pub use view::DebuggerTab;

use crate::{
    features::object,
    registry::{Command, Menu, Place, Registry, Saved, TreeAction, TreeNode},
    shell,
    state::State,
};

const CONTEXT: &str = "Debugger";

type Act = fn(&mut DebuggerTab, &mut Window, &mut Context<DebuggerTab>);

pub fn register(registry: &mut Registry) {
    registry.document::<DebuggerTab>();
    registry.tree_action(TreeAction::new(
        "Debug…",
        "1 open",
        can_debug,
        |node, window, cx| {
            if let TreeNode::Object { connection, object } = node {
                open(*connection, object.clone(), window, cx);
            }
        },
    ));
    registry.command(
        Command::new(
            "debugger.debug",
            "Debug the selected routine…",
            |window, cx| {
                if let Some(tab) = shell::active::<DebuggerTab>(cx) {
                    tab.update(cx, |tab, cx| tab.ask(window, cx));
                } else if let Some(TreeNode::Object { connection, object }) =
                    object::any_current(cx)
                {
                    open(connection, object, window, cx);
                }
            },
        )
        .menu(Menu::Query, "7 debug")
        .place(Place::new(
            "With a routine that can be debugged",
            |cx| match shell::active::<DebuggerTab>(cx) {
                Some(tab) => tab.read(cx).can_start(),
                None => object::any_current(cx).is_some_and(|node| can_debug(&node, cx)),
            },
        )),
    );

    macro_rules! on_tab {
        ($($id:literal, $title:literal, $keys:literal, $enabled:expr, $run:expr;)*) => {
            $(
                registry.command(
                    Command::new($id, $title, |window, cx| {
                        let run: Act = $run;
                        if let Some(tab) = shell::active::<DebuggerTab>(cx) {
                            tab.update(cx, |tab, cx| run(tab, window, cx));
                        }
                    })
                    .menu(Menu::Query, "7 debug")
                    .shortcut($keys)
                    .context(CONTEXT)
                    .place(Place::new("In the debugger", |cx| {
                        let enabled: fn(&DebuggerTab) -> bool = $enabled;
                        shell::active::<DebuggerTab>(cx).is_some_and(|tab| enabled(tab.read(cx)))
                    })),
                );
            )*
        };
    }
    on_tab! {
        "debugger.continue", "Continue to the next breakpoint", "f9",
            DebuggerTab::can_step, |tab, _, cx| tab.go(Step::Continue, cx);
        "debugger.over", "Step over", "f8",
            DebuggerTab::can_step, |tab, _, cx| tab.go(Step::StepOver, cx);
        "debugger.into", "Step into", "f7",
            DebuggerTab::can_step, |tab, _, cx| tab.go(Step::StepInto, cx);
        "debugger.out", "Step out", "shift-f8",
            DebuggerTab::can_step_out, |tab, _, cx| tab.go(Step::StepOut, cx);
        "debugger.stop", "Stop debugging", "ctrl-f2",
            DebuggerTab::is_active, |tab, _, cx| tab.stop(cx);
        "debugger.breakpoint", "Set or remove a breakpoint", "ctrl-f8",
            DebuggerTab::has_source, |tab, _, cx| tab.toggle_at_cursor(cx);
    }
}

/// What the catalog knows about a routine.
fn routine(connection: Uuid, object: &ObjectRef, cx: &App) -> Option<Routine> {
    let catalog = State::global(cx).catalogs.read(cx).catalog(connection)?;
    let schema = catalog.schema(&object.name.schema)?;
    let signature = object.detail.as_deref().unwrap_or_default();
    let routine = schema.routine(object.kind, &object.name.name, signature)?;
    Some(routine.clone())
}

/// Whether the server of this connection has a debugger for the routine.
pub fn applies(connection: Uuid, object: &ObjectRef, cx: &App) -> bool {
    if !matches!(object.kind, ObjectKind::Routine(_)) {
        return false;
    }
    let connections = State::global(cx).connections.read(cx);
    let debugger = connections
        .connection(connection)
        .and_then(|connection| connection.driver().debugger());
    debugger.is_some_and(|debugger| {
        routine(connection, object, cx).is_some_and(|routine| debugger.can_debug(&routine))
    })
}

fn can_debug(node: &TreeNode, cx: &App) -> bool {
    match node {
        TreeNode::Object { connection, object } => applies(*connection, object, cx),
        _ => false,
    }
}

/// Shows the tab of a routine and asks how to call it.
pub fn open(connection: Uuid, object: ObjectRef, window: &mut Window, cx: &mut App) {
    let known = shell::find::<DebuggerTab>(cx, |tab| tab.is_for(connection, &object));
    let tab = match known {
        Some(tab) => {
            shell::show(&tab, window, cx);
            tab
        }
        None => {
            let saved = Saved {
                connection: Some(connection),
                state: view::state(&object, &[]),
                ..Saved::default()
            };
            shell::open::<DebuggerTab>(saved, window, cx)
        }
    };
    tab.update(cx, |tab, cx| tab.ask(window, cx));
}
