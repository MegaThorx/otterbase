use std::{collections::HashSet, ops::Range, time::Duration};

use gpui_kit::{
    assets::IconName,
    base::actions::{SelectDown, SelectUp},
    component::{
        Disableable as _, Icon, Sizable as _,
        checkbox::Checkbox,
        h_flex,
        input::{InputEvent, InputState},
        menu::{ContextMenuExt as _, DropdownMenu as _},
        scroll::ScrollableElement as _,
        spinner::Spinner,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Connection, QueryError,
    admin::{MatchKind, SearchHit, SearchTable, SearchType, ValueSearch},
    catalog::ObjectName,
    data::Filter,
};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    TIME,
    run::{self, Fate, MOST, ROWS_PER_TABLE},
};
use crate::{
    features::table_data,
    registry::{Document, DocumentEvent, Saved},
    state::{State, jobs::JobsEvent},
    ui::{self, ActiveLook as _, Letters as _, Scene, menus::Entry, size},
};

/// How tall a line of the results is.
const LINE: f32 = 32.;

pub(super) fn state(place: Option<&ObjectName>) -> Value {
    json!({ "schema": place.map(|place| &place.schema), "table": place.map(|place| &place.name) })
}

/// A tab that looks for a value in the tables of a connection.
pub struct SearchView {
    id: Uuid,
    /// Only this schema or table is picked at first.
    place: Option<ObjectName>,
    connection: Option<Connection>,
    tables: Vec<SearchTable>,
    fates: Vec<Fate>,
    picked: HashSet<usize>,
    /// The tables that fit the filter above them.
    shown: Vec<usize>,
    text: Entity<InputState>,
    filter: Entity<InputState>,
    kind: MatchKind,
    case_sensitive: bool,
    types: Vec<SearchType>,
    hits: Vec<SearchHit>,
    /// The rows that were found, by table.
    groups: Vec<Group>,
    lines: Vec<Line>,
    /// One of the hits.
    selected: Option<usize>,
    /// What the hits were found with.
    searched: Option<ValueSearch>,
    results: UniformListScrollHandle,
    results_focus: FocusHandle,
    job: Option<u64>,
    /// How the last search went.
    summary: SharedString,
    error: Option<SharedString>,
    reading: Option<Task<()>>,
    focus: FocusHandle,
}

/// What was found in a table.
struct Group {
    table: ObjectName,
    /// The columns that say which row it is, and those that match in any.
    keys: Vec<String>,
    columns: Vec<String>,
    hits: Vec<usize>,
}

/// The results from top to bottom. All lines have the same height.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Line {
    Gap,
    Title(usize),
    Names(usize),
    /// The group, and which of the hits.
    Hit(usize, usize),
}

fn group(hits: &[SearchHit]) -> (Vec<Group>, Vec<Line>) {
    let mut groups: Vec<Group> = Vec::new();
    for (ix, hit) in hits.iter().enumerate() {
        // The rows of a table come together.
        if groups.last().is_none_or(|last| last.table != hit.table) {
            groups.push(Group {
                table: hit.table.clone(),
                keys: hit.key.iter().map(|(name, _)| name.clone()).collect(),
                columns: Vec::new(),
                hits: Vec::new(),
            });
        }
        let Some(group) = groups.last_mut() else {
            continue;
        };
        for (name, _) in &hit.matches {
            if !group.columns.contains(name) {
                group.columns.push(name.clone());
            }
        }
        group.hits.push(ix);
    }
    let lines = groups.iter().enumerate().flat_map(|(ix, group)| {
        let gap = (ix > 0).then_some(Line::Gap);
        let hits = group.hits.iter().map(move |hit| Line::Hit(ix, *hit));
        let head = [Line::Title(ix), Line::Names(ix)];
        gap.into_iter().chain(head).chain(hits)
    });
    let lines = lines.collect();
    (groups, lines)
}

