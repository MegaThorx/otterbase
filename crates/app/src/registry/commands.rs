use std::collections::BTreeMap;

use gpui_kit::component::kbd::Kbd;
use gpui_kit::{
    Action, App, Global, KeyBinding, KeyBindingContextPredicate, Keystroke, SharedString, Window,
};
#[cfg(target_os = "macos")]
use gpui_kit::{Menu as MenuItems, MenuItem};

use super::{Registry, Setting};
use crate::state::settings::SettingValues;

/// Something the user can do from a menu, a shortcut, or a button.
#[derive(Clone, Copy)]
pub struct Command {
    /// Never changes, because custom shortcuts refer to it. `feature.verb`.
    pub id: &'static str,
    pub title: &'static str,
    pub menu: Option<Menu>,
    /// Entries with the same group stand together. Groups are sorted by name.
    pub group: &'static str,
    /// `secondary` is Cmd on macOS and Ctrl elsewhere.
    pub shortcut: Option<&'static str>,
    /// The key context the shortcut is limited to. Without one it works
    /// everywhere, even while typing.
    pub context: Option<&'static str>,
    pub place: Place,
    pub run: fn(&mut Window, &mut App),
}

/// Where a command works, such as in a query. A command says so once, and
/// menus, shortcuts, and the search for commands all go by it.
#[derive(Clone, Copy)]
pub struct Place {
    /// A short word on where that is, for when it isn't here. Empty if it is
    /// everywhere.
    pub title: &'static str,
    pub is_here: fn(&App) -> bool,
}

impl Place {
    pub const EVERYWHERE: Self = Self::new("", |_| true);

    pub const fn new(title: &'static str, is_here: fn(&App) -> bool) -> Self {
        Self { title, is_here }
    }
}

/// Keys that always do the same in one place, and can't be given to a command
/// there.
#[derive(Clone, Copy)]
pub struct FixedKeys {
    pub title: &'static str,
    pub keys: &'static [&'static str],
    pub context: &'static str,
}

/// The menus of macOS, in the order they appear. The list of shortcuts has
/// the same parts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Menu {
    File,
    View,
    Connection,
    Query,
    Data,
    Window,
}

impl Menu {
    #[cfg(target_os = "macos")]
    const ALL: [Self; 6] = [
        Self::File,
        Self::View,
        Self::Connection,
        Self::Query,
        Self::Data,
        Self::Window,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::File => "File",
            Self::View => "View",
            Self::Connection => "Connection",
            Self::Query => "Query",
            Self::Data => "Data",
            Self::Window => "Window",
        }
    }
}

impl Command {
    pub const fn new(
        id: &'static str,
        title: &'static str,
        run: fn(&mut Window, &mut App),
    ) -> Self {
        Self {
            id,
            title,
            menu: None,
            group: "",
            shortcut: None,
            context: None,
            place: Place::EVERYWHERE,
            run,
        }
    }

    /// Puts it into a menu, next to the others of its group.
    pub const fn menu(mut self, menu: Menu, group: &'static str) -> Self {
        self.menu = Some(menu);
        self.group = group;
        self
    }

    pub const fn shortcut(mut self, keys: &'static str) -> Self {
        self.shortcut = Some(keys);
        self
    }

    /// Limits the shortcut to a key context.
    pub const fn context(mut self, context: &'static str) -> Self {
        self.context = Some(context);
        self
    }

    /// Says where it works. Without this it works everywhere.
    pub const fn place(mut self, place: Place) -> Self {
        self.place = place;
        self
    }

    /// Whether it works right now.
    pub fn is_here(&self, cx: &App) -> bool {
        (self.place.is_here)(cx)
    }
}

/// The one action behind every command, so features don't have to define and
/// route their own.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = otterbase, no_json)]
pub struct RunCommand {
    pub id: &'static str,
}

pub fn find(id: &str, cx: &App) -> Option<Command> {
    let mut commands = Registry::global(cx).commands.iter();
    commands.find(|command| command.id == id).copied()
}

/// Runs a command, if it works right now.
pub fn run(id: &str, window: &mut Window, cx: &mut App) {
    if let Some(command) = find(id, cx)
        && command.is_here(cx)
    {
        (command.run)(window, cx);
    }
}

