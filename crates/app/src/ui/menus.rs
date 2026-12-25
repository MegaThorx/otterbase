//! What all menus have in common, wherever they open: from a button, or with
//! the right button. A menu is a list of [`Entry`]s, which [`fill`] puts in
//! order.

use std::rc::Rc;

use gpui_kit::{
    assets::IconName,
    base::ScrollbarMode,
    component::{
        ActiveTheme as _,
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    },
    prelude::*,
    *,
};

use crate::registry::{RunCommand, commands};

/// Beyond this many lines, a menu puts what belongs together into lists.
pub const MOST: usize = 10;

type Run = Rc<dyn Fn(&mut Window, &mut App)>;
type Below = Rc<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

/// One line of a menu. Leave out what can't work, rather than graying it out.
#[derive(Clone)]
pub struct Entry {
    pub title: SharedString,
    /// Entries with the same group stand together, in the order they come.
    pub group: &'static str,
    /// Can't be undone. It is red, and always the last one.
    pub danger: bool,
    /// The name of the list it goes to if the menu would get too long. It has
    /// to say what is in it, so never “More” or “Other”.
    pub list: Option<&'static str>,
    /// `None` if it can't be checked at all.
    pub checked: Option<bool>,
    disabled: bool,
    command: Option<&'static str>,
    run: Run,
    below: Option<Below>,
}

impl Entry {
    pub fn new(
        title: impl Into<SharedString>,
        group: &'static str,
        run: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            title: title.into(),
            group,
            danger: false,
            list: None,
            checked: None,
            disabled: false,
            command: None,
            run: Rc::new(run),
            below: None,
        }
    }

    /// Opens another menu next to this one, for a long list of the same kind.
    pub fn list(
        title: impl Into<SharedString>,
        group: &'static str,
        below: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) -> Self {
        Self {
            below: Some(Rc::new(below)),
            ..Self::new(title, group, |_, _| {})
        }
    }

    /// Runs a command, whose keys stand next to it. `None` if the command
    /// doesn't work right now.
    pub fn command(id: &'static str, group: &'static str, cx: &App) -> Option<Self> {
        let command = commands::find(id, cx)?;
        let entry = Self::new(command.title, group, move |window, cx| {
            commands::run(id, window, cx);
        });
        command.is_here(cx).then_some(Self {
            command: Some(id),
            ..entry
        })
    }

    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = title.into();
        self
    }

    /// Shows the keys of this command next to the entry.
    pub fn keys_of(mut self, id: &'static str) -> Self {
        self.command = Some(id);
        self
    }

    /// Where it goes if the menu would get too long.
    pub fn in_list(mut self, title: &'static str) -> Self {
        self.list = Some(title);
        self
    }

    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = Some(checked);
        self
    }

    /// Only where one would look for it, such as saving.
    #[allow(dead_code, reason = "for the pages")]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    fn item(self, window: &mut Window, cx: &mut App) -> PopupMenuItem {
        if let Some(below) = self.below {
            let menu = PopupMenu::build(window, cx, |menu, window, cx| below(menu, window, cx));
            return PopupMenuItem::submenu(self.title, menu);
        }
        let run = self.run;
        let item = PopupMenuItem::new(self.title).disabled(self.disabled);
        let item = match self.command {
            // The menu finds the keys of an action itself.
            Some(id) => item.action(Box::new(RunCommand { id })),
            None => item,
        };
        let item = match self.checked {
            Some(checked) => item.checked(checked),
            None => item,
        };
        let item = if self.danger { item.danger() } else { item };
        item.on_click(move |_, window, cx| run(window, cx))
    }
}