/// Black or white can be read on any color, one of them always well enough.
fn mark_style(color: Hsla) -> HighlightStyle {
    let is_dark = ui::contrast(white(), color) > ui::contrast(black(), color);
    HighlightStyle {
        background_color: Some(color),
        color: Some(if is_dark { white() } else { black() }),
        font_weight: Some(FontWeight::SEMIBOLD),
        ..HighlightStyle::default()
    }
}

/// Where in a value the text is that was looked for.
fn marks(value: &str, search: &ValueSearch) -> Vec<Range<usize>> {
    let fold = |c: char| match search.case_sensitive {
        true => c,
        false => c.to_lowercase().next().unwrap_or(c),
    };
    let ends_at = |start: usize| {
        let mut rest = value[start..].char_indices();
        let mut end = start;
        for wanted in search.text.chars() {
            let (at, found) = rest.next()?;
            if fold(found) != fold(wanted) {
                return None;
            }
            end = start + at + found.len_utf8();
        }
        (end > start).then_some(end)
    };
    if search.kind == MatchKind::Pattern {
        // Only the server knows how it reads the pattern.
        return Vec::new();
    }
    let mut found: Vec<Range<usize>> = Vec::new();
    for (start, _) in value.char_indices() {
        if search.kind != MatchKind::Contains && start > 0 {
            break;
        }
        if found.last().is_some_and(|last| start < last.end) {
            continue;
        }
        if let Some(end) = ends_at(start) {
            found.push(start..end);
        }
    }
    found
}

impl EventEmitter<DocumentEvent> for SearchView {}

impl Document for SearchView {
    const KIND: &'static str = "search";

    fn open(saved: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let field = |name: &str| saved.state.get(name)?.as_str().map(str::to_owned);
        let place = field("schema")
            .map(|schema| ObjectName::new(schema, field("table").unwrap_or_default()));
        let text = cx.new(|cx| InputState::new(window, cx).placeholder("What to look for"));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter tables"));
        cx.subscribe(&text, |this, _, event, cx| match event {
            InputEvent::PressEnter { .. } => this.start(cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        })
        .detach();
        cx.subscribe(&filter, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.arrange(cx);
            }
        })
        .detach();
        let id = saved.connection.unwrap_or_default();
        // It can be cancelled from the status bar as well.
        let jobs = State::global(cx).jobs.clone();
        cx.subscribe(&jobs, |this, jobs, _: &JobsEvent, cx| {
            let is_gone = |id: u64| !jobs.read(cx).running().iter().any(|job| job.id == id);
            if this.job.is_some_and(is_gone) {
                this.ended(cx);
            }
        })
        .detach();
        Self {
            id,
            place,
            connection: None,
            tables: Vec::new(),
            fates: Vec::new(),
            picked: HashSet::new(),
            shown: Vec::new(),
            focus: text.focus_handle(cx),
            text,
            filter,
            kind: MatchKind::Contains,
            case_sensitive: false,
            types: SearchType::ALL.to_vec(),
            hits: Vec::new(),
            groups: Vec::new(),
            lines: Vec::new(),
            selected: None,
            searched: None,
            results: UniformListScrollHandle::new(),
            results_focus: cx.focus_handle().tab_stop(true),
            job: None,
            summary: SharedString::default(),
            error: None,
            reading: None,
        }
    }

    fn save(&self, _: &App) -> Saved {
        Saved {
            connection: Some(self.id),
            state: state(self.place.as_ref()),
            ..Saved::default()
        }
    }

    fn title(&self, _: &App) -> SharedString {
        match &self.place {
            Some(place) if place.name.is_empty() => format!("Search in {}", place.schema).into(),
            Some(place) => format!("Search in {}", place.name).into(),
            None => "Search in tables".into(),
        }
    }

    fn icon(&self) -> IconName {
        IconName::Search
    }

    fn connection(&self) -> Option<Uuid> {
        Some(self.id)
    }
}

