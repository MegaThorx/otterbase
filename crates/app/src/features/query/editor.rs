use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Editor, EditorState, InputEvent, RopeExt as _},
        menu::{DropdownMenu as _, PopupMenuItem},
        resizable::{resizable_panel, v_resizable},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::Session;
use serde_json::json;
use uuid::Uuid;

use super::PAGE_ROWS;
use crate::{
    registry::{Document, DocumentEvent, Saved, commands},
    state::{State, connections::ConnectionsEvent},
    ui::{self, DraggedObject, Results},
};

pub struct QueryEditor {
    number: u64,
    pub editor: Entity<EditorState>,
    pub results: Entity<Results>,
    connection: Option<Uuid>,
    /// This tab's own session, so tabs never wait for each other and each has
    /// its own transaction. Opened when it is first needed.
    session: Option<Session>,
    /// Opens the session. Dropping it stops that.
    connecting: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// Numbers new tabs, starting after those that came back.
#[derive(Default)]
struct LastNumber(u64);

impl Global for LastNumber {}

impl EventEmitter<DocumentEvent> for QueryEditor {}

impl Document for QueryEditor {
    const KIND: &'static str = "query";

    fn open(saved: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let last = cx.default_global::<LastNumber>();
        let number = saved.state["number"]
            .as_u64()
            .unwrap_or(last.0.saturating_add(1));
        last.0 = last.0.max(number);
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .default_value(saved.text)
        });
        let results = cx.new(|cx| Results::new("Press Ctrl+Enter to run the query.", window, cx));
        let connections = State::global(cx).connections.clone();
        let subscriptions = vec![
            cx.subscribe(&editor, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.emit(DocumentEvent::Changed);
                }
            }),
            cx.observe(&results, |_, _, cx| cx.notify()),
            cx.subscribe(&connections, |this, _, event, cx| match event {
                ConnectionsEvent::Closed { id, lost } if this.connection == Some(*id) => {
                    this.disconnect(*lost, cx);
                }
                ConnectionsEvent::Changed => cx.notify(),
                _ => {}
            }),
        ];
        Self {
            number,
            editor,
            results,
            connection: saved.connection,
            session: None,
            connecting: None,
            _subscriptions: subscriptions,
        }
    }

    fn save(&self, cx: &App) -> Saved {
        Saved {
            connection: self.connection,
            state: json!({ "number": self.number }),
            text: self.editor.read(cx).value().to_string(),
        }
    }

    fn title(&self, _: &App) -> SharedString {
        format!("Query {}", self.number).into()
    }

    fn icon(&self) -> IconName {
        IconName::SquareCode
    }

    fn connection(&self) -> Option<Uuid> {
        self.connection
    }
}

impl QueryEditor {
    pub fn is_running(&self, cx: &App) -> bool {
        self.connecting.is_some() || self.results.read(cx).is_running()
    }

    /// Whether the tab has its session.
    pub fn is_connected(&self) -> bool {
        self.session.is_some()
    }

    fn set_connection(&mut self, id: Uuid, cx: &mut Context<Self>) {
        if self.connection != Some(id) {
            self.disconnect(false, cx);
            self.connection = Some(id);
            let connections = State::global(cx).connections.clone();
            connections.update(cx, |connections, cx| connections.set_active(id, cx));
            cx.emit(DocumentEvent::Changed);
            cx.notify();
        }
    }

    /// Gives up the session. If it was `lost`, a running query says so itself.
    fn disconnect(&mut self, lost: bool, cx: &mut Context<Self>) {
        self.session = None;
        self.connecting = None;
        if !lost {
            self.results.update(cx, |results, cx| {
                if results.is_running() {
                    results.stop(cx);
                    results.fail("The connection was closed.", cx);
                }
            });
        }
        cx.notify();
    }

    fn fail(&mut self, message: &str, cx: &mut Context<Self>) {
        self.results
            .update(cx, |results, cx| results.fail(message, cx));
    }

    /// Runs the selection, or everything.
    pub fn run(&mut self, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let sql = match editor.selected_range().is_empty() {
            true => editor.value().to_string(),
            false => editor.selected_text().to_string(),
        };
        if sql.trim().is_empty() {
            return;
        }
        self.connecting = None;
        self.results.update(cx, |results, cx| results.stop(cx));
        match &self.session {
            Some(session) if session.is_closed() => {
                // Going on by itself could run half of a transaction.
                self.session = None;
                self.fail(
                    "The server closed the connection. Run again to connect again.",
                    cx,
                );
            }
            Some(session) => {
                let session = session.clone();
                self.execute(&session, &sql, cx);
            }
            None => self.connect(Some(sql), cx),
        }
    }

