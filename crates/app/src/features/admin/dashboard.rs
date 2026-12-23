use std::{collections::VecDeque, time::Duration};

use gpui_kit::{
    component::{
        ActiveTheme as _, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    prelude::*,
    *,
};
use jiff::{Timestamp, tz::TimeZone};
use otterbase_core::{
    admin::{Overview, Rates, Sample, Scope},
    chart::{Axis, Chart, ChartKind, Look, Series, Unit},
};

use super::{actions::age, poll::Poll, server::Server, view::interval};
use crate::ui::{self, ChartView};

/// Samples kept, which is ten minutes at two seconds.
const KEPT: usize = 300;

/// Sizes are expensive to find out and change slowly.
const SLOW: Duration = Duration::from_secs(60);

/// A moment, and what happened since the one before.
struct Moment {
    /// By the clock of this computer's time zone.
    at: f64,
    sample: Sample,
    rates: Option<Rates>,
}

type Value = fn(&Moment) -> Option<f64>;

struct Panel {
    title: &'static str,
    /// What it means, for those who don't know.
    hint: &'static str,
    kind: ChartKind,
    unit: Unit,
    range: Option<(f64, f64)>,
    lines: &'static [(&'static str, Value)],
    /// Only counted for all databases together.
    is_global: bool,
}

const PANELS: [Panel; 9] = [
    Panel {
        title: "Connections",
        hint: "Clients that are connected, by what they do",
        kind: ChartKind::Area,
        unit: Unit::Plain,
        range: None,
        lines: &[
            ("active", |m| Some(m.sample.active as f64)),
            ("idle", |m| Some(m.sample.idle as f64)),
            ("idle in transaction", |m| {
                Some(m.sample.idle_in_transaction as f64)
            }),
        ],
        is_global: false,
    },
    Panel {
        title: "Transactions per second",
        hint: "Transactions that were committed or rolled back",
        kind: ChartKind::Line,
        unit: Unit::Plain,
        range: None,
        lines: &[
            ("committed", |m| Some(m.rates.as_ref()?.commits)),
            ("rolled back", |m| Some(m.rates.as_ref()?.rollbacks)),
        ],
        is_global: false,
    },
    Panel {
        title: "Cache hits",
        hint: "Blocks that PostgreSQL found in its own memory. Others came from the system's \
               cache or the disk",
        kind: ChartKind::Line,
        unit: Unit::Percent,
        range: Some((0., 100.)),
        lines: &[("cache hits", |m| m.rates.as_ref()?.cache_hits())],
        is_global: false,
    },
    Panel {
        title: "Rows read per second",
        hint: "Rows that scans went through, and rows that were found by an index",
        kind: ChartKind::Line,
        unit: Unit::Plain,
        range: None,
        lines: &[
            ("scanned", |m| Some(m.rates.as_ref()?.rows_returned)),
            ("fetched", |m| Some(m.rates.as_ref()?.rows_fetched)),
        ],
        is_global: false,
    },
    Panel {
        title: "Rows changed per second",
        hint: "Rows that were inserted, updated, or deleted",
        kind: ChartKind::Line,
        unit: Unit::Plain,
        range: None,
        lines: &[
            ("inserted", |m| Some(m.rates.as_ref()?.rows_inserted)),
            ("updated", |m| Some(m.rates.as_ref()?.rows_updated)),
            ("deleted", |m| Some(m.rates.as_ref()?.rows_deleted)),
        ],
        is_global: false,
    },
    Panel {
        title: "Blocks per second",
        hint: "Blocks of 8 kB that weren't in the cache, and those written back",
        kind: ChartKind::Line,
        unit: Unit::Plain,
        range: None,
        lines: &[
            ("read", |m| Some(m.rates.as_ref()?.blocks_read)),
            ("written", |m| m.rates.as_ref()?.blocks_written),
        ],
        is_global: false,
    },
    Panel {
        title: "Locks",
        hint: "Locks that sessions have, and those they wait for",
        kind: ChartKind::Line,
        unit: Unit::Plain,
        range: None,
        lines: &[
            ("held", |m| Some(m.sample.locks_held as f64)),
            ("waited for", |m| Some(m.sample.locks_waiting as f64)),
        ],
        is_global: false,
    },
    Panel {
        title: "Temporary files",
        hint: "What sorts and hashes wrote to the disk because it didn't fit into work_mem. \
               Counted when a statement ends",
        kind: ChartKind::Line,
        unit: Unit::BytesPerSecond,
        range: None,
        lines: &[("written", |m| Some(m.rates.as_ref()?.temp_bytes))],
        is_global: false,
    },
    Panel {
        title: "Write-ahead log",
        hint: "The log of all changes, which replicas and backups read",
        kind: ChartKind::Line,
        unit: Unit::BytesPerSecond,
        range: None,
        lines: &[("written", |m| m.rates.as_ref()?.wal_bytes)],
        is_global: true,
    },
];

