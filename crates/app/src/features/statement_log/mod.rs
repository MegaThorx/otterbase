//! Shows every statement the app sends, its own ones too.

use std::{collections::VecDeque, ops::Range, sync::Arc};

use gpui_kit::{
    assets::IconName,
    base::dock::DockPlacement,
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{ContextMenuExt as _, PopupMenuItem},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{LogEntry, Origin};

use crate::{
    features::query::one_line,
    registry::{Registry, Tool},
    state::State,
    ui::{self, StatementRow},
};

/// The oldest go first.
const KEPT: usize = 5_000;

pub fn register(registry: &mut Registry) {
    registry.tool::<StatementLog>();
}

type Entry = (Arc<LogEntry>, StatementRow);

struct StatementLog {
    entries: VecDeque<Entry>,
    search: Entity<InputState>,
    /// Which entries to show, by who sent them.
    origin: Option<Origin>,
    /// The entries that fit the filter, the newest first.
    shown: Vec<Entry>,
    selected: Option<Arc<LogEntry>>,
    focus: FocusHandle,
}

impl Tool for StatementLog {
    const ID: &'static str = "statement_log";
    const TITLE: &'static str = "Statement log";
    const PLACEMENT: DockPlacement = DockPlacement::Bottom;
    const SIZE: Pixels = px(240.);

    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
        cx.subscribe(&search, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.filter(cx);
            }
        })
        .detach();
        let log = State::global(cx).core.log();
        // Subscribed first, so that nothing is missed in between.
        let new = log.subscribe();
        let entries = log.recent().into_iter().map(entry).collect();
        cx.spawn(async move |this, cx| {
            while let Ok(first) = new.recv().await {
                // Many can come at once, but one update is enough.
                let mut batch = vec![first];
                while let Ok(next) = new.try_recv() {
                    batch.push(next);
                }
                if this.update(cx, |this, cx| this.add(batch, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        let mut this = Self {
            entries,
            search,
            origin: None,
            shown: Vec::new(),
            selected: None,
            focus: cx.focus_handle(),
        };
        this.filter(cx);
        this
    }
}

fn entry(entry: Arc<LogEntry>) -> Entry {
    let mut details = format!(
        "{} · {} · {}",
        ui::clock(entry.started),
        entry.connection,
        ui::duration(entry.elapsed)
    );
    if let Some(rows) = entry.rows {
        details.push_str(&format!(" · {}", ui::count(rows as usize, "row", "rows")));
    }
    if entry.origin == Origin::App {
        details.push_str(" · Otterbase");
    }
    if let Some(error) = &entry.error {
        details.push_str(&format!(" · {}", one_line(error)));
    }
    let row = StatementRow {
        sql: one_line(&entry.sql).into(),
        details: details.into(),
        failed: entry.error.is_some(),
    };
    (entry, row)
}

/// `text` is in lower case.
fn fits(entry: &LogEntry, origin: Option<Origin>, text: &str) -> bool {
    let contains = |field: &str| field.to_lowercase().contains(text);
    origin.is_none_or(|origin| origin == entry.origin)
        && (text.is_empty()
            || contains(&entry.sql)
            || contains(&entry.connection)
            || entry.error.as_deref().is_some_and(contains))
}

impl StatementLog {
    fn add(&mut self, new: Vec<Arc<LogEntry>>, cx: &mut Context<Self>) {
        for new in new {
            // The last one before the subscription may come twice.
            let is_known = |(old, _): &Entry| Arc::ptr_eq(old, &new);
            if self.entries.iter().rev().take(50).any(is_known) {
                continue;
            }
            if self.entries.len() == KEPT {
                self.entries.pop_front();
            }
            self.entries.push_back(entry(new));
        }
        self.filter(cx);
    }

    fn filter(&mut self, cx: &mut Context<Self>) {
        let text = self.search.read(cx).value().trim().to_lowercase();
        let entries = self.entries.iter().rev();
        self.shown = entries
            .filter(|(entry, _)| fits(entry, self.origin, &text))
            .cloned()
            .collect();
        cx.notify();
    }

    fn rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        range
            .filter_map(|ix| {
                let (entry, row) = self.shown.get(ix)?;
                let is_it = |other: &Arc<LogEntry>| Arc::ptr_eq(other, entry);
                let selected = self.selected.as_ref().is_some_and(is_it);
                let (clicked, copied) = (entry.clone(), entry.clone());
                let row = ui::statement_row(ix, row, selected, cx)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.selected = Some(clicked.clone());
                            this.focus.focus(window, cx);
                            cx.notify();
                        }),
                    )
                    .context_menu(move |menu, _, _| {
                        let entry = copied.clone();
                        menu.item(PopupMenuItem::new("Copy").on_click(move |_, _, cx| {
                            copy(entry.sql.clone(), cx);
                        }))
                    });
                Some(row.into_any_element())
            })
            .collect()
    }

    /// All that is shown, the oldest first, as SQL with comments.
    fn copy_all(&self, cx: &mut App) {
        let mut text = String::new();
        for (entry, row) in self.shown.iter().rev() {
            text.push_str(&format!(
                "-- {}\n{};\n",
                row.details,
                entry.sql.trim_end_matches(';')
            ));
        }
        copy(text, cx);
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let origins = [
            ("all", "All", None),
            ("mine", "Yours", Some(Origin::User)),
            ("app", "Otterbase", Some(Origin::App)),
        ];
        let empty = self.shown.is_empty();
        h_flex()
            .flex_shrink_0()
            .p_1()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div().w(px(240.)).child(
                    Input::new(&self.search)
                        .small()
                        .cleanable(true)
                        .aria_label("Filter the log"),
                ),
            )
            .children(origins.map(|(id, label, origin)| {
                Button::new(id)
                    .label(label)
                    .small()
                    .ghost()
                    .selected(self.origin == origin)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.origin = origin;
                        this.filter(cx);
                    }))
            }))
            .child(div().flex_1())
            .child(
                Button::new("copy")
                    .icon(IconName::Copy)
                    .small()
                    .ghost()
                    .disabled(empty)
                    .tooltip("Copy all statements shown")
                    .on_click(cx.listener(|this, _, _, cx| this.copy_all(cx))),
            )
            .child(
                Button::new("clear")
                    .icon(IconName::Trash)
                    .small()
                    .ghost()
                    .disabled(self.entries.is_empty())
                    .tooltip("Clear the log")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.entries.clear();
                        this.selected = None;
                        this.filter(cx);
                    })),
            )
    }
}

