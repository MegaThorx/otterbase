use std::{collections::HashSet, ops::Range, time::Duration};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
        spinner::Spinner,
        table::TableEvent,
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
    ui::{self, Record, RecordColumn, RecordTable, RecordTableExt as _, record_table, record_view},
};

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
    list: RecordTable<SearchHit>,
    job: Option<u64>,
    /// How the last search went.
    summary: SharedString,
    error: Option<SharedString>,
    reading: Option<Task<()>>,
    focus: FocusHandle,
}

impl Record for SearchHit {
    fn key(&self) -> u64 {
        ui::record_key((&self.table.schema, &self.table.name, &self.key))
    }

    fn columns() -> Vec<RecordColumn<Self>> {
        vec![
            RecordColumn::new("Table", 180., |hit: &Self| hit.table.to_string()),
            RecordColumn::new("Columns", 130., |hit: &Self| {
                let names = hit.matches.iter().map(|(name, _)| name.as_str());
                names.collect::<Vec<_>>().join(", ")
            }),
            RecordColumn::new("Value", 340., |hit: &Self| {
                let values = hit.matches.iter().map(|(_, value)| value.as_str());
                values.collect::<Vec<_>>().join(" · ")
            })
            .code(),
            RecordColumn::new("Row", 220., |hit: &Self| {
                let key = hit.key.iter();
                let key = key.map(|(name, value)| format!("{} = {value}", name.replace('"', "")));
                key.collect::<Vec<_>>().join(", ")
            }),
        ]
    }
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
        let list = record_table(
            move |hit: &SearchHit, menu, _, _| hit_menu(id, hit, menu),
            window,
            cx,
        );
        cx.subscribe_in(&list, window, move |this, _, event, window, cx| {
            if matches!(event, TableEvent::DoubleClickedRow(_))
                && let Some(hit) = this.list.selected(cx)
            {
                open_row(id, &hit.clone(), window, cx);
            }
        })
        .detach();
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
            list,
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
    let connections = State::global(cx).connections.read(cx);
    let Some(open) = connections.connection(connection) else {
        return;
    };
    let filter = Filter {
        sql: hit.condition(open.dialect()),
        ..Filter::default()
    };
    table_data::open(connection, hit.table.clone(), filter, window, cx);
}

