//! The view of the history with every statement the app sends, its own ones
//! too. It only goes back to when the app started.

use std::{collections::VecDeque, ops::Range, sync::Arc};

use gpui_kit::{
    component::{
        menu::{ContextMenuExt as _, PopupMenuItem},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{LogEntry, Origin};

use crate::{
    features::query::one_line,
    state::State,
    ui::{self, StatementRow, menus::Entry as Item},
};

/// The oldest go first.
const KEPT: usize = 5_000;

type Entry = (Arc<LogEntry>, StatementRow);

pub struct StatementLog {
    entries: VecDeque<Entry>,
    /// What to look for, in lower case.
    text: String,
    /// Which entries to show, by who sent them.
    origin: Option<Origin>,
    /// The entries that fit the filter, the newest first.
    shown: Vec<Entry>,
    selected: Option<Arc<LogEntry>>,
    focus: FocusHandle,
}

impl StatementLog {
    pub fn new(cx: &mut Context<Self>) -> Self {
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
            text: String::new(),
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
    let rows = entry.rows.map(|rows| ui::grouped(rows as usize));
    let row = StatementRow {
        time: ui::clock(entry.started).into(),
        connection: entry.connection.clone().into(),
        took: ui::duration(entry.elapsed).into(),
        rows: match entry.error.is_some() {
            true => "Failed".into(),
            false => rows.unwrap_or_default().into(),
        },
        sql: one_line(&entry.sql).into(),
        from: Some(match entry.origin {
            Origin::User => "You",
            Origin::App => "Otterbase",
        }),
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

    pub fn look_for(&mut self, text: &str, cx: &mut Context<Self>) {
        self.text = text.trim().to_lowercase();
        self.filter(cx);
    }

    fn filter(&mut self, cx: &mut Context<Self>) {
        let entries = self.entries.iter().rev();
        self.shown = entries
            .filter(|(entry, _)| fits(entry, self.origin, &self.text))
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
                "-- {} · {} · {}\n{};\n",
                row.time,
                row.connection,
                row.took,
                entry.sql.trim_end_matches(';')
            ));
        }
        copy(text, cx);
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.entries.clear();
        self.selected = None;
        self.filter(cx);
    }

    /// What the “…” of the history offers for it.
    pub fn more(this: &Entity<Self>, cx: &App) -> Vec<Item> {
        let is_own = this.read(cx).origin == Some(Origin::App);
        let mut items = Vec::new();
        if !this.read(cx).shown.is_empty() {
            let this = this.clone();
            items.push(Item::new("Copy all of these", "copy", move |_, cx| {
                this.update(cx, |this, cx| this.copy_all(cx));
            }));
        }
        let this = this.clone();
        let own = Item::new("Only what Otterbase sent", "show", move |_, cx| {
            this.update(cx, |this, cx| {
                this.origin = (!is_own).then_some(Origin::App);
                this.filter(cx);
            });
        });
        items.push(own.checked(is_own));
        items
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
        if self.shown.is_empty() {
            return super::panel::nothing(
                match self.entries.is_empty() {
                    true => "Every statement sent to a database appears here.",
                    false => "Nothing found.",
                },
                cx,
            )
            .track_focus(&self.focus)
            .into_any_element();
        }
        let rows = cx.processor(|this, range, _, cx| this.rows(range, cx));
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .child(ui::statement_head(true, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(uniform_list("log", self.shown.len(), rows).size_full()),
            )
            .children(details)
            .into_any_element()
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
