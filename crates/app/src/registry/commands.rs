use gpui_kit::{
    Action, App, KeyBinding, KeyBindingContextPredicate, Menu as MenuItems, MenuItem, Window,
    base::GlobalState,
};

use super::Registry;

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
    pub enabled: fn(&App) -> bool,
    pub run: fn(&mut Window, &mut App),
}

/// The menus, in the order they appear.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Menu {
    File,
    View,
    Connection,
    Query,
    Data,
}

impl Menu {
    const ALL: [Self; 5] = [
        Self::File,
        Self::View,
        Self::Connection,
        Self::Query,
        Self::Data,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::File => "File",
            Self::View => "View",
            Self::Connection => "Connection",
            Self::Query => "Query",
            Self::Data => "Data",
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
            enabled: |_| true,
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
    #[allow(dead_code, reason = "for shortcuts that only make sense in one view")]
    pub const fn context(mut self, context: &'static str) -> Self {
        self.context = Some(context);
        self
    }

    pub const fn enabled(mut self, enabled: fn(&App) -> bool) -> Self {
        self.enabled = enabled;
        self
    }
}

/// The one action behind every command, so features don't have to define and
/// route their own.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = otterbase, no_json)]
pub struct RunCommand {
    pub id: &'static str,
}

/// Runs a command, if it is enabled right now.
pub fn run(id: &str, window: &mut Window, cx: &mut App) {
    let command = Registry::global(cx).commands.iter().find(|c| c.id == id);
    if let Some(command) = command.copied()
        && (command.enabled)(cx)
    {
        (command.run)(window, cx);
    }
}

/// Call this after the toolkit has bound its own keys: later bindings win.
pub fn bind(cx: &mut App) {
    let commands = Registry::global(cx).commands.clone();
    let bindings = commands.iter().filter_map(|command| {
        let context = match command.context {
            Some(context) => Some(KeyBindingContextPredicate::parse(context).ok()?.into()),
            None => None,
        };
        let action = Box::new(RunCommand { id: command.id });
        KeyBinding::load(command.shortcut?, action, context, false, None, cx).ok()
    });
    let bindings: Vec<_> = bindings.collect();
    cx.bind_keys(bindings);
}

/// Which commands are enabled, in the order of the registry.
pub fn enabled(cx: &App) -> Vec<bool> {
    let commands = &Registry::global(cx).commands;
    commands
        .iter()
        .map(|command| (command.enabled)(cx))
        .collect()
}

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
            items.push(item.disabled(!(command.enabled)(cx)));
        }
        MenuItems::new(menu.title()).items(items)
    };
    let menus: Vec<_> = Menu::ALL.map(|name| menu(name).owned()).into();
    GlobalState::global_mut(cx).set_app_menus(menus);
}