fn copy(text: String, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(text));
}

impl Focusable for StatementLog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for StatementLog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let details = self
            .selected
            .as_ref()
            .map(|entry| ui::statement_details(&entry.sql, entry.error.as_deref(), cx));
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .child(self.header(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .when(self.shown.is_empty(), |this| {
                        this.p_4()
                            .text_sm()
                            .text_center()
                            .text_color(cx.theme().muted_foreground)
                            .child(match self.entries.is_empty() {
                                true => "Every statement sent to a database appears here.",
                                false => "Nothing found.",
                            })
                    })
                    .when(!self.shown.is_empty(), |this| {
                        let rows = cx.processor(|this, range, _, cx| this.rows(range, cx));
                        this.child(uniform_list("log", self.shown.len(), rows).size_full())
                    }),
            )
            .children(details)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use otterbase_core::{LogEntry, Origin};

    use super::fits;

    #[test]
    fn filters() {
        let entry = LogEntry {
            session: 1,
            profile: None,
            connection: "me@host/shop".into(),
            origin: Origin::App,
            sql: "SELECT 1".into(),
            started: SystemTime::now(),
            elapsed: Duration::ZERO,
            rows: None,
            error: Some("Too bad".into()),
        };
        assert!(fits(&entry, None, ""));
        assert!(fits(&entry, Some(Origin::App), "select"));
        assert!(fits(&entry, None, "shop"));
        assert!(fits(&entry, None, "too bad"));
        assert!(!fits(&entry, None, "insert"));
        assert!(!fits(&entry, Some(Origin::User), ""));
    }
}
