use std::rc::Rc;

use gpui_kit::{
    assets::IconName,
    component::{
        h_flex,
        input::{InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
        table::TableEvent,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::admin::{
    StatementOrder, StatementStats, Statements, StatementsQuery, Terms, TurnOn,
};

use super::{
    actions::{Question, run},
    poll::Poll,
    server::Server,
};
use crate::{
    features::{explain, query},
    ui::{
        self, ActiveLook as _, Letters as _, Record, RecordColumn, RecordTable,
        RecordTableExt as _, menus::Entry, record_table, record_view, size,
    },
};

/// The server sorts, so these are the ones that matter.
const LIMIT: usize = 500;

/// A statement with its share of the time of all.
struct Row {
    stats: StatementStats,
    share: f64,
}

/// What the server remembers about the statements it ran.
pub struct StatementsView {
    server: Entity<Server>,
    poll: Poll,
    order: StatementOrder,
    this_database: bool,
    answer: Option<Rc<Statements>>,
    table: RecordTable<Row>,
    search: Entity<InputState>,
}

fn order_name(order: StatementOrder) -> &'static str {
    match order {
        StatementOrder::TotalTime => "Total time",
        StatementOrder::MeanTime => "Average time",
        StatementOrder::MaxTime => "Longest time",
        StatementOrder::Calls => "Calls",
        StatementOrder::Rows => "Rows",
        StatementOrder::BlocksRead => "Blocks read",
        StatementOrder::TempBlocks => "Temporary blocks",
        StatementOrder::RowsRead => "Rows read",
        StatementOrder::WithoutIndex => "Runs without an index",
        StatementOrder::DiskTables => "Temporary tables on the disk",
    }
}

/// The column that shows it.
fn order_column(order: StatementOrder) -> &'static str {
    match order {
        StatementOrder::TotalTime => "Total time",
        StatementOrder::MeanTime => "Average time",
        StatementOrder::MaxTime => "Longest time",
        StatementOrder::Calls => "Calls",
        StatementOrder::Rows => "Rows",
        StatementOrder::BlocksRead => "Blocks read",
        StatementOrder::TempBlocks => "Temp. blocks",
        StatementOrder::RowsRead => "Rows read",
        StatementOrder::WithoutIndex => "Without index",
        StatementOrder::DiskTables => "Tables on disk",
    }
}

/// Those that not every server counts.
const COUNTED: [StatementOrder; 5] = [
    StatementOrder::BlocksRead,
    StatementOrder::TempBlocks,
    StatementOrder::RowsRead,
    StatementOrder::WithoutIndex,
    StatementOrder::DiskTables,
];

/// The statement to ask a plan for. `None` if the server needs values for that
/// and has none.
fn to_explain(stats: &StatementStats, terms: &Terms) -> Option<String> {
    let whole = stats.sql.clone();
    match terms.explains_without_values {
        true => whole,
        false => {
            let whole = whole.filter(|sql| !sql.contains('?'));
            stats.example.clone().or(whole)
        }
    }
}

fn time(milliseconds: f64) -> String {
    ui::duration(std::time::Duration::from_secs_f64(
        (milliseconds / 1000.).clamp(0., 1e12),
    ))
}

fn whole(number: f64) -> String {
    ui::grouped(number.max(0.) as usize)
}

impl Record for Row {
    fn key(&self) -> u64 {
        let stats = &self.stats;
        ui::record_key((&stats.id, &stats.user, &stats.database, &stats.sql))
    }

    fn columns() -> Vec<RecordColumn<Self>> {
        vec![
            RecordColumn::new("Share", 160., |row: &Self| {
                format!("{:.1}%", row.share * 100.)
            })
            .number(|row| Some(row.share))
            .draw(|row, cx| {
                let look = cx.look();
                let color = match row.share {
                    share if share >= 0.3 => look.danger,
                    share if share >= 0.15 => look.warning,
                    _ => look.accent,
                };
                h_flex()
                    .w_full()
                    .gap(size(8.))
                    .child(
                        div()
                            .flex_1()
                            .h(size(8.))
                            .rounded(size(4.))
                            .bg(look.field)
                            .child(
                                div()
                                    .h_full()
                                    .min_w(size(4.))
                                    .w(relative(row.share.clamp(0., 1.) as f32))
                                    .rounded(size(4.))
                                    .bg(color),
                            ),
                    )
                    .child(
                        div()
                            .w(size(44.))
                            .child(format!("{:.1}%", row.share * 100.)),
                    )
                    .into_any_element()
            }),
            RecordColumn::new("Statement", 428., |row: &Self| {
                row.stats.sql.clone().unwrap_or_else(|| "hidden".into())
            })
            .code(),
            RecordColumn::new("Calls", 80., |row: &Self| whole(row.stats.calls))
                .number(|row| Some(row.stats.calls)),
            RecordColumn::new("Average time", 110., |row: &Self| time(row.stats.mean_time))
                .number(|row| Some(row.stats.mean_time)),
            RecordColumn::new("Longest time", 110., |row: &Self| time(row.stats.max_time))
                .number(|row| Some(row.stats.max_time)),
            RecordColumn::new("Total time", 100., |row: &Self| time(row.stats.total_time))
                .number(|row| Some(row.stats.total_time)),
            RecordColumn::new("Rows", 90., |row: &Self| whole(row.stats.rows))
                .number(|row| Some(row.stats.rows)),
            RecordColumn::new("Cache hits", 90., |row: &Self| {
                hits(row).map_or_else(String::new, |share| format!("{share:.1}%"))
            })
            .number(hits),
            RecordColumn::new("Blocks read", 100., |row: &Self| {
                whole(row.stats.blocks_read)
            })
            .number(|row| Some(row.stats.blocks_read)),
            RecordColumn::new("Temp. blocks", 100., |row: &Self| {
                whole(row.stats.temp_blocks)
            })
            .number(|row| Some(row.stats.temp_blocks)),
            RecordColumn::new("Rows read", 100., |row: &Self| whole(row.stats.rows_read))
                .number(|row| Some(row.stats.rows_read)),
            RecordColumn::new("Without index", 110., |row: &Self| {
                whole(row.stats.without_index)
            })
            .number(|row| Some(row.stats.without_index)),
            RecordColumn::new("Tables on disk", 110., |row: &Self| {
                whole(row.stats.disk_tables)
            })
            .number(|row| Some(row.stats.disk_tables)),
            RecordColumn::new("Database", 100., |row: &Self| row.stats.database.clone()),
            RecordColumn::new("User", 100., |row: &Self| row.stats.user.clone()),
        ]
    }
}

fn hits(row: &Row) -> Option<f64> {
    let all = row.stats.blocks_hit + row.stats.blocks_read;
    (all > 0.).then(|| row.stats.blocks_hit / all * 100.)
}

impl StatementsView {
    pub fn new(server: Entity<Server>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter statements"));
        cx.subscribe(&search, |this, search, event, cx| {
            if matches!(event, InputEvent::Change) {
                let text = search.read(cx).value();
                this.table.set_text(&text, cx);
                cx.notify();
            }
        })
        .detach();
        let id = server.read(cx).id;
        let asked = server.clone();
        let menu = move |row: &Row, menu: PopupMenu, window: &mut Window, cx: &mut App| {
            let Some(sql) = row.stats.sql.clone() else {
                return menu;
            };
            let (opened, copied) = (sql.clone(), sql);
            let mut entries = vec![Entry::new("Open in editor", "", move |window, cx| {
                query::open(&opened, Some(id), window, cx);
            })];
            let database = row.stats.database.clone();
            entries.extend(to_explain(&row.stats, &asked.read(cx).terms()).map(|sql| {
                Entry::new("Explain", "", move |window, cx| {
                    explain::open_generic(id, database.clone(), sql.clone(), window, cx);
                })
            }));
            entries.push(Entry::new("Copy", "", move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
            }));
            ui::menus::fill(menu, entries, window, cx)
        };
        let table = record_table(menu, window, cx);
        table.set_message("No statements yet.", cx);
        table.sort_by(order_column(StatementOrder::TotalTime), cx);
        cx.subscribe(&table, |_, _, event, cx| {
            if matches!(event, TableEvent::SelectRow(_) | TableEvent::ClearSelection) {
                cx.notify();
            }
        })
        .detach();
        Self {
            server,
            poll: Poll::default(),
            order: StatementOrder::TotalTime,
            this_database: true,
            answer: None,
            table,
            search,
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.poll.restart();
        cx.notify();
    }

    fn got(&mut self, answer: Statements, cx: &mut Context<Self>) {
        if let Statements::Ready {
            statements,
            total_time,
            ..
        } = &answer
        {
            let rows = statements.iter().map(|stats| Row {
                share: stats.total_time / total_time.max(f64::MIN_POSITIVE),
                stats: stats.clone(),
            });
            let rows: Vec<_> = rows.collect();
            let orders = self.server.read(cx).terms().statement_orders;
            let mut hidden: Vec<_> = COUNTED
                .into_iter()
                .filter(|order| !orders.contains(order))
                .map(order_column)
                .collect();
            if !orders.contains(&StatementOrder::BlocksRead) {
                hidden.push("Cache hits");
            }
            if rows.iter().all(|row| row.stats.user.is_empty()) {
                hidden.push("User");
            }
            self.table.hide(&hidden, cx);
            self.table.set_rows(rows, cx);
        }
        self.answer = Some(Rc::new(answer));
    }

    fn set_order(&mut self, order: StatementOrder, cx: &mut Context<Self>) {
        self.order = order;
        self.table.sort_by(order_column(order), cx);
        self.refresh(cx);
    }

    fn reset(&mut self, schema: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(link) = self.server.read(cx).link().cloned() else {
            return;
        };
        let Some(sql) = link.admin.reset_statements(&schema) else {
            return;
        };
        let question = Question {
            title: "Forget these statistics?".into(),
            text: "The server starts to count from zero, for all databases and users. Other \
                   programs that read these numbers are affected as well."
                .into(),
            code: Some(sql.clone().into()),
            yes: "Reset",
        };
        let this = cx.weak_entity();
        let ask = move |_: &mut Window, cx: &mut App| {
            let this = this.clone();
            run(
                "Resetting failed",
                link.connection.clone(),
                vec![sql.clone()],
                cx,
                move |_, cx| {
                    let _ = this.update(cx, |this, cx| this.refresh(cx));
                },
            );
        };
        let id = self.server.read(cx).id;
        question.ask(id, ask, window, cx);
    }

    fn toolbar(&self, answer: &Statements, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let Statements::Ready {
            schema,
            since,
            can_reset,
            ..
        } = answer
        else {
            return ui::bar();
        };
        let order = self.order;
        let orders = self.server.read(cx).terms().statement_orders;
        let this = cx.weak_entity();
        let schema = schema.clone();
        let only = self.this_database;
        let scope = |only: bool| match only {
            true => "This database",
            false => "All databases",
        };
        let scoped = this.clone();
        ui::bar()
            .child(
                ui::select_button("statements-scope", scope(only), cx).dropdown_menu(
                    move |mut menu, _, _| {
                        for value in [true, false] {
                            let this = scoped.clone();
                            menu = menu.item(
                                PopupMenuItem::new(scope(value))
                                    .checked(value == only)
                                    .on_click(move |_, _, cx| {
                                        let _ = this.update(cx, |this, cx| {
                                            this.this_database = value;
                                            this.refresh(cx);
                                        });
                                    }),
                            );
                        }
                        menu
                    },
                ),
            )
            .child(
                ui::select_button(
                    "order",
                    format!("By {}", order_name(order).to_lowercase()),
                    cx,
                )
                .tooltip(format!("Which {LIMIT} statements the server picks"))
                .dropdown_menu(move |mut menu, _, _| {
                    for &other in orders {
                        let this = this.clone();
                        menu = menu.item(
                            PopupMenuItem::new(order_name(other))
                                .checked(other == order)
                                .on_click(move |_, _, cx| {
                                    let _ = this.update(cx, |this, cx| this.set_order(other, cx));
                                }),
                        );
                    }
                    menu
                }),
            )
            .child(
                div()
                    .w(size(240.))
                    .min_w(size(100.))
                    .child(ui::search_field(&self.search, cx).aria_label("Filter statements")),
            )
            .child(ui::gap())
            .children(since.clone().map(|since| {
                div()
                    .min_w_0()
                    .truncate()
                    .body()
                    .text_color(cx.look().quiet)
                    .child(format!("since {since}"))
            }))
            .when(*can_reset, |this| {
                this.child(ui::ghost_button("reset", "Reset…").on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.reset(schema.clone(), window, cx);
                    },
                )))
            })
    }

    fn details(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let row = self.table.selected(cx)?;
        let hits = hits(row);
        let stats = row.stats.clone();
        let sql = stats.sql.clone()?;
        let look = *cx.look();
        let id = self.server.read(cx).id;
        let fact = |name: &'static str, value: String| {
            h_flex()
                .gap(size(14.))
                .child(
                    div()
                        .w(size(100.))
                        .flex_shrink_0()
                        .text_color(look.quiet)
                        .child(name),
                )
                .child(div().min_w_0().truncate().child(value))
        };
        let average = match stats.deviation {
            Some(deviation) => format!("{} ± {}", time(stats.mean_time), time(deviation)),
            None => time(stats.mean_time),
        };
        let range = format!("{} to {}", time(stats.min_time), time(stats.max_time));
        let per_call = stats.rows / stats.calls.max(1.);
        let facts = [
            Some(fact("Calls", whole(stats.calls))),
            Some(fact("Average", average)),
            Some(fact("Range", range)),
            Some(fact(
                "Rows",
                format!("{} per call", whole(per_call.round())),
            )),
            hits.map(|share| fact("Cache hits", format!("{share:.1}%"))),
            (stats.io_time > 0.).then(|| fact("On the disk", time(stats.io_time))),
            (!stats.user.is_empty()).then(|| fact("User", stats.user.clone())),
        ];
        let explained = to_explain(&stats, &self.server.read(cx).terms());
        // Not with the values, which can be personal.
        let opened = sql.clone();
        let has_example = explained.is_some();
        let database = stats.database.clone();
        Some(
            ui::card(cx)
                .flex_shrink_0()
                .m(size(12.))
                .flex_row()
                .items_start()
                .gap(size(20.))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(ui::code_block(sql.clone().into(), cx)),
                )
                .child(
                    v_flex()
                        .w(size(360.))
                        .flex_shrink_0()
                        .gap(size(5.))
                        .body()
                        .children(facts.into_iter().flatten())
                        .when(!has_example, |this| {
                            this.child(div().small_text().text_color(look.quiet).child(
                                "The server keeps no values, and without them it has no plan. \
                                 Open the statement in the editor and fill them in.",
                            ))
                        })
                        .child(
                            h_flex()
                                .mt(size(8.))
                                .gap(size(8.))
                                .children(explained.map(|sql| {
                                    ui::primary_button("explain", "Explain")
                                        .icon(IconName::Workflow)
                                        .on_click(move |_, window, cx| {
                                            let (sql, database) = (sql.clone(), database.clone());
                                            explain::open_generic(id, database, sql, window, cx);
                                        })
                                }))
                                .child(
                                    ui::plain_button("open", "Open in editor")
                                        .icon(IconName::SquarePen)
                                        .on_click(move |_, window, cx| {
                                            query::open(&opened, Some(id), window, cx);
                                        }),
                                )
                                .child(ui::copy_button("copy", sql)),
                        ),
                ),
        )
    }

    /// How to turn it on, exactly for this server.
    fn guide(&self, turn_on: &TurnOn, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let look = *cx.look();
        let id = self.server.read(cx).id;
        let steps = turn_on.steps.iter().enumerate().map(|(ix, step)| {
            h_flex()
                .gap(size(12.))
                .items_start()
                .child(
                    div()
                        .size(size(24.))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(look.raised)
                        .body()
                        .text_center()
                        .line_height(size(24.))
                        .child((ix + 1).to_string()),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(size(6.))
                        .child(step.text.clone())
                        .children(step.code.clone().map(|code| {
                            let opened = code.clone();
                            h_flex()
                                .gap(size(4.))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(ui::code_block(code.clone().into(), cx)),
                                )
                                .child(ui::copy_button(("copy", ix), code))
                                .when(step.is_sql, |this| {
                                    this.child(
                                        ui::icon_button(
                                            ("open", ix),
                                            IconName::SquarePen,
                                            "Open in editor",
                                            cx,
                                        )
                                        .on_click(
                                            move |_, window, cx| {
                                                query::open(&opened, Some(id), window, cx);
                                            },
                                        ),
                                    )
                                })
                        })),
                )
        });
        v_flex()
            .id("guide")
            .size_full()
            .overflow_y_scroll()
            .p(size(24.))
            .items_center()
            .child(
                v_flex()
                    .w_full()
                    .max_w(size(720.))
                    .body()
                    .gap(size(16.))
                    .child(div().page_title().child("Turn on statement statistics"))
                    .child(div().text_color(look.quiet).child(turn_on.why.clone()))
                    .children(steps)
                    .child(
                        h_flex().child(
                            ui::primary_button("again", "Check again")
                                .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                        ),
                    ),
            )
    }
}

impl Render for StatementsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let server = self.server.clone();
        let query = StatementsQuery {
            order: self.order,
            limit: LIMIT,
            this_database: self.this_database,
        };
        self.poll.look(
            &server,
            None,
            |this: &mut Self| &mut this.poll,
            async move |link| link.admin.statements(&link.session, &query).await,
            Self::got,
            cx,
        );
        let answer = self.answer.clone();
        let view = v_flex().size_full().children(
            self.poll
                .error
                .clone()
                .map(|error| ui::banner(error, true, cx)),
        );
        match answer.as_deref() {
            None => view,
            Some(Statements::Off(turn_on)) => view.child(self.guide(turn_on, cx)),
            Some(answer @ Statements::Ready { hidden, .. }) => view
                .children(hidden.clone().map(|text| ui::banner(text, false, cx)))
                .child(self.toolbar(answer, cx))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(record_view(&self.table, "Slowest queries")),
                )
                .children(self.details(cx)),
        }
    }
}