pub struct Dashboard {
    server: Entity<Server>,
    scope: Scope,
    live: Poll,
    slow: Poll,
    moments: VecDeque<Moment>,
    overview: Option<Overview>,
    charts: Vec<Entity<ChartView>>,
}

impl Dashboard {
    pub fn new(server: Entity<Server>, cx: &mut Context<Self>) -> Self {
        let look = Look {
            legend: true,
            names: false,
            is_small: true,
        };
        Self {
            server,
            scope: Scope::Server,
            live: Poll::default(),
            slow: Poll::default(),
            moments: VecDeque::new(),
            overview: None,
            charts: PANELS
                .iter()
                .map(|_| cx.new(|_| ChartView::new(look)))
                .collect(),
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.live.restart();
        self.slow.restart();
        cx.notify();
    }

    #[cfg(test)]
    pub fn moments(&self) -> usize {
        self.moments.len()
    }

    fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        self.scope = scope;
        self.moments.clear();
        self.refresh(cx);
    }

    fn got(&mut self, (scope, sample): (Scope, Sample), cx: &mut Context<Self>) {
        // Asked before the user switched.
        if scope != self.scope {
            return;
        }
        let last = self.moments.back();
        let rates = last.and_then(|last| Rates::between(&last.sample, &sample));
        let zone = TimeZone::system();
        let now = Timestamp::from_second(sample.at as i64).unwrap_or(Timestamp::UNIX_EPOCH);
        let offset = f64::from(zone.to_offset(now).seconds());
        // After a break, the average since then would look like a slope.
        let pause = interval(cx).map_or(f64::INFINITY, |every| every.as_secs_f64() * 4. + 2.);
        let had_break = last.is_some_and(|last| sample.at + offset - last.at > pause);
        self.moments.push_back(Moment {
            at: sample.at + offset,
            sample,
            rates: rates.filter(|_| !had_break),
        });
        if self.moments.len() > KEPT {
            self.moments.pop_front();
        }
        for (panel, view) in PANELS.iter().zip(&self.charts) {
            let chart = chart(panel, &self.moments);
            view.update(cx, |view, cx| view.set(chart, cx));
        }
    }