/// Shortcuts that the user has changed, by the id of the command. An empty one
/// means that the command has none any longer.
static CHANGED: Setting<BTreeMap<String, String>> = Setting::new("shortcuts", BTreeMap::new());

/// What is bound right now.
struct Bound {
    /// The keys of the toolkit, which come before ours.
    toolkit: Vec<KeyBinding>,
    changed: BTreeMap<String, String>,
}

impl Global for Bound {}

/// Call this after the toolkit has bound its own keys: later bindings win.
/// From then on, changed shortcuts take effect at once.
pub fn bind(cx: &mut App) {
    #[cfg(target_os = "macos")]
    super::macos::listen(cx);
    let toolkit = cx.key_bindings().borrow().bindings().cloned().collect();
    // The settings are read later, which counts as a change.
    let changed = BTreeMap::new();
    bind_ours(&changed, cx);
    cx.set_global(Bound { toolkit, changed });
    cx.observe_global::<SettingValues>(|cx| {
        let changed = CHANGED.get(cx);
        if changed != cx.global::<Bound>().changed {
            // A binding can't be taken away, so all start again.
            cx.clear_key_bindings();
            cx.bind_keys(cx.global::<Bound>().toolkit.clone());
            bind_ours(&changed, cx);
            cx.global_mut::<Bound>().changed = changed;
        }
    })
    .detach();
}

fn bind_ours(changed: &BTreeMap<String, String>, cx: &mut App) {
    let commands = &Registry::global(cx).commands;
    let (local, global): (Vec<_>, Vec<_>) = commands
        .iter()
        .filter_map(|command| Some((command, keys(command, changed)?)))
        .partition(|(command, _)| command.context.is_some());
    // Users may write `ctrl` where we write `secondary`.
    let everywhere: Vec<_> = global.iter().map(|(_, keys)| parse(keys, cx)).collect();
    let bind = |command: &Command, keys: &str, context: Option<&str>| {
        let context = match context {
            Some(context) => Some(KeyBindingContextPredicate::parse(context).ok()?.into()),
            None => None,
        };
        let action = Box::new(RunCommand { id: command.id });
        KeyBinding::load(keys, action, context, false, None, cx).ok()
    };
    // Later bindings win, so what only works in one place comes last.
    let mut bindings: Vec<_> = global
        .iter()
        .filter_map(|(command, keys)| bind(command, keys, None))
        .collect();
    for (command, keys) in local {
        let Some(context) = command.context else {
            continue;
        };
        bindings.extend(bind(command, keys, Some(context)));
        if everywhere.contains(&parse(keys, cx)) {
            // A binding without a context counts as the innermost one. To beat
            // it in a text field, say, this one has to match in there, too.
            let inside = format!("({context}) > !Nowhere");
            bindings.extend(bind(command, keys, Some(&inside)));
        }
    }
    cx.bind_keys(bindings);
    #[cfg(target_os = "macos")]
    super::macos::bind(cx);
}

fn keys<'a>(command: &Command, changed: &'a BTreeMap<String, String>) -> Option<&'a str> {
    match changed.get(command.id) {
        Some(keys) => Some(keys.as_str()).filter(|keys| !keys.is_empty()),
        None => command.shortcut,
    }
}

/// The keys that run a command, for showing them.
pub fn shortcut(id: &str, cx: &App) -> Option<Keystroke> {
    let command = Registry::global(cx).commands.iter().find(|c| c.id == id)?;
    let changed = CHANGED.get(cx);
    parse(keys(command, &changed)?, cx)
}

/// A tooltip that ends with the keys of a command, if it has any.
pub fn with_shortcut(text: &str, id: &str, cx: &App) -> SharedString {
    match shortcut(id, cx) {
        Some(keys) => format!("{text} ({})", Kbd::format(&keys)).into(),
        None => text.to_owned().into(),
    }
}

/// Reads keys such as `secondary-shift-p`.
pub fn parse(keys: &str, cx: &App) -> Option<Keystroke> {
    // Whether `secondary` is Cmd or Ctrl depends on the platform.
    let binding = KeyBinding::load(keys, Box::new(RunCommand { id: "" }), None, false, None, cx);
    Some(binding.ok()?.keystrokes().first()?.inner().clone())
}