/// A line of a menu: an entry, or a list of some that belong together.
enum Line {
    One(Entry),
    List(&'static str, Vec<Entry>),
}

impl Line {
    /// Whether a line has to be drawn between the two.
    fn is_apart(&self, before: &Self) -> bool {
        let group = |line: &Self| match line {
            Self::One(entry) if entry.danger => "danger",
            Self::One(entry) => entry.group,
            Self::List(_, entries) => entries[0].group,
        };
        let is_list = |line: &Self| match line {
            Self::One(entry) => entry.list.is_some() && !entry.danger,
            Self::List(..) => true,
        };
        group(self) != group(before) && !(is_list(self) && is_list(before))
    }
}

/// What a menu shows. If it is too long, the longer lists are folded first,
/// and then those of two. No list has lists itself, and none is there for a
/// single entry.
fn arrange(entries: Vec<Entry>) -> Vec<Line> {
    let count = |title| {
        let of = entries
            .iter()
            .filter(move |entry| entry.list == Some(title));
        of.count()
    };
    let mut titles: Vec<&'static str> = Vec::new();
    for title in entries.iter().filter_map(|entry| entry.list) {
        if !titles.contains(&title) {
            titles.push(title);
        }
    }
    let mut folded = Vec::new();
    let mut lines = entries.len();
    for least in [3, 2] {
        if lines <= MOST {
            break;
        }
        titles.retain(|title| {
            let count = count(*title);
            if count >= least {
                lines -= count - 1;
                folded.push(*title);
            }
            count < least
        });
    }
    let (mut all, mut last): (Vec<Line>, Vec<Line>) = Default::default();
    for mut entry in entries {
        let Some(title) = entry.list.filter(|title| folded.contains(title)) else {
            let place = if entry.danger { &mut last } else { &mut all };
            place.push(Line::One(entry));
            continue;
        };
        entry.title = within(title, entry.title);
        let known = all.iter_mut().find_map(|line| match line {
            Line::List(other, entries) if *other == title => Some(entries),
            _ => None,
        });
        match known {
            Some(entries) => entries.push(entry),
            None => all.push(Line::List(title, vec![entry])),
        }
    }
    for line in &mut all {
        if let Line::List(_, entries) = line {
            entries.sort_by_key(|entry| entry.danger);
        }
    }
    all.append(&mut last);
    all
}

/// “New” has “Table…” and not “New table…”.
fn within(list: &str, title: SharedString) -> SharedString {
    let rest = title.strip_prefix(list);
    let Some(rest) = rest.and_then(|rest| rest.strip_prefix(' ')) else {
        return title;
    };
    let mut rest = rest.chars();
    let first = rest.next().into_iter().flat_map(char::to_uppercase);
    first.chain(rest).collect::<String>().into()
}

/// Puts the entries into a menu.
pub fn fill(menu: PopupMenu, entries: Vec<Entry>, window: &mut Window, cx: &mut App) -> PopupMenu {
    add(menu, arrange(entries), window, cx)
}

fn add(mut menu: PopupMenu, lines: Vec<Line>, window: &mut Window, cx: &mut App) -> PopupMenu {
    for ix in 0..lines.len() {
        if ix > 0 && lines[ix].is_apart(&lines[ix - 1]) {
            menu = menu.separator();
        }
        menu = menu.item(match &lines[ix] {
            Line::One(entry) => entry.clone().item(window, cx),
            Line::List(title, entries) => {
                let entries = entries.iter().cloned().map(Line::One).collect();
                let below = PopupMenu::build(window, cx, |menu, window, cx| {
                    add(menu, entries, window, cx)
                });
                PopupMenuItem::submenu(*title, below)
            }
        });
    }
    menu
}

/// The titles of a menu as the user finds them, with those of each list after
/// its own, one step further in.
#[cfg(test)]
pub fn outline(entries: Vec<Entry>) -> Vec<String> {
    let mut all = Vec::new();
    for line in arrange(entries) {
        match line {
            Line::One(entry) => all.push(entry.title.to_string()),
            Line::List(title, entries) => {
                assert!(entries.len() > 1, "{title} has only one entry");
                all.push(title.to_owned());
                all.extend(entries.iter().map(|entry| format!("  {}", entry.title)));
            }
        }
    }
    all
}

/// The “…” at the end of a bar, with what doesn't get a button.
pub fn more_button(
    id: &'static str,
    entries: impl Fn(&mut Window, &mut App) -> Vec<Entry> + 'static,
    cx: &App,
) -> AnyElement {
    super::icon_button(id, IconName::Ellipsis, "More", cx)
        .dropdown_menu(move |menu, window, cx| fill(menu, entries(window, cx), window, cx))
        .into_any_element()
}

/// What a menu leaves free of the height of the window.
const MARGIN: Pixels = px(40.);

/// How many menus there are. Some stay around after they were closed.
#[derive(Default)]
struct Menus(usize);

impl Global for Menus {}

/// By itself, a long menu ends at half of the window and hides the rest. Here
/// they get all the room there is.
pub fn init(cx: &mut App) {
    cx.set_global(Menus::default());
    cx.observe_new::<PopupMenu>(|menu, window, cx| {
        let Some(window) = window else { return };
        // Also the one below, which only lends its place.
        if menu.is_empty() {
            return;
        }
        cx.global_mut::<Menus>().0 += 1;
        cx.on_release(|_, cx| cx.global_mut::<Menus>().0 -= 1)
            .detach();
        let height = window.viewport_size().height - MARGIN;
        PopupMenu::build(window, cx, |blank, _, _| {
            let long = std::mem::replace(menu, blank);
            std::mem::replace(menu, long.scrollable(true).max_h(height))
        });
        cx.notify();
    })
    .detach();
}

/// Lets the scrollbars of whatever pops up stay in view, as nothing else says
/// that a menu goes on. Belongs before all other content of the window, whose
/// scrollbars stay as they are.
pub fn scrollbars() -> impl IntoElement {
    let usual = |cx: &mut App| {
        let mode = cx.theme().scrollbar_mode;
        set_mode(mode, cx);
    };
    let always = |cx: &mut App| {
        if cx.global::<Menus>().0 > 0 {
            set_mode(ScrollbarMode::Always, cx);
        }
    };
    div()
        .absolute()
        .child(canvas(
            move |_, _, cx| usual(cx),
            move |_, _, _, cx| usual(cx),
        ))
        // Pop-ups are drawn after everything else. This is too, but first.
        .child(deferred(canvas(
            move |_, _, cx| always(cx),
            move |_, _, _, cx| always(cx),
        )))
}

fn set_mode(mode: ScrollbarMode, cx: &mut App) {
    if base::Theme::global(cx).scrollbar.mode() != mode {
        let theme = base::Theme::global_mut(cx);
        theme.scrollbar = theme.scrollbar.clone().with_mode(mode);
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, MOST, outline};

    fn entry(title: &'static str) -> Entry {
        Entry::new(title, "", |_, _| {})
    }

    fn listed(title: &'static str, list: &'static str) -> Entry {
        entry(title).in_list(list)
    }

    #[test]
    fn a_short_menu_has_no_lists() {
        let mut all = vec![entry("Drop…").danger()];
        all.extend(vec![listed("New table", "New"); MOST - 1]);
        let mut titles = vec!["New table"; MOST - 1];
        titles.push("Drop…");
        assert_eq!(outline(all), titles);
    }

    #[test]
    fn a_long_menu_folds_the_longer_lists_first() {
        let mut all = vec![entry("Open"), entry("Drop…").danger()];
        all.extend(["New table", "New view…", "Attach…"].map(|title| listed(title, "New")));
        all.extend(["Rename…", "Comment…"].map(|title| listed(title, "Change")));
        all.push(listed("Search", "Data"));
        all.extend(vec![entry("Other"); 3]);
        let folded = [
            "Open",
            "New",
            "  Table",
            "  View…",
            "  Attach…",
            "Rename…",
            "Comment…",
            "Search",
            "Other",
            "Other",
            "Other",
            "Drop…",
        ];
        assert_eq!(outline(all.clone()), folded);
        all.extend(vec![entry("Other"); 2]);
        assert_eq!(
            outline(all)[5..9],
            ["Change", "  Rename…", "  Comment…", "Search"]
        );
    }

    #[test]
    fn what_cannot_be_undone_is_the_last_of_its_list() {
        let mut all = vec![listed("Delete all rows…", "Data").danger()];
        all.extend(["Import…", "Export…"].map(|title| listed(title, "Data")));
        all.extend(vec![entry("Other"); MOST]);
        let titles = outline(all);
        assert_eq!(
            titles[..4],
            ["Data", "  Import…", "  Export…", "  Delete all rows…"]
        );
    }
}
