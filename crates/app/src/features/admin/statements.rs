use std::rc::Rc;

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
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
    ui::{self, Record, RecordColumn, RecordTable, RecordTableExt as _, record_table, record_view},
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
        StatementOrder::MeanTime => "Average",
        StatementOrder::MaxTime => "Longest",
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
            RecordColumn::new("Total time", 100., |row: &Self| time(row.stats.total_time))
                .number(|row| Some(row.stats.total_time)),
            RecordColumn::new("Share", 120., |row: &Self| {
                format!("{:.1}%", row.share * 100.)
            })
            .number(|row| Some(row.share))
            .draw(|row, cx| {
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        div().flex_1().h(px(6.)).child(
                            div()
                                .h_full()
                                .w(relative(row.share.clamp(0., 1.) as f32))
                                .rounded_r(px(3.))
                                .bg(ui::series_color(0, cx)),
                        ),
                    )
                    .child(format!("{:.1}%", row.share * 100.))
                    .into_any_element()
            }),
            RecordColumn::new("Calls", 80., |row: &Self| whole(row.stats.calls))
                .number(|row| Some(row.stats.calls)),
            RecordColumn::new("Average", 90., |row: &Self| time(row.stats.mean_time))
                .number(|row| Some(row.stats.mean_time)),
            RecordColumn::new("Statement", 440., |row: &Self| {
                row.stats.sql.clone().unwrap_or_else(|| "hidden".into())
            })
            .code(),
            RecordColumn::new("Longest", 90., |row: &Self| time(row.stats.max_time))
                .number(|row| Some(row.stats.max_time)),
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
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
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
        let menu = move |row: &Row,
                         menu: gpui_kit::component::menu::PopupMenu,
                         _: &mut Window,
                         cx: &mut App| {
            let Some(sql) = row.stats.sql.clone() else {
                return menu;
            };
            let (opened, copied) = (sql.clone(), sql);
            let explained = to_explain(&row.stats, &asked.read(cx).terms());
            let has_example = explained.is_some();
            let (explained, database) = (explained.unwrap_or_default(), row.stats.database.clone());
            menu.item(
                PopupMenuItem::new("Open in editor").on_click(move |_, window, cx| {
                    query::open(&opened, Some(id), window, cx);
                }),
            )
            .item(
                PopupMenuItem::new("Explain")
                    .disabled(!has_example)
                    .on_click(move |_, window, cx| {
                        let (sql, database) = (explained.clone(), database.clone());
                        explain::open_generic(id, database, sql, window, cx);
                    }),
            )
            .item(PopupMenuItem::new("Copy").on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
            }))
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
            return h_flex();
        };
        let order = self.order;
        let orders = self.server.read(cx).terms().statement_orders;
        let this = cx.weak_entity();
        let schema = schema.clone();
        let scopes = [
            ("here", "This database", true),
            ("all", "All databases", false),
        ];
        h_flex()
            .flex_shrink_0()
            .p_2()
            .gap_2()
            .child(
                div().w(px(280.)).child(
                    Input::new(&self.search)
                        .small()
                        .cleanable(true)
                        .aria_label("Filter statements"),
                ),
            )
            .children(scopes.map(|(id, label, only)| {
                Button::new(id)
                    .label(label)
                    .small()
                    .ghost()
                    .selected(self.this_database == only)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.this_database = only;
                        this.refresh(cx);
                    }))
            }))
            .child(
                Button::new("order")
                    .label(format!(
                        "Top {LIMIT} by {}",
                        order_name(order).to_lowercase()
                    ))
                    .small()
                    .ghost()
                    .dropdown_caret(true)
                    .tooltip("Which statements the server picks")
                    .dropdown_menu(move |mut menu, _, _| {
                        for &other in orders {
                            let this = this.clone();
                            menu = menu.item(
                                PopupMenuItem::new(order_name(other))
                                    .checked(other == order)
                                    .on_click(move |_, _, cx| {
                                        let _ =
                                            this.update(cx, |this, cx| this.set_order(other, cx));
                                    }),
                            );
                        }
                        menu
                    }),
            )
            .child(div().flex_1())
            .children(since.clone().map(|since| {
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("since {since}"))
            }))
            .when(*can_reset, |this| {
                this.child(
                    Button::new("reset")
                        .label("Reset…")
                        .small()
                        .outline()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.reset(schema.clone(), window, cx);
                        })),
                )
            })
    }

    fn details(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let stats = self.table.selected(cx)?.stats.clone();
        let sql = stats.sql.clone()?;
        let theme = cx.theme();
        let id = self.server.read(cx).id;
        let usual = match stats.deviation {
            Some(deviation) => format!("usually ±{} around", time(deviation)),
            None => "on average".to_owned(),
        };
        let mut facts = format!(
            "{} · {} to {}, {usual} {}",
            ui::count(stats.calls as usize, "call", "calls"),
            time(stats.min_time),
            time(stats.max_time),
            time(stats.mean_time),
        );
        if stats.io_time > 0. {
            facts.push_str(&format!(" · {} spent on the disk", time(stats.io_time)));
        }
        let explained = to_explain(&stats, &self.server.read(cx).terms());
        // Not with the values, which can be personal.
        let opened = sql.clone();
        let has_example = explained.is_some();
        let (explained, database) = (explained.unwrap_or_default(), stats.database.clone());
        Some(
            v_flex()
                .flex_shrink_0()
                .p_2()
                .gap_2()
                .border_t_1()
                .border_color(theme.border)
                .child(
                    h_flex()
                        .gap_2()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(facts)
                        .child(div().flex_1())
                        .child(
                            Button::new("explain")
                                .icon(IconName::Workflow)
                                .label("Explain")
                                .small()
                                .outline()
                                .disabled(!has_example)
                                .when(!has_example, |this| {
                                    this.tooltip(
                                        "The server keeps no values, and without them it has no \
                                         plan. Open the statement in the editor and fill them in.",
                                    )
                                })
                                .on_click(move |_, window, cx| {
                                    let (sql, database) = (explained.clone(), database.clone());
                                    explain::open_generic(id, database, sql, window, cx);
                                }),
                        )
                        .child(
                            Button::new("open")
                                .icon(IconName::SquarePen)
                                .label("Open in editor")
                                .small()
                                .outline()
                                .on_click(move |_, window, cx| {
                                    query::open(&opened, Some(id), window, cx);
                                }),
                        )
                        .child(ui::copy_button("copy", sql.clone())),
                )
                .child(ui::code_block(sql.into(), cx)),
        )
    }

    /// How to turn it on, exactly for this server.
    fn guide(&self, turn_on: &TurnOn, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let id = self.server.read(cx).id;
        let steps = turn_on.steps.iter().enumerate().map(|(ix, step)| {
            h_flex()
                .gap_3()
                .items_start()
                .child(
                    div()
                        .size_6()
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(theme.muted)
                        .text_sm()
                        .text_center()
                        .line_height(px(24.))
                        .child((ix + 1).to_string()),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1p5()
                        .child(step.text.clone())
                        .children(step.code.clone().map(|code| {
                            let opened = code.clone();
                            h_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(ui::code_block(code.clone().into(), cx)),
                                )
                                .child(ui::copy_button(("copy", ix), code))
                                .when(step.is_sql, |this| {
                                    this.child(
                                        Button::new(("open", ix))
                                            .icon(IconName::SquarePen)
                                            .xsmall()
                                            .ghost()
                                            .tooltip("Open in editor")
                                            .on_click(move |_, window, cx| {
                                                query::open(&opened, Some(id), window, cx);
                                            }),
                                    )
                                })
                        })),
                )
        });
        v_flex()
            .id("guide")
            .size_full()
            .overflow_y_scroll()
            .p_6()
            .items_center()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(720.))
                    .gap_4()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Turn on statement statistics"),
                    )
                    .child(
                        div()
                            .text_color(theme.muted_foreground)
                            .child(turn_on.why.clone()),
                    )
                    .children(steps)
                    .child(
                        h_flex().child(
                            Button::new("again")
                                .label("Look again")
                                .primary()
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