/// Whether the user gave this command another shortcut, or took it away.
pub fn is_changed(id: &str, cx: &App) -> bool {
    CHANGED.get(cx).contains_key(id)
}

/// Gives a command another shortcut, or none.
pub fn set_shortcut(id: &str, keys: Option<&Keystroke>, cx: &mut App) {
    let keys = keys.map(|keys| keys.unparse(cx.platform_info().os));
    let mut changed = CHANGED.get(cx);
    changed.insert(id.to_owned(), keys.unwrap_or_default());
    CHANGED.set(changed, cx);
}

/// Back to the shortcut the command came with, or that of all commands.
pub fn reset_shortcuts(id: Option<&str>, cx: &mut App) {
    let mut changed = CHANGED.get(cx);
    match id {
        Some(id) => drop(changed.remove(id)),
        None => changed.clear(),
    }
    CHANGED.set(changed, cx);
}

/// Other commands that these keys run already, in the same place.
pub fn conflicts(id: &str, wanted: &Keystroke, cx: &App) -> Vec<Command> {
    let commands = &Registry::global(cx).commands;
    let Some(context) = commands.iter().find(|c| c.id == id).map(|c| c.context) else {
        return Vec::new();
    };
    let changed = CHANGED.get(cx);
    let same_place =
        |other: &Command| context.is_none() || other.context.is_none() || context == other.context;
    let others = commands.iter().filter(|other| {
        other.id != id
            && same_place(other)
            && keys(other, &changed)
                .and_then(|keys| parse(keys, cx))
                .is_some_and(|keys| keys.key == wanted.key && keys.modifiers == wanted.modifiers)
    });
    others.copied().collect()
}

/// What these keys always do where the command would run.
pub fn fixed(id: &str, wanted: &Keystroke, cx: &App) -> Option<FixedKeys> {
    let registry = Registry::global(cx);
    let context = registry.commands.iter().find(|c| c.id == id)?.context;
    let same_place = |fixed: &FixedKeys| {
        // `Grid > DataTable` is a part of `Grid`.
        let is_around = |context: &str| fixed.context.starts_with(context);
        context.is_none_or(is_around)
    };
    let mut all = registry.fixed_keys.iter().filter(|f| same_place(f));
    let is_wanted = |keys: &Keystroke| keys.key == wanted.key && keys.modifiers == wanted.modifiers;
    all.find(|fixed| {
        let mut keys = fixed.keys.iter().filter_map(|keys| parse(keys, cx));
        keys.any(|keys| is_wanted(&keys))
    })
    .copied()
}

/// The menu behind the otter. Everything else is found by its name, see
/// `features::finder`.
pub const MAIN_MENU: [&[&str]; 3] = [
    &["query.new", "query.open"],
    &["schedule.open", "settings.open", "shortcuts.show"],
    &["app.quit"],
];

/// Which commands work, in the order of the registry.
#[cfg(target_os = "macos")]
pub fn enabled(cx: &App) -> Vec<bool> {
    let commands = &Registry::global(cx).commands;
    commands.iter().map(|command| command.is_here(cx)).collect()
}

/// The menus at the top of the screen, which macOS has for every app. They
/// have all commands, as is usual there.
#[cfg(target_os = "macos")]
pub fn set_menus(cx: &mut App) {
    let menu = |menu: Menu| {
        let commands = Registry::global(cx).commands.iter();
        let mut commands: Vec<_> = commands.filter(|c| c.menu == Some(menu)).collect();
        commands.sort_by_key(|command| command.group);
        let mut items = Vec::new();
        for (ix, command) in commands.iter().enumerate() {
            if ix > 0 && commands[ix - 1].group != command.group {
                items.push(MenuItem::separator());
            }
            let action = RunCommand { id: command.id };
            let item = MenuItem::action(command.title, action);
            items.push(item.disabled(!command.is_here(cx)));
        }
        MenuItems::new(menu.title()).items(items)
    };
    let menus = Menu::ALL.map(menu);
    cx.set_menus(super::macos::menus(menus));
}
