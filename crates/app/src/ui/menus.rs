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

/// A menu has no more entries than this. The others are behind “More”.
pub const MOST: usize = 7;

type Run = Rc<dyn Fn(&mut Window, &mut App)>;
type Below = Rc<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

/// One line of a menu. Leave out what can't work, rather than graying it out.
#[derive(Clone)]
pub struct Entry {
    pub title: SharedString,
    /// Entries with the same group stand together, in the order they come.
    pub group: &'static str,
    /// Belongs behind “More”, however short the menu is.
    pub rare: bool,
    /// Can't be undone. It is red, and always the last one.
    pub danger: bool,
    /// The name of the list it goes to if “More” would get too long.
    pub section: Option<&'static str>,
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
            rare: false,
            danger: false,
            section: None,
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

    pub fn rare(mut self) -> Self {
        self.rare = true;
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

/// Which entries a menu shows, and which are behind “More”.
pub fn arrange(entries: Vec<Entry>) -> (Vec<Entry>, Vec<Entry>) {
    let is_last = |entry: &Entry| entry.danger && !entry.rare;
    let (last, others): (Vec<_>, Vec<_>) = entries.into_iter().partition(is_last);
    let (mut more, mut shown): (Vec<_>, Vec<_>) = others.into_iter().partition(|entry| entry.rare);
    more.sort_by_key(|entry| entry.danger);
    // Nothing is gained by hiding a single entry.
    if more.len() == 1 && shown.len() + last.len() < MOST {
        shown.append(&mut more);
    }
    let is_long = shown.len() + last.len() + usize::from(!more.is_empty()) > MOST;
    if is_long {
        let rest = shown.split_off(MOST.saturating_sub(last.len() + 1));
        more.splice(0..0, rest);
    }
    shown.extend(last);
    (shown, more)
}

/// Puts the entries into a menu.
pub fn fill(
    mut menu: PopupMenu,
    entries: Vec<Entry>,
    window: &mut Window,
    cx: &mut App,
) -> PopupMenu {
    let (shown, more) = arrange(entries);
    let mut more = (!more.is_empty()).then_some(more);
    let mut before: Option<&'static str> = None;
    for entry in shown {
        if entry.danger
            && let Some(more) = more.take()
        {
            menu = menu.item(more_item(more, window, cx));
        }
        let group = if entry.danger { "danger" } else { entry.group };
        if before.replace(group).is_some_and(|before| before != group) {
            menu = menu.separator();
        }
        menu = menu.item(entry.item(window, cx));
    }
    match more {
        Some(more) => menu.item(more_item(more, window, cx)),
        None => menu,
    }
}

/// A line of “More”: an entry, or a list of more of them.
enum Line {
    One(Entry),
    List(&'static str, Vec<Line>),
}

impl Line {
    fn group(&self) -> &'static str {
        match self {
            Self::One(entry) if entry.danger => "danger",
            Self::One(entry) => entry.group,
            Self::List(..) => "lists",
        }
    }
}

/// Lets no list get longer than [`MOST`]: first the sections get lists of
/// their own, then whatever is still too much.
fn nest(entries: Vec<Entry>) -> Vec<Line> {
    if entries.len() <= MOST {
        return entries.into_iter().map(Line::One).collect();
    }
    let mut sections: Vec<(&'static str, Vec<Entry>)> = Vec::new();
    let (mut lines, mut last) = (Vec::new(), Vec::new());
    for entry in entries {
        match entry.section {
            _ if entry.danger => last.push(Line::One(entry)),
            None => lines.push(Line::One(entry)),
            Some(title) => match sections.iter_mut().find(|(other, _)| *other == title) {
                Some((_, entries)) => entries.push(entry),
                None => sections.push((title, vec![entry])),
            },
        }
    }
    lines.extend(
        sections
            .into_iter()
            .map(|(title, mut entries)| match entries.len() {
                1 => Line::One(entries.remove(0)),
                _ => {
                    for entry in &mut entries {
                        entry.section = None;
                    }
                    Line::List(title, nest(entries))
                }
            }),
    );
    lines.extend(last);
    shorten(lines)
}

fn shorten(mut lines: Vec<Line>) -> Vec<Line> {
    if lines.len() > MOST {
        let rest = lines.split_off(MOST - 1);
        lines.push(Line::List("More", shorten(rest)));
    }
    lines
}

fn more_item(entries: Vec<Entry>, window: &mut Window, cx: &mut App) -> PopupMenuItem {
    list_item("More", nest(entries), window, cx)
}

fn list_item(
    title: &'static str,
    lines: Vec<Line>,
    window: &mut Window,
    cx: &mut App,
) -> PopupMenuItem {
    let menu = PopupMenu::build(window, cx, |mut menu, window, cx| {
        let mut before = None;
        for line in lines {
            let group = line.group();
            if before.replace(group).is_some_and(|before| before != group) {
                menu = menu.separator();
            }
            menu = menu.item(match line {
                Line::One(entry) => entry.item(window, cx),
                Line::List(title, lines) => list_item(title, lines, window, cx),
            });
        }
        menu
    });
    PopupMenuItem::submenu(title, menu)
}

/// The titles of a menu as the user finds them, with those of each list after
/// its own, one step further in.
#[cfg(test)]
pub fn outline(entries: Vec<Entry>) -> Vec<String> {
    fn add(lines: Vec<Line>, depth: usize, all: &mut Vec<String>) {
        assert!(lines.len() <= MOST);
        for line in lines {
            let indent = "  ".repeat(depth);
            match line {
                Line::One(entry) => all.push(format!("{indent}{}", entry.title)),
                Line::List(title, lines) => {
                    all.push(format!("{indent}{title}"));
                    add(lines, depth + 1, all);
                }
            }
        }
    }
    let (shown, more) = arrange(entries);
    let (last, mut lines): (Vec<_>, Vec<_>) = shown.into_iter().partition(|entry| entry.danger);
    let mut all = Vec::new();
    let mut lines: Vec<_> = lines.drain(..).map(Line::One).collect();
    if !more.is_empty() {
        lines.push(Line::List("More", nest(more)));
    }
    lines.extend(last.into_iter().map(Line::One));
    add(lines, 0, &mut all);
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
    use super::{Entry, MOST, arrange, outline};

    fn entry(title: &'static str) -> Entry {
        Entry::new(title, "", |_, _| {})
    }

    fn titles(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|entry| entry.title.as_ref()).collect()
    }

    #[test]
    fn a_menu_is_never_longer_than_seven() {
        for (common, rare, danger) in
            (0..12).flat_map(|c| (0..12).flat_map(move |r| (0..3).map(move |d| (c, r, d))))
        {
            let mut all = vec![entry("danger").danger(); danger];
            all.extend(vec![entry("common"); common]);
            all.extend(vec![entry("rare").rare(); rare]);
            // It also looks at each list below.
            assert!(outline(all.clone()).len() >= common + rare + danger);
            let (shown, more) = arrange(all);
            assert!(shown.len() + usize::from(!more.is_empty()) <= MOST);
            assert_eq!(shown.len() + more.len(), common + rare + danger);
            // What can't be undone is at the end, and never hidden.
            let last = &shown[shown.len() - danger..];
            assert!(last.iter().all(|entry| entry.danger));
            assert_ne!(more.len(), 1, "{common} {rare} {danger}");
        }
    }

    #[test]
    fn rare_entries_come_after_the_ones_without_room() {
        let mut all: Vec<_> = ["a", "b", "c", "d", "e", "f", "g"].map(entry).into();
        all.insert(0, entry("rare").rare());
        all.insert(0, entry("drop").danger());
        let (shown, more) = arrange(all);
        assert_eq!(titles(&shown), ["a", "b", "c", "d", "e", "drop"]);
        assert_eq!(titles(&more), ["f", "g", "rare"]);
    }

    #[test]
    fn what_is_too_much_for_more_goes_into_its_sections() {
        let rare = |title, section| Entry {
            section,
            ..entry(title).rare()
        };
        let mut all = vec![entry("open"), entry("drop").danger()];
        all.extend(["a", "b", "c", "d"].map(|title| rare(title, Some("View"))));
        all.push(rare("only", Some("New")));
        all.push(rare("alone", None));
        assert_eq!(outline(all.clone())[1..3], ["More", "  a"]);
        all.extend(["e", "f"].map(|title| rare(title, Some("Edit"))));
        all.push(rare("empty", None).danger());
        assert_eq!(
            outline(all),
            [
                "open", "More", "  alone", "  View", "    a", "    b", "    c", "    d", "  only",
                "  Edit", "    e", "    f", "  empty", "drop"
            ]
        );
    }
}
