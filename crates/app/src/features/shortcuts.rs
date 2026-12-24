//! A tab with all commands and the keys that run them, which can be changed.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::ButtonVariants as _,
        h_flex,
        input::{Input, InputEvent, InputState},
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

    fn row(&self, command: &Command, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (id, theme) = (command.id, cx.theme());
        let recording = self.recording.as_ref().filter(|r| r.id == id);
        let is_changed = commands::is_changed(id, cx);
        let keys = commands::shortcut(id, cx);
        let line = h_flex()
            .id(id)
            .group("row")
            .flex_shrink_0()
            .h(px(34.))
            .px_4()
            .gap_2()
            .text_sm()
            .border_b_1()
            .border_color(theme.border)
            .hover(|this| this.bg(theme.list_hover));
        let title = div()
            .flex_1()
            .min_w_0()
            .truncate()
            .child(command.title.trim_end_matches('…'));
        let Some(recording) = recording else {
            let has_keys = keys.is_some();
            return line
                .child(title)
                .children(command.context.map(|context| {
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(match context {
                            "Tree" => "In lists of objects",
                            _ if context.starts_with("Grid") => "In rows",
                            _ => "Only in its own view",
                        })
                }))
                .child(
                    h_flex()
                        .w(px(150.))
                        .children(keys.map(Kbd::new))
                        .when(!has_keys, |this| {
                            this.text_color(theme.muted_foreground).child("None")
                        }),
                )
                .child(
                    h_flex()
                        .w(px(210.))
                        .gap_1()
                        .child(
                            crate::ui::button("change")
                                .label("Change")
                                .xsmall()
                                .outline()
                                .on_click(cx.listener(move |this, _, _, cx| this.record(id, cx))),
                        )
                        .when(has_keys, |this| {
                            this.child(
                                crate::ui::button("remove")
                                    .label("Remove")
                                    .xsmall()
                                    .ghost()
                                    .on_click(move |_, _, cx| commands::set_shortcut(id, None, cx)),
                            )
                        })
                        .when(is_changed, |this| {
                            this.child(
                                crate::ui::button("reset")
                                    .label("Reset")
                                    .xsmall()
                                    .ghost()
                                    .on_click(move |_, _, cx| {
                                        commands::reset_shortcuts(Some(id), cx);
                                    }),
                            )
                        }),
                );
        };
        let cancel = crate::ui::button("cancel")
            .label("Cancel")
            .xsmall()
            .ghost()
            .on_click(cx.listener(|this, _, _, cx| this.stop(cx)));
        let line = line.bg(theme.list_active).child(title);
        match &recording.refused {
            None => line
                .child(
                    div()
                        .text_color(theme.muted_foreground)
                        .child("Press the new keys. Escape cancels."),
                )
                .child(cancel),
            Some(refused) => {
                let (text, can_use) = match &refused.reason {
                    Reason::Typing => (
                        match cfg!(target_os = "macos") {
                            true => "is needed for typing. Try it with Cmd or Ctrl.".into(),
                            false => "is needed for typing. Try it with Ctrl or Alt.".into(),
                        },
                        false,
                    ),
                    Reason::Fixed(fixed) => {
                        (format!("always means “{}” in rows.", fixed.title), false)
                    }
                    Reason::Taken(others) => {
                        let titles = others.iter().map(|c| c.title.trim_end_matches('…'));
                        let titles: Vec<_> = titles.collect();
                        (format!("already runs {}.", titles.join(" and ")), true)
                    }
                };
                line.child(
                    Icon::new(IconName::TriangleAlert)
                        .xsmall()
                        .text_color(theme.warning),
                )
                .child(Kbd::new(refused.keys.clone()))
                .child(text)
                .when(can_use, |this| {
                    this.child(
                        crate::ui::button("use")
                            .label("Use it here instead")
                            .xsmall()
                            .primary()
                            .on_click(cx.listener(|this, _, _, cx| this.use_anyway(cx))),
                    )
                })
                .child(cancel)
            }
        }
    }
}

/// Where a command stands: its menu, or behind all of them.
fn place(command: &Command) -> (usize, &'static str) {
    match command.menu {
        Some(menu) => (menu as usize, menu.title()),
        None => (usize::MAX, "Others"),
    }
}

fn heading(title: &'static str) -> AnyElement {
    h_flex()
        .flex_shrink_0()
        .h(px(40.))
        .px_4()
        .pb_1()
        .items_end()
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .child(title)
        .into_any_element()
}

/// Its keys start where those of the commands do.
fn fixed_row(title: &'static str, keys: Vec<Keystroke>, cx: &App) -> AnyElement {
    h_flex()
        .flex_shrink_0()
        .h(px(34.))
        .px_4()
        .gap_2()
        .text_sm()
        .border_b_1()
        .border_color(cx.theme().border)
        .child(div().flex_1().min_w_0().truncate().child(title))
        .child(
            h_flex()
                .w(px(368.))
                .gap_1()
                .children(keys.into_iter().map(Kbd::new)),
        )
        .into_any_element()
}

impl Focusable for Shortcuts {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Shortcuts {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let commands = self.commands(cx);
        let any_changed = Registry::global(cx)
            .commands
            .iter()
            .any(|command| commands::is_changed(command.id, cx));
        let muted = cx.theme().muted_foreground;
        let mut rows = Vec::new();
        let mut last = None;
        for command in &commands {
            let (_, title) = place(command);
            if last.replace(title) != Some(title) {
                rows.push(heading(title));
            }
            rows.push(self.row(command, cx).into_any_element());
        }
        let fixed = self.fixed(cx);
        if !fixed.is_empty() {
            rows.push(heading("In rows, always the same"));
        }
        rows.extend(
            fixed
                .into_iter()
                .map(|(title, keys)| fixed_row(title, keys, cx)),
        );
        if rows.is_empty() {
            let nothing = div().p_4().text_sm().text_color(muted);
            rows.push(
                nothing
                    .child("There is no such command.")
                    .into_any_element(),
            );
        }
        v_flex()
            .size_full()
            .track_focus(&self.focus_handle)
            .child(
                h_flex()
                    .flex_shrink_0()
                    .h_10()
                    .px_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div().w(px(300.)).child(
                            Input::new(&self.filter)
                                .small()
                                .cleanable(true)
                                .prefix(Icon::new(IconName::Search).xsmall()),
                        ),
                    )
                    .child(div().flex_1())
                    .when(any_changed, |bar| {
                        bar.child(
                            crate::ui::button("reset-all")
                                .label("Reset all")
                                .small()
                                .outline()
                                .on_click(|_, _, cx| commands::reset_shortcuts(None, cx)),
                        )
                    }),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        v_flex()
                            .id("commands")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .children(rows),
                    )
                    .vertical_scrollbar(&self.scroll),
            )
    }
}