/// Opens the table with only this row.
pub fn open_row(connection: Uuid, hit: &SearchHit, window: &mut Window, cx: &mut App) {
    open_rows(connection, &[hit], window, cx);
}

/// The same with some rows of one table.
fn open_rows(connection: Uuid, hits: &[&SearchHit], window: &mut Window, cx: &mut App) {
    let Some(first) = hits.first() else {
        return;
    };
    let connections = State::global(cx).connections.read(cx);
    let Some(open) = connections.connection(connection) else {
        return;
    };
    let filter = Filter {
        sql: match hits {
            [hit] => hit.condition(open.dialect()),
            hits => {
                let each = hits.iter();
                let each = each.map(|hit| format!("({})", hit.condition(open.dialect())));
                each.collect::<Vec<_>>().join(" or ")
            }
        },
        ..Filter::default()
    };
    table_data::open(connection, first.table.clone(), filter, window, cx);
}

fn hit_menu(connection: Uuid, hit: &SearchHit) -> Vec<Entry> {
    let opened = hit.clone();
    let open = Entry::new("Open row", "open", move |window, cx| {
        open_row(connection, &opened, window, cx);
    });
    let copy = hit.matches.iter().enumerate().map(|(ix, (name, value))| {
        let value = value.clone();
        let entry = Entry::new(format!("Copy {name}"), "copy", move |_, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
        });
        // The menu stays short.
        if ix < 5 { entry } else { entry.rare() }
    });
    std::iter::once(open).chain(copy).collect()
}

impl SearchView {
    /// Reads which tables there are, connecting first if need be.
    fn read_tables(&mut self, cx: &mut Context<Self>) {
        let connections = State::global(cx).connections.clone();
        let opened = connections.update(cx, |connections, cx| connections.open(self.id, cx));
        self.error = None;
        self.reading = Some(cx.spawn(async move |this, cx| {
            let read = async {
                let stopped = || QueryError::new("Connecting was stopped.");
                let open = opened.recv().await.map_err(|_| stopped())?;
                let connection = open.map_err(|error| QueryError::new(error.message))?;
                let admin = connection.driver().administration();
                let admin = admin.filter(|_| connection.capabilities().value_search);
                let Some(admin) = admin else {
                    return Err(QueryError::new(
                        "Searching in tables isn't supported for this kind of database yet.",
                    ));
                };
                let session = run::session(&connection).await?;
                let tables = admin.searchable(&session, &[]).await?;
                Ok((connection, tables))
            };
            let read: Result<(Connection, Vec<SearchTable>), QueryError> = read.await;
            let _ = this.update(cx, |this, cx| {
                this.reading = None;
                match read {
                    Ok((connection, tables)) => this.got_tables(connection, tables, cx),
                    Err(error) => this.error = Some(error.message.into()),
                }
                cx.notify();
            });
        }));
    }

    fn got_tables(
        &mut self,
        connection: Connection,
        tables: Vec<SearchTable>,
        cx: &mut Context<Self>,
    ) {
        let is_picked = |table: &SearchTable| match &self.place {
            Some(place) => {
                place.schema == table.name.schema
                    && (place.name.is_empty() || place.name == table.name.name)
            }
            None => true,
        };
        let picked = tables.iter().enumerate();
        self.picked = picked
            .filter(|(_, table)| is_picked(table))
            .map(|(ix, _)| ix)
            .collect();
        self.connection = Some(connection);
        self.fates = vec![Fate::Waiting; tables.len()];
        self.tables = tables;
        self.arrange(cx);
    }

