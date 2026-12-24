//! What is kept of a diagram, and the list of those that were kept.

use gpui_kit::{
    App, Entity, SharedString, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::diagram::{Contents, Look};
use otterbase_store::StoredDiagram;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{DiagramDocument, open_kept};
use crate::{
    registry::Saved,
    shell,
    state::{State, links, notices},
    ui,
};

#[derive(Clone, Serialize, Deserialize)]
pub struct Kept {
    pub id: Uuid,
    /// One that the user gave.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub contents: Contents,
    #[serde(default)]
    pub look: Look,
}

impl Kept {
    pub fn new(contents: Contents) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: None,
            contents,
            look: Look::default(),
        }
    }

    pub fn read(state: Value) -> Option<Self> {
        serde_json::from_value(state).ok()
    }

    pub fn state(&self) -> Value {
        serde_json::to_value(self).unwrap_or_default()
    }

    pub fn saved(&self, connection: Option<Uuid>) -> Saved {
        Saved {
            connection,
            state: self.state(),
            text: String::new(),
        }
    }

    pub fn title(&self) -> SharedString {
        title(self.name.as_deref(), &self.contents)
    }
}

pub fn title(name: Option<&str>, contents: &Contents) -> SharedString {
    match (name, &contents.schema, &contents.around) {
        (Some(name), ..) => name.to_owned().into(),
        (None, Some(schema), _) => format!("Diagram: {schema}").into(),
        (None, None, Some((table, _))) => format!("Diagram: {}", table.name).into(),
        (None, None, None) => "Diagram".into(),
    }
}

/// Lets the user choose among the diagrams of the active connection.
pub fn choose(window: &mut Window, cx: &mut App) {
    let connections = State::global(cx).connections.clone();
    let Some(connection) = connections.read(cx).active() else {
        return;
    };
    let Some(place) = links::place(connection, cx) else {
        return;
    };
    let saved = State::global(cx).store.diagrams().list(&place);
    window
        .spawn(cx, async move |cx| {
            let saved = saved.recv().await;
            let _ = cx.update(|window, cx| match saved {
                Ok(diagrams) => show(connection, diagrams, window, cx),
                Err(error) => {
                    notices::error("The diagrams can't be read", error.to_string(), cx);
                }
            });
        })
        .detach();
}

struct Chooser {
    connection: Uuid,
    diagrams: Vec<(StoredDiagram, Kept)>,
}

fn show(connection: Uuid, diagrams: Vec<StoredDiagram>, window: &mut Window, cx: &mut App) {
    let diagrams = diagrams.into_iter().filter_map(|diagram| {
        let kept = Kept::read(diagram.state.clone())?;
        Some((diagram, kept))
    });
    let chooser: Entity<Chooser> = cx.new(|_| Chooser {
        connection,
        diagrams: diagrams.collect(),
    });
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title("Open a diagram")
            .w(px(460.))
            .child(chooser.clone())
    });
}

impl Chooser {
    fn delete(&mut self, id: Uuid, cx: &mut Context<Self>) {
        self.diagrams.retain(|(diagram, _)| diagram.id != id);
        let store = State::global(cx).store.clone();
        notices::report(store.diagrams().delete(id), cx);
        cx.notify();
    }
}

impl Render for Chooser {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, hover) = (theme.muted_foreground, theme.list_hover);
        if self.diagrams.is_empty() {
            return v_flex()
                .py_4()
                .gap_1()
                .items_center()
                .text_sm()
                .text_color(muted)
                .child("There are no diagrams of this database yet.")
                .child("Open one from the menu of a schema or a table.")
                .into_any_element();
        }
        let connection = self.connection;
        let rows = self.diagrams.iter().map(|(diagram, kept)| {
            let id = diagram.id;
            let opened = kept.clone();
            // An open one would only be written again.
            let is_open = shell::find::<DiagramDocument>(cx, |tab| tab.id == id).is_some();
            h_flex()
                .id(SharedString::from(id.to_string()))
                .h(px(34.))
                .px_2()
                .gap_2()
                .rounded(theme.radius)
                .cursor_pointer()
                .hover(|this| this.bg(hover))
                .child(Icon::new(IconName::Workflow).small().text_color(muted))
                .child(div().flex_1().min_w_0().truncate().child(kept.title()))
                .when(is_open, |this| {
                    this.child(div().text_xs().text_color(muted).child("open"))
                })
                .when(!is_open, |this| {
                    this.child(
                        Button::new("delete")
                            .icon(IconName::Trash)
                            .xsmall()
                            .ghost()
                            .tooltip("Delete this diagram")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.delete(id, cx);
                            })),
                    )
                })
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    let connections = State::global(cx).connections.clone();
                    connections
                        .update(cx, |connections, cx| drop(connections.open(connection, cx)));
                    open_kept(connection, opened.clone(), window, cx);
                })
        });
        let rows: Vec<_> = rows.collect();
        v_flex()
            .id("diagrams")
            .max_h(px(420.))
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }
}

/// Asks for another name.
pub fn rename(document: &Entity<DiagramDocument>, window: &mut Window, cx: &mut App) {
    let title = document.read(cx).kept(cx).title();
    let document = document.downgrade();
    let done = move |name: String, _: &mut Window, cx: &mut App| {
        let _ = document.update(cx, |document, cx| document.rename(name, cx));
    };
    ui::ask_text("Name of the diagram", &title, "Rename", done, window, cx);
}