fn hit_menu(connection: Uuid, hit: &SearchHit, menu: PopupMenu) -> PopupMenu {
    let opened = hit.clone();
    let mut menu = menu.item(
        PopupMenuItem::new("Open row").on_click(move |_, window, cx| {
            open_row(connection, &opened, window, cx);
        }),
    );
    for (name, value) in &hit.matches {
        let value = value.clone();
        menu = menu.item(
            PopupMenuItem::new(format!("Copy {name}")).on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
            }),
        );
    }
    menu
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
        self.list.set_rows(Vec::new(), cx);
        self.summary = SharedString::default();
        let tables = self.tables.iter().cloned().enumerate();
        let tables = tables.filter(|(ix, _)| self.picked.contains(ix)).collect();
        self.job = Some(run::start(cx.weak_entity(), connection, search, tables, cx));
        cx.notify();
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
            self.list.set_rows(self.hits.clone(), cx);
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
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let is_picked = self.picked.contains(&ix);
        let fate = &self.fates[ix];
        let note = match fate {
            Fate::Waiting => div().text_color(muted).child(match table.rows {
                Some(rows) => format!("~{}", ui::grouped(rows as usize)),
                None => String::new(),
            }),
            Fate::Searching => div().child(Spinner::new().xsmall()),
            Fate::Skipped => div().text_color(muted).child("no such column"),
            Fate::Found(0) => div().text_color(muted).child("–"),
            Fate::Found(count) if *count >= ROWS_PER_TABLE => div()
                .font_weight(FontWeight::MEDIUM)
                .child(format!("first {count}")),
            Fate::Found(count) => div()
                .font_weight(FontWeight::MEDIUM)
                .child(ui::grouped(*count)),
            Fate::Failed(_) => div().child(
                Icon::new(IconName::TriangleAlert)
                    .xsmall()
                    .text_color(theme.warning),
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
                .h(px(26.))
                .px_2()
                .gap_2()
                .text_sm()
                .hover(|this| this.bg(theme.list_hover))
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
                .child(div().flex_shrink_0().text_xs().child(note))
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
            .w(px(300.))
            .h_full()
            .flex_shrink_0()
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .p_2()
                    .gap_2()
                    .child(
                        div().flex_1().child(
                            Input::new(&self.filter)
                                .small()
                                .cleanable(true)
                                .aria_label("Filter tables"),
                        ),
                    )
                    .child(
                        Button::new("all")
                            .label(if all { "None" } else { "All" })
                            .small()
                            .ghost()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                for ix in &this.shown {
                                    match all {
                                        true => this.picked.remove(ix),
                                        false => this.picked.insert(*ix),
                                    };
                                }
                                cx.notify();
                            })),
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
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!(
                        "{} of {}",
                        ui::grouped(self.picked.len()),
                        ui::count(self.tables.len(), "table", "tables")
                    )),
            )
    }

    fn form(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        let (kind, types) = (self.kind, self.types.clone());
        let types_label = match types.len() {
            count if count == SearchType::ALL.len() => "In all types".to_owned(),
            1 => format!("In {}", types[0].name().to_lowercase()),
            count => format!("In {count} types"),
        };
        let can_start = self.connection.is_some()
            && !self.text.read(cx).value().is_empty()
            && !self.picked.is_empty();
        let kinds = this.clone();
        h_flex()
            .flex_shrink_0()
            .p_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("kind")
                    .label(kind.name())
                    .outline()
                    .dropdown_caret(true)
                    .dropdown_menu(move |mut menu, _, _| {
                        for other in MatchKind::ALL {
                            let this = kinds.clone();
                            menu = menu.item(
                                PopupMenuItem::new(other.name())
                                    .checked(other == kind)
                                    .on_click(move |_, _, cx| {
                                        let _ = this.update(cx, |this, cx| {
                                            this.kind = other;
                                            cx.notify();
                                        });
                                    }),
                            );
                        }
                        menu
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .child(Input::new(&self.text).cleanable(true).aria_label("Value")),
            )
            .child(
                ui::checkbox("case", "Case sensitive")
                    .checked(self.case_sensitive)
                    .on_click(cx.listener(|this, on: &bool, _, cx| {
                        this.case_sensitive = *on;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("types")
                    .label(types_label)
                    .outline()
                    .dropdown_caret(true)
                    .dropdown_menu(move |mut menu, _, _| {
                        for other in SearchType::ALL {
                            let this = this.clone();
                            menu = menu.item(
                                PopupMenuItem::new(other.name())
                                    .checked(types.contains(&other))
                                    .on_click(move |_, _, cx| {
                                        let _ = this.update(cx, |this, cx| {
                                            match this.types.contains(&other) {
                                                // Without any there is nothing to do.
                                                true if this.types.len() == 1 => {}
                                                true => this.types.retain(|kind| *kind != other),
                                                false => this.types.push(other),
                                            }
                                            cx.notify();
                                        });
                                    }),
                            );
                        }
                        menu
                    }),
            )
            .child(match self.job.is_some() {
                true => Button::new("stop")
                    .label("Stop")
                    .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                false => Button::new("search")
                    .label("Search")
                    .primary()
                    .disabled(!can_start)
                    .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
            })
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
        let hint = "One table after another is read, the small ones first, without taking \
                    locks that others would notice. Large tables that take too long are given up \
                    on.";
        let status = match self.job.is_some() {
            true => format!("{} so far", ui::count(self.hits.len(), "row", "rows")).into(),
            false => self.summary.clone(),
        };
        let has_results = !status.is_empty();
        let muted = cx.theme().muted_foreground;
        let has_failed = self.error.is_some();
        v_flex()
            .size_full()
            .children(self.error.clone().map(|error| ui::banner(error, true, cx)))
            .when(has_failed, |this| {
                this.child(
                    h_flex()
                        .p_3()
                        .child(
                            Button::new("again")
                                .label("Try again")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.error = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(self.form(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .child(self.tables(cx))
                    .child(match has_results {
                        true => v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .child(record_view(&self.list, "Rows that were found")),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px_3()
                                    .py_1()
                                    .border_t_1()
                                    .border_color(cx.theme().border)
                                    .text_sm()
                                    .text_color(muted)
                                    .child(status),
                            ),
                        false => v_flex().flex_1().min_w_0().p_6().items_center().child(
                            div()
                                .max_w(px(460.))
                                .text_sm()
                                .text_center()
                                .text_color(muted)
                                .child(hint),
                        ),
                    }),
            )
    }
}