    fn arrange(&mut self, cx: &mut Context<Self>) {
        let text = self.filter.read(cx).value().trim().to_lowercase();
        let tables = self.tables.iter().enumerate();
        let fitting =
            tables.filter(|(_, table)| table.name.to_string().to_lowercase().contains(&text));
        self.shown = fitting.map(|(ix, _)| ix).collect();
        // The search goes from small to large, but people look for names.
        self.shown.sort_by_key(|ix| {
            let name = &self.tables[*ix].name;
            (name.schema.clone(), name.name.clone())
        });
        cx.notify();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let text = self.text.read(cx).value().to_string();
        let Some(connection) = self.connection.clone() else {
            return;
        };
        if text.is_empty() || self.job.is_some() || self.picked.is_empty() {
            return;
        }
        let search = ValueSearch {
            text,
            kind: self.kind,
            case_sensitive: self.case_sensitive,
            types: self.types.clone(),
            rows_per_table: ROWS_PER_TABLE,
            time_per_table: Duration::from_secs(TIME.get(cx).max(1).into()),
        };
        self.fates.fill(Fate::Waiting);
        self.hits.clear();
        self.arrange_hits();
        self.selected = None;
        self.summary = SharedString::default();
        self.searched = Some(search.clone());
        let tables = self.tables.iter().cloned().enumerate();
        let tables = tables.filter(|(ix, _)| self.picked.contains(ix)).collect();
        self.job = Some(run::start(cx.weak_entity(), connection, search, tables, cx));
        cx.notify();
    }