    fn execute(&mut self, session: &Session, sql: &str, cx: &mut Context<Self>) {
        let page = PAGE_ROWS.get(cx) as usize;
        self.results
            .update(cx, |results, cx| results.run(session, sql, page, cx));
    }

    /// Opens the session of this tab, then runs `sql`.
    pub fn connect(&mut self, sql: Option<String>, cx: &mut Context<Self>) {
        let connections = State::global(cx).connections.clone();
        // A tab without a connection takes the active one. A tab whose own is
        // gone doesn't: its SQL could end up on the wrong server.
        let Some(id) = self.connection.or_else(|| connections.read(cx).active()) else {
            return self.fail("Connect to a database first.", cx);
        };
        if connections.read(cx).profile(id).is_none() {
            let message = "The connection of this tab is gone. Choose another one above.";
            return self.fail(message, cx);
        }
        self.set_connection(id, cx);
        self.results
            .update(cx, |results, cx| results.set_status("Connecting…", cx));
        let opened = connections.update(cx, |connections, cx| connections.open(id, cx));
        self.connecting = Some(cx.spawn(async move |this, cx| {
            let session = match opened.recv().await {
                Ok(Ok(connection)) => connection.open_session().recv().await,
                Ok(Err(error)) => Ok(Err(error)),
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |this, cx| {
                this.connecting = None;
                match session {
                    Ok(Ok(session)) => {
                        this.session = Some(session.clone());
                        match sql {
                            Some(sql) => this.execute(&session, &sql, cx),
                            None => this
                                .results
                                .update(cx, |results, cx| results.set_status("Connected", cx)),
                        }
                    }
                    Ok(Err(error)) => this.fail(&error.message, cx),
                    Err(_) => this.fail("Connecting was stopped.", cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.connecting.take().is_some() {
            self.fail("Cancelled before it started.", cx);
        }
        self.results.update(cx, |results, cx| results.cancel(cx));
        cx.notify();
    }

    /// Puts the name of a dropped object where the pointer is.
    fn take_name(&mut self, dragged: &DraggedObject, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            let (offset, _) = editor.index_for_mouse_position(window.mouse_position());
            let position = editor.text().offset_to_position(offset);
            editor.set_cursor_position(position, window, cx);
            editor.insert(dragged.text.clone(), window, cx);
        });
    }

    fn connection_picker(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let connections = State::global(cx).connections.read(cx);
        let profile = self.connection.and_then(|id| connections.profile(id));
        let name = profile.map_or("No connection", |profile| &profile.name);
        let this = cx.weak_entity();
        h_flex()
            .gap_2()
            .children(
                profile
                    .and_then(|profile| profile.color)
                    .map(|color| ui::color_dot(color, cx)),
            )
            .child(
                Button::new("connection")
                    .label(name.to_owned())
                    .small()
                    .ghost()
                    .dropdown_caret(true)
                    .tooltip("The connection this tab uses")
                    .dropdown_menu(move |mut menu, _, cx| {
                        let current = this.read_with(cx, |this, _| this.connection).ok().flatten();
                        let connections = State::global(cx).connections.read(cx);
                        for profile in connections.profiles() {
                            let (id, this) = (profile.id, this.clone());
                            menu = menu.item(
                                PopupMenuItem::new(profile.name.clone())
                                    .checked(current == Some(id))
                                    .on_click(move |_, _, cx| {
                                        let _ = this.update(cx, |this, cx| {
                                            this.set_connection(id, cx);
                                        });
                                    }),
                            );
                        }
                        menu.separator().item(
                            PopupMenuItem::new("Add connection…").on_click(|_, window, cx| {
                                commands::run("connection.add", window, cx)
                            }),
                        )
                    }),
            )
    }
}

impl Focusable for QueryEditor {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for QueryEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let toolbar = h_flex()
            .flex_shrink_0()
            .px_2()
            .py_1()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("run")
                    .label("Run")
                    .primary()
                    .small()
                    .tooltip("Run the selection, or everything (Ctrl+Enter)")
                    .on_click(cx.listener(|this, _, _, cx| this.run(cx))),
            )
            .child(
                Button::new("cancel")
                    .label("Cancel")
                    .small()
                    .disabled(!self.is_running(cx))
                    .tooltip("Stop the running query (Ctrl+F2)")
                    .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
            )
            .child(div().flex_1())
            .child(self.connection_picker(cx));
        let editor = div()
            .size_full()
            .on_drop(cx.listener(Self::take_name))
            .child(Editor::new(&self.editor).h(relative(1.)).bordered(false));
        v_flex().size_full().child(toolbar).child(
            div().flex_1().min_h_0().child(
                v_resizable("panels")
                    .child(resizable_panel().size(px(280.)).child(editor))
                    .child(resizable_panel().child(self.results.clone())),
            ),
        )
    }
}