    fn tiles(&self, cx: &App) -> impl IntoElement + use<> {
        let last = self.moments.back();
        let rates = last.and_then(|last| last.rates.as_ref());
        let overview = self.overview.as_ref();
        let used = last.map(|last| {
            let sample = &last.sample;
            let used = sample.active + sample.idle + sample.idle_in_transaction;
            (used, sample.max_connections)
        });
        let size = overview.map(|overview| {
            let known = overview
                .databases
                .iter()
                .filter_map(|database| database.bytes);
            known.sum::<f64>()
        });
        let unknown = || "–".to_owned();
        let tiles = [
            (
                "Connections",
                used.map_or_else(unknown, |(used, _)| ui::grouped(used as usize)),
                used.map_or_else(String::new, |(_, most)| format!("of {most}")),
                used.is_some_and(|(used, most)| used as f64 >= most as f64 * 0.8),
            ),
            (
                "Transactions",
                rates.map_or_else(unknown, |rates| {
                    Unit::Plain.exact((rates.commits + rates.rollbacks).round())
                }),
                "per second".to_owned(),
                false,
            ),
            (
                "Cache hits",
                rates
                    .and_then(Rates::cache_hits)
                    .map_or_else(unknown, |share| Unit::Percent.exact(share)),
                String::new(),
                false,
            ),
            (
                "Waiting for a lock",
                last.map_or_else(unknown, |last| last.sample.waiting.to_string()),
                last.map_or("", |last| match last.sample.waiting {
                    1 => "session",
                    _ => "sessions",
                })
                .to_owned(),
                last.is_some_and(|last| last.sample.waiting > 0),
            ),
            (
                "All databases",
                size.map_or_else(unknown, |bytes| Unit::Bytes.exact(bytes)),
                String::new(),
                false,
            ),
            (
                "Version",
                overview.map_or_else(unknown, |overview| {
                    let words = overview.version.split_whitespace();
                    words.take(1).collect()
                }),
                match overview {
                    Some(overview) if overview.is_standby => "standby".into(),
                    _ => String::new(),
                },
                false,
            ),
            (
                "Running for",
                overview.map_or_else(unknown, |overview| age(overview.uptime)),
                String::new(),
                false,
            ),
        ];
        let theme = cx.theme();
        h_flex()
            .gap_3()
            .children(tiles.map(|(name, value, more, is_bad)| {
                v_flex()
                    .flex_1()
                    .min_w(px(110.))
                    .p_3()
                    .gap_0p5()
                    .rounded(theme.radius_lg)
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_xs()
                            .truncate()
                            .text_color(theme.muted_foreground)
                            .child(name),
                    )
                    .child(
                        h_flex()
                            .items_baseline()
                            .gap_1p5()
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xl()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .when(is_bad, |this| this.text_color(theme.danger))
                                    .child(value),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(more),
                            ),
                    )
            }))
    }

    fn card(title: &'static str, cx: &App) -> Div {
        let theme = cx.theme();
        v_flex()
            .p_3()
            .gap_2()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
    }

    fn panels(&self, columns: usize, cx: &App) -> Vec<AnyElement> {
        let shown: Vec<_> = PANELS
            .iter()
            .zip(&self.charts)
            .enumerate()
            .filter(|(_, (panel, _))| !panel.is_global || self.scope == Scope::Server)
            .collect();
        let rows = shown.chunks(columns).map(|row| {
            let missing = columns - row.len();
            h_flex()
                .gap_3()
                .items_stretch()
                .children(row.iter().map(|(ix, (panel, view))| {
                    let hint = SharedString::from(panel.hint);
                    let is_waiting = view.read(cx).chart().is_empty();
                    div()
                        .id(("panel", *ix))
                        .flex_1()
                        .min_w_0()
                        .child(
                            Self::card(panel.title, cx).child(
                                div()
                                    .h(px(170.))
                                    .when(is_waiting, |this| {
                                        this.child(
                                            div()
                                                .pt_8()
                                                .text_center()
                                                .text_sm()
                                                .text_color(cx.theme().muted_foreground)
                                                .child("Waiting for numbers…"),
                                        )
                                    })
                                    .when(!is_waiting, |this| this.child((*view).clone())),
                            ),
                        )
                        .tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(hint.clone())
                                .build(window, cx)
                        })
                }))
                .children((0..missing).map(|_| div().flex_1()))
                .into_any_element()
        });
        rows.collect()
    }

    fn sizes(&self, overview: &Overview, cx: &App) -> Div {
        const SHOWN: usize = 12;
        let theme = cx.theme();
        let most = overview
            .databases
            .iter()
            .filter_map(|database| database.bytes);
        let most = most.fold(1., f64::max);
        let rows = overview.databases.iter().take(SHOWN).map(|database| {
            let share = database.bytes.map_or(0., |bytes| bytes / most) as f32;
            h_flex()
                .gap_3()
                .text_sm()
                .child(div().w(px(180.)).truncate().child(database.name.clone()))
                .child(
                    div().flex_1().h(px(10.)).child(
                        div()
                            .h_full()
                            .min_w(px(2.))
                            .w(relative(share))
                            .rounded_r(px(4.))
                            .bg(ui::series_color(0, cx)),
                    ),
                )
                .child(
                    div()
                        .w(px(80.))
                        .text_right()
                        .text_color(theme.muted_foreground)
                        .child(match database.bytes {
                            Some(bytes) => Unit::Bytes.exact(bytes),
                            None => "hidden".into(),
                        }),
                )
        });
        let more = overview.databases.len().saturating_sub(SHOWN);
        Self::card("Database sizes", cx)
            .children(rows)
            .when(more > 0, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!(
                            "and {}",
                            ui::count(more, "smaller one", "smaller ones")
                        )),
                )
            })
    }

    fn replication(&self, overview: &Overview, cx: &App) -> Div {
        let theme = cx.theme();
        let delay = self
            .moments
            .back()
            .and_then(|last| last.sample.standby_delay);
        let line = |name: String, about: String, state: String, is_bad: bool| {
            h_flex()
                .gap_3()
                .text_sm()
                .child(div().w(px(180.)).truncate().child(name))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.muted_foreground)
                        .child(about),
                )
                .child(
                    div()
                        .when(is_bad, |this| this.text_color(theme.warning))
                        .child(state),
                )
        };
        let replicas = overview.replicas.iter().map(|replica| {
            let behind = match (replica.behind_bytes, replica.behind_seconds) {
                (Some(bytes), _) if bytes <= 0. => "up to date".to_owned(),
                (Some(bytes), Some(seconds)) => {
                    format!("{} behind, {}", Unit::Bytes.exact(bytes), age(seconds))
                }
                (Some(bytes), None) => format!("{} behind", Unit::Bytes.exact(bytes)),
                (None, _) => String::new(),
            };
            let name = match replica.name.as_str() {
                "" => replica.client.clone(),
                name => name.to_owned(),
            };
            let about = format!("replica · {} · {}", replica.state, replica.sync);
            let is_bad = replica.behind_bytes.is_some_and(|bytes| bytes > 64e6);
            line(name, about, behind, is_bad)
        });
        let slots = overview.slots.iter().map(|slot| {
            let kept = slot.kept_bytes.map(|bytes| Unit::Bytes.exact(bytes));
            let kept = kept.map_or_else(String::new, |kept| format!("keeps {kept}"));
            let about = match slot.active {
                true => "slot · in use",
                false => "slot · nobody reads it, so its log piles up",
            };
            line(slot.name.clone(), about.into(), kept, !slot.active)
        });
        let is_alone = overview.replicas.is_empty() && overview.slots.is_empty();
        Self::card("Replication", cx)
            .children(overview.is_standby.then(|| {
                let state = delay.map_or("up to date".into(), |delay| {
                    format!("last change {} ago", age(delay))
                });
                line(
                    "This server".into(),
                    "follows another one".into(),
                    state,
                    false,
                )
            }))
            .children(replicas)
            .children(slots)
            .when(is_alone && !overview.is_standby, |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child("No replicas and no replication slots."),
                )
            })
    }
}