    fn arrange_hits(&mut self) {
        (self.groups, self.lines) = group(&self.hits);
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let last = self.hits.len().saturating_sub(1);
        let at = self.selected;
        let hit = at.map_or(0, |at| at.saturating_add_signed(by).min(last));
        let mut lines = self.lines.iter();
        let line = lines.position(|line| matches!(line, Line::Hit(_, other) if *other == hit));
        if let Some(line) = line {
            self.selected = Some(hit);
            self.results.scroll_to_item(line, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.job {
            let jobs = State::global(cx).jobs.clone();
            // The view hears of it like of any other end.
            cx.defer(move |cx| jobs.update(cx, |jobs, cx| jobs.cancel(id, cx)));
        }
    }

    pub(super) fn heard(
        &mut self,
        table: usize,
        fate: Fate,
        hits: Vec<SearchHit>,
        cx: &mut Context<Self>,
    ) {
        if let Some(place) = self.fates.get_mut(table) {
            *place = fate;
        }
        if !hits.is_empty() {
            self.hits.extend(hits);
            self.arrange_hits();
        }
        cx.notify();
    }

    pub(super) fn ended(&mut self, cx: &mut Context<Self>) {
        if self.job.take().is_none() {
            return;
        }
        for fate in &mut self.fates {
            if *fate == Fate::Searching {
                *fate = Fate::Waiting;
            }
        }
        let count = |fits: fn(&Fate) -> bool| {
            let picked = self.picked.iter();
            picked.filter(|ix| fits(&self.fates[**ix])).count()
        };
        let searched = count(|fate| matches!(fate, Fate::Found(_)));
        let skipped = count(|fate| matches!(fate, Fate::Skipped));
        let failed = count(|fate| matches!(fate, Fate::Failed(_)));
        let left = count(|fate| matches!(fate, Fate::Waiting));
        let mut text = format!(
            "{} found, {} searched",
            ui::count(self.hits.len(), "row", "rows"),
            ui::count(searched, "table", "tables"),
        );
        if skipped > 0 {
            text += &format!(", {} without a column for it", ui::grouped(skipped));
        }
        if failed > 0 {
            text += &format!(", {} gave an error or took too long", ui::grouped(failed));
        }
        if left > 0 {
            let why = if self.hits.len() >= MOST {
                "enough was found"
            } else {
                "stopped"
            };
            text += &format!(", {} not searched ({why})", ui::grouped(left));
        }
        self.summary = text.into();
        cx.notify();
    }

    #[cfg(test)]
    pub fn hits(&self) -> &[SearchHit] {
        &self.hits
    }

    #[cfg(test)]
    pub fn is_ready(&self) -> bool {
        self.connection.is_some() && self.job.is_none()
    }

    #[cfg(test)]
    pub fn look_for(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.to_owned();
        self.text
            .update(cx, |input, cx| input.set_value(text, window, cx));
        self.start(cx);
    }

    fn row(&self, place: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ix = *self.shown.get(place)?;
        let table = self.tables.get(ix)?;
        let look = *cx.look();
        let quiet = look.quiet;
        let is_picked = self.picked.contains(&ix);
        let fate = &self.fates[ix];
        let note = match fate {
            Fate::Waiting => div().text_color(quiet).child(match table.rows {
                Some(rows) => format!("~{}", ui::grouped(rows as usize)),
                None => String::new(),
            }),
            Fate::Searching => div().child(Spinner::new().xsmall()),
            Fate::Skipped => div().text_color(quiet).child("no such column"),
            Fate::Found(0) => div().text_color(quiet).child("–"),
            Fate::Found(count) if *count >= ROWS_PER_TABLE => {
                div().title_font().child(format!("first {count}"))
            }
            Fate::Found(count) => div().title_font().child(ui::grouped(*count)),
            Fate::Failed(_) => div().child(
                Icon::new(IconName::TriangleAlert)
                    .xsmall()
                    .text_color(look.warning),
            ),
        };
        let hint = match fate {
            Fate::Failed(message) => Some(message.clone()),
            Fate::Skipped => Some("None of its columns can hold this value.".into()),
            _ if table.is_restricted => {
                Some("Some of its columns can't be read by this user.".into())
            }
            _ => None,
        };
        Some(
            h_flex()
                .id(ix)
                .w_full()
                .h(size(30.))
                .px(size(10.))
                .gap(size(9.))
                .rounded(size(10.))
                .body()
                .hover(move |this| this.bg(look.chosen.opacity(0.35)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.picked.remove(&ix) {
                        this.picked.insert(ix);
                    }
                    cx.notify();
                }))
                .child(Checkbox::new(("picked", ix)).checked(is_picked))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(table.name.to_string()),
                )
                .child(div().flex_shrink_0().small_text().child(note))
                .when_some(hint, |this, hint| {
                    this.tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(hint.clone()).build(window, cx)
                    })
                })
                .into_any_element(),
        )
    }

    fn tables(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let rows = cx.processor(|this: &mut Self, range: Range<usize>, _, cx| {
            range.filter_map(|ix| this.row(ix, cx)).collect::<Vec<_>>()
        });
        let all = self.shown.iter().all(|ix| self.picked.contains(ix));
        v_flex()
            .w(size(290.))
            .h_full()
            .flex_shrink_0()
            .gap(size(6.))
            .child(
                h_flex()
                    .gap(size(4.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(ui::search_field(&self.filter, cx).aria_label("Filter tables")),
                    )
                    .child(
                        ui::ghost_button("all", if all { "None" } else { "All" }).on_click(
                            cx.listener(move |this, _, _, cx| {
                                for ix in &this.shown {
                                    match all {
                                        true => this.picked.remove(ix),
                                        false => this.picked.insert(*ix),
                                    };
                                }
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(uniform_list("tables", self.shown.len(), rows).size_full()),
            )
            .child(
                div()
                    .px(size(10.))
                    .small_text()
                    .text_color(cx.look().quiet)
                    .child(format!(
                        "{} of {}",
                        ui::grouped(self.picked.len()),
                        ui::count(self.tables.len(), "table", "tables")
                    )),
            )
    }

    /// One line of the results.
    fn line(&self, ix: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let look = *cx.look();
        let line = *self.lines.get(ix)?;
        let base = || h_flex().w_full().h(size(LINE)).gap(size(10.)).body();
        let (group_ix, hit_ix) = match line {
            Line::Gap => return Some(base().into_any_element()),
            Line::Title(group) => {
                let shown = self.groups.get(group)?;
                let count = ui::count(shown.hits.len(), "row", "rows");
                let open = ui::ghost_button(("open", group), "Open these rows")
                    .icon(IconName::ChevronRight)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let hits = this.groups.get(group).map(|group| &group.hits);
                        let hits = hits.into_iter().flatten();
                        let hits: Vec<_> = hits.filter_map(|ix| this.hits.get(*ix)).collect();
                        open_rows(this.id, &hits, window, cx);
                    }));
                return Some(
                    base()
                        .child(
                            Icon::new(IconName::Table2)
                                .size(size(16.))
                                .text_color(look.rows),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .title_font()
                                .child(shown.table.to_string()),
                        )
                        .child(div().text_color(look.quiet).child(count))
                        .child(ui::gap())
                        .child(open)
                        .into_any_element(),
                );
            }
            Line::Names(group) => (group, None),
            Line::Hit(group, hit) => (group, Some(hit)),
        };
        let group = self.groups.get(group_ix)?;
        let key = || div().flex_1().flex_basis(px(0.)).min_w_0().truncate();
        let value = || {
            let mut cell = key();
            cell.style().flex_grow = Some(2.);
            cell
        };
        let is_last = !matches!(self.lines.get(ix + 1), Some(Line::Hit(..)));
        let base = base()
            .px(size(10.))
            .bg(look.window)
            .when(is_last, |this| this.rounded_b(size(14.)));
        let Some(hit_ix) = hit_ix else {
            let names = group.keys.iter().map(|name| name.replace('"', ""));
            return Some(
                base.rounded_t(size(14.))
                    .title_font()
                    .text_color(look.quiet)
                    .children(names.map(|name| key().child(name)))
                    .children(group.columns.iter().map(|name| value().child(name.clone())))
                    .into_any_element(),
            );
        };
        let hit = self.hits.get(hit_ix)?;
        let is_selected = self.selected == Some(hit_ix);
        let found = mark_style(look.key);
        let values = group.columns.iter().map(|name| {
            let mut matches = hit.matches.iter();
            let text = matches.find(|(other, _)| other == name);
            value().children(text.map(|(_, text)| {
                let text = text.replace(['\n', '\r', '\t'], " ");
                let search = self.searched.as_ref();
                let marks = search.map_or(Vec::new(), |search| marks(&text, search));
                StyledText::new(text).with_highlights(marks.into_iter().map(|mark| (mark, found)))
            }))
        });
        let (id, opened, shown) = (self.id, hit.clone(), hit.clone());
        let label = hit
            .matches
            .iter()
            .map(|(name, value)| format!("{name} {value}"));
        let label = format!("{}: {}", hit.table, label.collect::<Vec<_>>().join(", "));
        Some(
            base.id(("hit", hit_ix))
                .test_support()
                .role(Role::ListItem)
                .aria_label(label)
                .aria_selected(is_selected)
                .border_t_1()
                .border_color(look.row_line)
                .when(is_selected, |this| this.bg(look.chosen))
                .when(!is_selected, |this| {
                    this.hover(move |this| this.bg(look.raised))
                })
                .children(hit.key.iter().map(|(_, value)| key().child(value.clone())))
                .children(values)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.results_focus.focus(window, cx);
                        this.selected = Some(hit_ix);
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _, _, cx| {
                        this.selected = Some(hit_ix);
                        cx.notify();
                    }),
                )
                .on_click(move |event, window, cx| {
                    if event.click_count() == 2 {
                        open_row(id, &opened, window, cx);
                    }
                })
                .context_menu(move |menu, window, cx| {
                    ui::menus::fill(menu, hit_menu(id, &shown), window, cx)
                })
                .into_any_element(),
        )
    }

    fn results(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let lines = cx.processor(|this: &mut Self, range: Range<usize>, _, cx| {
            range.filter_map(|ix| this.line(ix, cx)).collect::<Vec<_>>()
        });
        div()
            .id("results")
            .key_context("Tree")
            .track_focus(&self.results_focus)
            .role(Role::List)
            .aria_label("Rows that were found")
            .relative()
            .size_full()
            .on_action(cx.listener(|this, _: &SelectUp, _, cx| this.step(-1, cx)))
            .on_action(cx.listener(|this, _: &SelectDown, _, cx| this.step(1, cx)))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let keys = &event.keystroke;
                let hit = this.selected.and_then(|ix| this.hits.get(ix)).cloned();
                if let Some(hit) = hit.filter(|_| keys.key == "enter" && !keys.modifiers.modified())
                {
                    open_row(this.id, &hit, window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                uniform_list("hits", self.lines.len(), lines)
                    .track_scroll(&self.results)
                    .size_full(),
            )
            .vertical_scrollbar(&self.results)
    }

    fn form(&self, status: SharedString, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (kind, types) = (self.kind, self.types.clone());
        let types_label = match types.len() {
            count if count == SearchType::ALL.len() => "In all types".to_owned(),
            1 => format!("In {}", types[0].name().to_lowercase()),
            count => format!("In {count} types"),
        };
        let can_start = self.connection.is_some()
            && !self.text.read(cx).value().is_empty()
            && !self.picked.is_empty();
        let (kinds, this) = (cx.weak_entity(), cx.weak_entity());
        let kinds = ui::select_button("kind", kind.name(), cx)
            .w(size(170.))
            .dropdown_menu(move |menu, window, cx| {
                let entries = MatchKind::ALL.map(|other| {
                    let this = kinds.clone();
                    let choose = move |_: &mut Window, cx: &mut App| {
                        let _ = this.update(cx, |this, cx| {
                            this.kind = other;
                            cx.notify();
                        });
                    };
                    Entry::new(other.name(), "kind", choose).checked(other == kind)
                });
                ui::menus::fill(menu, entries.into(), window, cx)
            });
        let types = ui::select_button("types", types_label, cx)
            .w(size(150.))
            .dropdown_menu(move |menu, window, cx| {
                let entries = SearchType::ALL.iter().map(|other| {
                    let (this, other) = (this.clone(), *other);
                    let choose = move |_: &mut Window, cx: &mut App| {
                        let _ = this.update(cx, |this, cx| {
                            match this.types.contains(&other) {
                                // Without any there is nothing to do.
                                true if this.types.len() == 1 => {}
                                true => this.types.retain(|kind| *kind != other),
                                false => this.types.push(other),
                            }
                            cx.notify();
                        });
                    };
                    Entry::new(other.name(), "type", choose).checked(types.contains(&other))
                });
                ui::menus::fill(menu, entries.collect(), window, cx)
            });
        let run = match self.job.is_some() {
            true => ui::plain_button("stop", "Stop")
                .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
            false => ui::primary_button("search", "Search")
                .disabled(!can_start)
                .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
        };
        let title = match &self.place {
            Some(place) if place.name.is_empty() => format!("Search in {}", place.schema),
            Some(place) => format!("Search in {place}"),
            None => "Search in tables".to_owned(),
        };
        v_flex()
            .flex_shrink_0()
            .gap(size(12.))
            .child(div().page_title().truncate().child(title))
            .child(
                h_flex()
                    .gap(size(8.))
                    .child(
                        div().flex_1().min_w_0().child(
                            ui::search_field(&self.text, cx)
                                .h(size(42.))
                                .rounded(size(14.))
                                .aria_label("Value"),
                        ),
                    )
                    .child(run.h(size(42.)).px(size(22.)).rounded(px(100.))),
            )
            .child(
                h_flex()
                    .gap(size(14.))
                    .child(kinds)
                    .child(types)
                    .child(
                        ui::checkbox("case", "Case sensitive")
                            .checked(self.case_sensitive)
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.case_sensitive = *on;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_right()
                            .body()
                            .text_color(cx.look().quiet)
                            .child(status),
                    ),
            )
    }
}

