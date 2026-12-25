//! A tab with all commands and the keys that run them, which can be changed.

use gpui_kit::{
    assets::IconName,
    component::{
        Icon, Sizable as _, h_flex,
        input::{InputEvent, InputState},
        kbd::Kbd,
        scroll::ScrollableElement as _,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::catalog::fuzzy;

use crate::{
    registry::{Command, Document, DocumentEvent, FixedKeys, Menu, Registry, Saved, commands},
    shell,
    state::settings::SettingValues,
    ui::{self, ActiveLook as _, Letters as _, size},
};

pub fn register(registry: &mut Registry) {
    registry.document::<Shortcuts>();
    registry.command(
        Command::new("shortcuts.show", "Keyboard shortcuts", |window, cx| {
            shell::show_single::<Shortcuts>(window, cx);
        })
        .menu(Menu::File, "3 settings"),
    );
}

pub struct Shortcuts {
    filter: Entity<InputState>,
    /// The command that waits for its new keys.
    recording: Option<Recording>,
    /// A page of the settings, which scrolls by itself and has its own title.
    is_page: bool,
    scroll: ScrollHandle,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

struct Recording {
    id: &'static str,
    /// Pressed, but something speaks against it.
    refused: Option<Refused>,
    _keys: Subscription,
}

struct Refused {
    keys: Keystroke,
    reason: Reason,
}

enum Reason {
    /// These commands have the keys already.
    Taken(Vec<Command>),
    /// They are needed for typing.
    Typing,
    /// They always do this where the command would run.
    Fixed(FixedKeys),
}

impl EventEmitter<DocumentEvent> for Shortcuts {}

impl Document for Shortcuts {
    const KIND: &'static str = "shortcuts";

    fn open(_: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Search commands"));
        let subscriptions = vec![
            cx.subscribe(&filter, |_, _, event, cx| {
                if let InputEvent::Change = event {
                    cx.notify();
                }
            }),
            cx.observe_global::<SettingValues>(|_, cx| cx.notify()),
        ];
        Self {
            filter,
            recording: None,
            is_page: false,
            scroll: ScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    fn save(&self, _: &App) -> Saved {
        Saved::default()
    }

    fn title(&self, _: &App) -> SharedString {
        "Keyboard shortcuts".into()
    }

    fn icon(&self) -> IconName {
        IconName::Keyboard
    }
}

/// Whether these keys on their own would write something or move the cursor.
fn is_for_typing(keys: &Keystroke) -> bool {
    let modifiers = keys.modifiers;
    let is_function = keys
        .key
        .strip_prefix('f')
        .is_some_and(|number| number.parse::<u8>().is_ok());
    !is_function && !modifiers.control && !modifiers.alt && !modifiers.platform
}

impl Shortcuts {
    /// The same as a page of the settings.
    pub fn page(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            is_page: true,
            ..Self::open(Saved::default(), window, cx)
        }
    }

    /// The next keys pressed belong to this command.
    pub fn record(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let keys = cx.intercept_keystrokes(move |event, _, cx| {
            let keys = event.keystroke.clone();
            // Nothing else may happen because of them.
            cx.stop_propagation();
            let _ = this.update(cx, |this, cx| this.recorded(keys, cx));
        });
        self.recording = Some(Recording {
            id,
            refused: None,
            _keys: keys,
        });
        cx.notify();
    }

    fn recorded(&mut self, keys: Keystroke, cx: &mut Context<Self>) {
        let Some(recording) = &mut self.recording else {
            return;
        };
        if keys.is_modifier_key() {
            return;
        }
        cx.notify();
        if keys.key == "escape" && !keys.modifiers.modified() {
            return self.stop(cx);
        }
        let taken = commands::conflicts(recording.id, &keys, cx);
        let reason = if is_for_typing(&keys) {
            Reason::Typing
        } else if let Some(fixed) = commands::fixed(recording.id, &keys, cx) {
            Reason::Fixed(fixed)
        } else if taken.is_empty() {
            commands::set_shortcut(recording.id, Some(&keys), cx);
            return self.stop(cx);
        } else {
            Reason::Taken(taken)
        };
        recording.refused = Some(Refused { keys, reason });
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        // It is what called this, so it can't go right now.
        let old = self.recording.take();
        cx.defer(move |_| drop(old));
        cx.notify();
    }

    /// Takes the keys away from the commands that had them.
    fn use_anyway(&mut self, cx: &mut Context<Self>) {
        let Some(recording) = &self.recording else {
            return;
        };
        if let Some(Refused {
            keys,
            reason: Reason::Taken(others),
        }) = &recording.refused
        {
            for other in others {
                commands::set_shortcut(other.id, None, cx);
            }
            commands::set_shortcut(recording.id, Some(keys), cx);
        }
        self.stop(cx);
    }

    /// Whether the filter finds this title, or one of the keys.
    fn matches(&self, cx: &App) -> impl Fn(&str, &[Keystroke]) -> bool + use<> {
        let filter = self.filter.read(cx).value().to_lowercase();
        let words: Vec<Vec<char>> = filter
            .split_whitespace()
            .map(|word| word.chars().collect())
            .collect();
        move |title, keys| {
            let keys: Vec<_> = keys.iter().map(|k| Kbd::format(k).to_lowercase()).collect();
            words.iter().all(|word| {
                let text: String = word.iter().collect();
                fuzzy(title, word).is_some() || keys.iter().any(|keys| keys.contains(&text))
            })
        }
    }

    /// Commands by menu and name, only those that match the filter.
    fn commands(&self, cx: &App) -> Vec<Command> {
        let matches = self.matches(cx);
        let matches = |command: &&Command| {
            let keys = commands::shortcut(command.id, cx);
            matches(command.title, keys.as_slice())
        };
        let all = Registry::global(cx).commands.iter();
        let mut found: Vec<Command> = all.filter(matches).copied().collect();
        found.sort_by_key(|command| (place(command).0, command.title));
        found
    }

    /// What can't be changed, only those that match the filter.
    fn fixed(&self, cx: &App) -> Vec<(&'static str, Vec<Keystroke>)> {
        let matches = self.matches(cx);
        let all = Registry::global(cx).fixed_keys.iter().map(|fixed| {
            let keys = fixed
                .keys
                .iter()
                .filter_map(|keys| commands::parse(keys, cx));
            (fixed.title, keys.collect::<Vec<_>>())
        });
        all.filter(|(title, keys)| matches(title, keys)).collect()
    }

    fn row(&self, command: &Command, cx: &mut Context<Self>) -> AnyElement {
        let id = command.id;
        let look = *cx.look();
        let title = command.title.trim_end_matches('…');
        let recording = self.recording.as_ref().filter(|r| r.id == id);
        let line = line(title).id(id);
        if let Some(recording) = recording {
            return line
                .child(self.answer(recording, cx))
                .child(
                    ui::ghost_button("cancel", "Cancel")
                        .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                )
                .into_any_element();
        }
        let keys = commands::shortcut(id, cx);
        let has_keys = keys.is_some();
        let place = command.context.map(|context| match context {
            "Tree" => "In lists of objects",
            _ if context.starts_with("Grid") => "In rows",
            _ => "Only in its own view",
        });
        line.children(place.map(|place| div().small_text().text_color(look.quiet).child(place)))
            .children(keys.map(|keys| caps(&keys, cx)))
            .when(!has_keys, |this| {
                this.child(div().text_color(look.quiet).child("None"))
            })
            .child(
                h_flex()
                    .flex_shrink_0()
                    .child(
                        ui::icon_button("change", IconName::Pencil, format!("Change: {title}"), cx)
                            .on_click(cx.listener(move |this, _, _, cx| this.record(id, cx))),
                    )
                    .when(commands::is_changed(id, cx), |this| {
                        this.child(
                            ui::icon_button(
                                "reset",
                                IconName::Undo2,
                                format!("Reset: {title}"),
                                cx,
                            )
                            .on_click(move |_, _, cx| {
                                commands::reset_shortcuts(Some(id), cx);
                            }),
                        )
                    })
                    .when(has_keys, |this| {
                        this.child(
                            ui::icon_button("remove", IconName::X, format!("Remove: {title}"), cx)
                                .on_click(move |_, _, cx| commands::set_shortcut(id, None, cx)),
                        )
                    }),
            )
            .into_any_element()
    }

    /// What stands in a row that waits for its new keys.
    fn answer(&self, recording: &Recording, cx: &mut Context<Self>) -> AnyElement {
        let look = *cx.look();
        let Some(refused) = &recording.refused else {
            return h_flex()
                .gap(size(10.))
                .small_text()
                .child("Press the new keys. Escape cancels.")
                .child(
                    div()
                        .w(size(84.))
                        .h(size(26.))
                        .rounded(size(8.))
                        .bg(look.field)
                        .border_2()
                        .border_color(look.accent),
                )
                .into_any_element();
        };
        let (text, can_use) = match &refused.reason {
            Reason::Typing => (
                match cfg!(target_os = "macos") {
                    true => "is needed for typing. Try it with Cmd or Ctrl.".into(),
                    false => "is needed for typing. Try it with Ctrl or Alt.".into(),
                },
                false,
            ),
            Reason::Fixed(fixed) => (format!("always means “{}” in rows.", fixed.title), false),
            Reason::Taken(others) => {
                let titles = others.iter().map(|c| c.title.trim_end_matches('…'));
                let titles: Vec<_> = titles.collect();
                (format!("already runs {}.", titles.join(" and ")), true)
            }
        };
        h_flex()
            .min_w_0()
            .gap(size(8.))
            .small_text()
            .child(
                Icon::new(IconName::TriangleAlert)
                    .xsmall()
                    .text_color(look.warning),
            )
            .child(caps(&refused.keys, cx))
            .child(div().min_w_0().child(text))
            .when(can_use, |this| {
                this.child(
                    ui::plain_button("use", "Use it here instead")
                        .on_click(cx.listener(|this, _, _, cx| this.use_anyway(cx))),
                )
            })
            .into_any_element()
    }

    /// A card for each menu, in two columns of about the same height.
    fn cards(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut groups: Vec<(&'static str, Vec<AnyElement>)> = Vec::new();
        for command in self.commands(cx) {
            let (_, title) = place(&command);
            let row = self.row(&command, cx);
            match groups.last_mut() {
                Some((last, rows)) if *last == title => rows.push(row),
                _ => groups.push((title, vec![row])),
            }
        }
        let fixed = self.fixed(cx);
        if !fixed.is_empty() {
            let rows = fixed.into_iter().map(|(title, keys)| {
                line(title)
                    .children(keys.iter().map(|keys| caps(keys, cx)))
                    .into_any_element()
            });
            groups.push(("In rows, always the same", rows.collect()));
        }
        if groups.is_empty() {
            return div()
                .body()
                .text_color(cx.look().quiet)
                .child("There is no such command.")
                .into_any_element();
        }
        let sizes: Vec<_> = groups.iter().map(|(_, rows)| rows.len()).collect();
        let split = halfway(&sizes);
        let mut cards = groups.into_iter().map(|(title, rows)| {
            ui::card(cx)
                .gap_0()
                .child(div().pb(size(4.)).part_title().child(title))
                .children(rows)
                .into_any_element()
        });
        let first: Vec<_> = cards.by_ref().take(split).collect();
        let second: Vec<_> = cards.collect();
        // One below the other where there is no room for two.
        let column = |cards: Vec<AnyElement>| {
            v_flex()
                .flex_1()
                .min_w(size(420.))
                .gap(size(20.))
                .children(cards)
        };
        h_flex()
            .w_full()
            .flex_wrap()
            .items_start()
            .gap(size(20.))
            .child(column(first))
            .when(!second.is_empty(), |this| this.child(column(second)))
            .into_any_element()
    }
}

/// How many cards with this many rows go into the first of two columns.
fn halfway(rows: &[usize]) -> usize {
    // The title of a card takes about as much as a row.
    let height = |rows: &[usize]| rows.iter().sum::<usize>() + rows.len();
    (1..=rows.len())
        .min_by_key(|split| height(&rows[..*split]).max(height(&rows[*split..])))
        .unwrap_or_default()
}

/// One of the keys after the other.
fn caps(keys: &Keystroke, cx: &App) -> Div {
    let text = Kbd::format(keys);
    h_flex()
        .flex_shrink_0()
        .gap(size(6.))
        .children(split_keys(&text).into_iter().map(|key| ui::keys(key, cx)))
}

/// `Ctrl+Shift++` are three keys, the last of which is a plus.
fn split_keys(text: &str) -> Vec<String> {
    let (start, plus) = match text.strip_suffix("++") {
        Some(start) => (start, Some("+".to_owned())),
        None if text == "+" => ("", Some(text.to_owned())),
        None => (text, None),
    };
    let keys = start.split('+').filter(|key| !key.is_empty());
    keys.map(str::to_owned).chain(plus).collect()
}

/// A row that starts with this.
fn line(title: &'static str) -> Div {
    h_flex()
        .w_full()
        .min_h(size(42.))
        .gap(size(10.))
        .body()
        .child(div().flex_1().min_w_0().truncate().child(title))
}

/// Where a command stands: its menu, or behind all of them.
fn place(command: &Command) -> (usize, &'static str) {
    match command.menu {
        Some(menu) => (menu as usize, menu.title()),
        None => (usize::MAX, "Others"),
    }
}

impl Focusable for Shortcuts {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Shortcuts {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let any_changed = Registry::global(cx)
            .commands
            .iter()
            .any(|command| commands::is_changed(command.id, cx));
        let is_page = self.is_page;
        let bar = h_flex()
            .flex_shrink_0()
            .gap(size(8.))
            .when(!is_page, |bar| {
                bar.px(size(20.))
                    .pt(size(20.))
                    .pb(size(18.))
                    .child(div().page_title().child("Keyboard shortcuts"))
                    .child(ui::gap())
            })
            .child(
                div()
                    .w(size(280.))
                    .child(ui::search_field(&self.filter, cx).aria_label("Search commands")),
            )
            .when(any_changed, |bar| {
                bar.child(
                    ui::ghost_button("reset-all", "Reset all")
                        .on_click(|_, _, cx| commands::reset_shortcuts(None, cx)),
                )
            });
        let cards = self.cards(cx);
        let page = v_flex().w_full().track_focus(&self.focus_handle).child(bar);
        if is_page {
            return page.gap(size(16.)).child(cards);
        }
        page.size_full().child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(
                    div()
                        .id("commands")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .px(size(20.))
                        .pb(size(20.))
                        .child(cards),
                )
                .vertical_scrollbar(&self.scroll),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{halfway, split_keys};

    #[test]
    fn keys_stand_one_by_one() {
        assert_eq!(split_keys("Ctrl+Shift+Enter"), ["Ctrl", "Shift", "Enter"]);
        assert_eq!(split_keys("Ctrl++"), ["Ctrl", "+"]);
        assert_eq!(split_keys("+"), ["+"]);
        assert_eq!(split_keys("F5"), ["F5"]);
    }

    #[test]
    fn columns_are_about_as_high() {
        assert_eq!(halfway(&[5, 5]), 1);
        assert_eq!(halfway(&[2, 2, 8]), 2);
        assert_eq!(halfway(&[3]), 1);
    }
}