fn chart(panel: &Panel, moments: &VecDeque<Moment>) -> Chart {
    let line = |(ix, (name, value)): (usize, &(&'static str, Value))| {
        let points: Vec<_> = moments.iter().map(|m| (m.at, value(m))).collect();
        // Not counted by this server, or for one database alone.
        let is_known = points.iter().any(|(_, value)| value.is_some());
        is_known.then(|| Series {
            name: (*name).to_owned(),
            color: ix,
            points,
        })
    };
    Chart {
        kind: panel.kind,
        axis: Axis::Time,
        series: panel.lines.iter().enumerate().filter_map(line).collect(),
        stacked: panel.kind == ChartKind::Area,
        unit: panel.unit,
        range: panel.range,
        from_zero: true,
        ..Chart::default()
    }
}

impl Render for Dashboard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let server = self.server.clone();
        let (every, scope) = (interval(cx), self.scope);
        self.live.look(
            &server,
            every,
            |this: &mut Self| &mut this.live,
            async move |link| {
                let sample = link.admin.sample(&link.session, scope).await?;
                Ok((scope, sample))
            },
            Self::got,
            cx,
        );
        self.slow.look(
            &server,
            every.map(|every| every.max(SLOW)),
            |this: &mut Self| &mut this.slow,
            async |link| link.admin.overview(&link.session).await,
            |this, overview, _| this.overview = Some(overview),
            cx,
        );
        let error = self.live.error.clone().or(self.slow.error.clone());
        let hidden = self
            .overview
            .as_ref()
            .and_then(|overview| overview.hidden.clone());
        let columns = match window.viewport_size().width {
            width if width < px(1000.) => 2,
            _ => 3,
        };
        let scopes = [
            ("server", "All databases", Scope::Server),
            ("database", "This database", Scope::Database),
        ];
        v_flex()
            .size_full()
            .children(error.map(|error| ui::banner(error, true, cx)))
            .children(hidden.map(|text| ui::banner(text, false, cx)))
            .child(
                v_flex()
                    .id("dashboard")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_3()
                    .gap_3()
                    .child(h_flex().flex_shrink_0().gap_1().children(scopes.map(
                        |(id, label, scope)| {
                            Button::new(id)
                                .label(label)
                                .small()
                                .ghost()
                                .selected(self.scope == scope)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_scope(scope, cx);
                                }))
                        },
                    )))
                    .child(self.tiles(cx))
                    .children(self.panels(columns, cx))
                    .children(self.overview.as_ref().map(|overview| {
                        h_flex()
                            .gap_3()
                            .items_start()
                            .child(self.sizes(overview, cx).flex_1().min_w_0())
                            .child(self.replication(overview, cx).flex_1().min_w_0())
                    })),
            )
    }
}