impl Focusable for SearchView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SearchView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.connection.is_none() && self.reading.is_none() && self.error.is_none() {
            self.read_tables(cx);
        }
        let status: SharedString = match self.job.is_some() {
            true => format!("{} so far", ui::count(self.hits.len(), "row", "rows")).into(),
            false => self.summary.clone(),
        };
        let is_new = status.is_empty();
        let error = self.error.clone().map(|error| {
            let again =
                ui::plain_button("again", "Try again").on_click(cx.listener(|this, _, _, cx| {
                    this.error = None;
                    cx.notify();
                }));
            ui::banner_with(error, true, again, cx)
        });
        let results = match self.hits.is_empty() {
            false => self.results(cx).into_any_element(),
            true if is_new => ui::empty(
                Scene::Peek,
                "Where is it?",
                "One table after another is read, the small ones first, without taking locks that \
                 others would notice. Large tables that take too long are given up on.",
            )
            .into_any_element(),
            true if self.job.is_some() => h_flex()
                .size_full()
                .justify_center()
                .child(Spinner::new())
                .into_any_element(),
            true => ui::empty(
                Scene::Dive,
                "Nothing found",
                "No row of these tables has it. Look at the left for tables that were left out.",
            )
            .into_any_element(),
        };
        v_flex()
            .size_full()
            .pt(size(18.))
            .children(error)
            .child(
                div()
                    .flex_shrink_0()
                    .px(size(24.))
                    .pb(size(14.))
                    .child(self.form(status, cx)),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .px(size(24.))
                    .pb(size(12.))
                    .gap(size(18.))
                    .child(self.tables(cx))
                    .child(div().flex_1().min_w_0().h_full().child(results)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Duration, Line, MatchKind, ObjectName, SearchHit, SearchType, ValueSearch, group, hsla,
        mark_style, marks, ui,
    };

    fn hit(table: &str, key: &str, matches: &[(&str, &str)]) -> SearchHit {
        let own = |(name, value): &(&str, &str)| ((*name).to_owned(), (*value).to_owned());
        SearchHit {
            table: ObjectName::new("s", table),
            key: vec![("id".into(), key.into())],
            key_types: vec!["int".into()],
            any: None,
            matches: matches.iter().map(own).collect(),
        }
    }

    #[test]
    fn hits_stand_below_their_table() {
        let hits = [
            hit("a", "1", &[("x", "lena")]),
            hit("a", "2", &[("y", "lena"), ("x", "lena")]),
            hit("b", "1", &[("z", "lena")]),
        ];
        let (groups, lines) = group(&hits);
        assert_eq!(groups[0].columns, ["x", "y"]);
        assert_eq!(groups[0].hits, [0, 1]);
        let expected = [
            Line::Title(0),
            Line::Names(0),
            Line::Hit(0, 0),
            Line::Hit(0, 1),
            Line::Gap,
            Line::Title(1),
            Line::Names(1),
            Line::Hit(1, 2),
        ];
        assert_eq!(lines, expected);
    }

    #[test]
    fn marks_can_be_read_on_any_color() {
        for ix in 0..360 {
            for light in 0..=20 {
                let color = hsla(ix as f32 / 360., 0.6, light as f32 / 20., 1.);
                let style = mark_style(color);
                let contrast = ui::contrast(style.color.unwrap(), color);
                assert!(contrast >= 4.5, "{color:?}: {contrast}");
            }
        }
    }

    #[test]
    fn marks_what_was_looked_for() {
        let mut search = ValueSearch {
            text: "é.".into(),
            kind: MatchKind::Contains,
            case_sensitive: false,
            types: SearchType::ALL.to_vec(),
            rows_per_table: 1,
            time_per_table: Duration::from_secs(1),
        };
        assert_eq!(marks("aÉ. é.", &search), [1..4, 5..8]);
        search.kind = MatchKind::StartsWith;
        assert!(marks("aé.", &search).is_empty());
        search.case_sensitive = true;
        assert!(marks("É.", &search).is_empty());
        search.kind = MatchKind::Pattern;
        assert!(marks("é.", &search).is_empty());
    }
}
