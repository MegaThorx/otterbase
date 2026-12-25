use std::{collections::VecDeque, time::Duration};

use gpui_kit::{
    component::{
        h_flex,
        menu::{DropdownMenu as _, PopupMenuItem},
        v_flex,
    },
    prelude::*,
    *,
};
use jiff::{Timestamp, tz::TimeZone};
use otterbase_core::{
    admin::{Overview, Panel, PanelValue, Rates, Sample, Scope},
    chart::{Axis, Chart, ChartKind, Look, Series, Unit},
};

use super::{Section, actions::age, open, poll::Poll, server::Server, view::interval};
use crate::ui::{self, ActiveLook as _, ChartView, Letters as _, NoteKind, size};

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

pub struct Dashboard {
    server: Entity<Server>,
    scope: Scope,
    live: Poll,
    slow: Poll,
    moments: VecDeque<Moment>,
    overview: Option<Overview>,
    /// One for each panel, once we know which ones the server has.
    charts: Vec<Entity<ChartView>>,
}

impl Dashboard {
    pub fn new(server: Entity<Server>) -> Self {
        Self {
            server,
            scope: Scope::Server,
            live: Poll::default(),
            slow: Poll::default(),
            moments: VecDeque::new(),
            overview: None,
            charts: Vec::new(),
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

    /// Chooses between the whole server and the database of the connection,
    /// where the server can tell them apart.
    pub fn scope_button(&self, this: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        const SCOPES: [(&str, Scope); 2] = [
            ("All databases", Scope::Server),
            ("This database", Scope::Database),
        ];
        let terms = self.server.read(cx).terms();
        let chosen = SCOPES.iter().find(|(_, scope)| *scope == self.scope);
        let (scope, this) = (self.scope, this.clone());
        terms.has_database_scope.then(|| {
            ui::select_button("scope", chosen.map_or("", |(name, _)| *name), cx)
                .dropdown_menu(move |mut menu, _, _| {
                    for (name, value) in SCOPES {
                        let this = this.clone();
                        menu =
                            menu.item(PopupMenuItem::new(name).checked(value == scope).on_click(
                                move |_, _, cx| {
                                    this.update(cx, |this, cx| this.set_scope(value, cx));
                                },
                            ));
                    }
                    menu
                })
                .into_any_element()
        })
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
        let panels = self.server.read(cx).terms().panels;
        if self.charts.len() != panels.len() {
            let look = Look {
                legend: true,
                names: false,
                is_small: true,
            };
            let charts = panels.iter().map(|_| cx.new(|_| ChartView::new(look)));
            self.charts = charts.collect();
        }
        for (panel, view) in panels.iter().zip(&self.charts) {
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
        let stored = overview.map(|overview| {
            let known = overview
                .databases
                .iter()
                .filter_map(|database| database.bytes);
            known.sum::<f64>()
        });
        let (throughput, per_second) = self.server.read(cx).terms().throughput;
        let unknown = || "–".to_owned();
        // The version is in the status bar, too, but not that it is a copy.
        let copies = overview.and_then(|overview| match overview {
            overview if !overview.sources.is_empty() => Some("replica"),
            overview if overview.is_standby => Some("standby"),
            _ => None,
        });
        let tiles = [
            (
                "Connections",
                used.map_or_else(unknown, |(used, _)| ui::grouped(used as usize)),
                used.map_or_else(String::new, |(_, most)| format!("of {most}")),
                used.is_some_and(|(used, most)| used as f64 >= most as f64 * 0.8),
            ),
            (
                throughput,
                rates.map_or_else(unknown, |rates| {
                    Unit::Plain.exact(per_second(rates).round())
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
                stored.map_or_else(unknown, |bytes| Unit::Bytes.exact(bytes)),
                String::new(),
                false,
            ),
            (
                "Version",
                overview.map_or_else(unknown, |overview| {
                    let mut words = overview.version.split([' ', '-']);
                    words.next().unwrap_or_default().to_owned()
                }),
                copies.unwrap_or_default().to_owned(),
                false,
            ),
            (
                "Running for",
                overview.map_or_else(unknown, |overview| about(overview.uptime)),
                String::new(),
                false,
            ),
        ];
        let look = *cx.look();
        let tiles = tiles.into_iter();
        let tiles = tiles.filter(|(name, ..)| *name != "Version" || copies.is_some());
        h_flex().flex_shrink_0().gap(size(12.)).children(tiles.map(
            move |(name, value, more, is_bad)| {
                v_flex()
                    .flex_1()
                    .min_w(size(104.))
                    .px(size(16.))
                    .py(size(12.))
                    .rounded(size(16.))
                    .bg(look.window)
                    .child(
                        div()
                            .text_size(size(12.5))
                            .truncate()
                            .text_color(look.quiet)
                            .child(name),
                    )
                    .child(
                        h_flex()
                            .items_end()
                            .gap(size(6.))
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .title_font()
                                    .text_size(size(22.))
                                    .font_weight(FontWeight::EXTRA_BOLD)
                                    .when(is_bad, |this| this.text_color(look.danger))
                                    .child(value),
                            )
                            .child(
                                div()
                                    .pb(size(4.))
                                    .whitespace_nowrap()
                                    .body()
                                    .text_color(look.quiet)
                                    .child(more),
                            ),
                    )
            },
        ))
    }

    /// Says that somebody waits, and shows who.
    fn waiting(&self, cx: &App) -> Option<Div> {
        let waiting = self.moments.back()?.sample.waiting;
        let server = self.server.read(cx);
        let can_show = server
            .link()
            .is_some_and(|link| Section::Locks.is_supported(link.connection.capabilities()));
        let id = server.id;
        let text = match waiting {
            0 => return None,
            1 => "One session waits for a lock.".to_owned(),
            many => format!("{many} sessions wait for a lock."),
        };
        let note = ui::note(NoteKind::Warning, text, cx).items_center();
        Some(note.when(can_show, |note| {
            note.child(
                ui::plain_button("show-waiting", "Show who waits for whom").on_click(
                    move |_, window, cx| {
                        open(id, Section::Locks, window, cx);
                    },
                ),
            )
        }))
    }

    fn card(title: &'static str, cx: &App) -> Div {
        ui::card(cx)
            .px(size(16.))
            .py(size(14.))
            .child(div().part_title().text_size(size(13.5)).child(title))
    }

    fn panels(&self, columns: usize, cx: &App) -> Vec<AnyElement> {
        let panels = self.server.read(cx).terms().panels;
        let shown: Vec<_> = panels
            .iter()
            .zip(&self.charts)
            .enumerate()
            .filter(|(_, (panel, _))| !panel.is_global || self.scope == Scope::Server)
            .collect();
        // A quiet server reads nothing, and then there is no share of hits.
        let is_quiet = self.moments.iter().filter(|m| m.rates.is_some()).count() > 1;
        let empty = match is_quiet {
            true => "Nothing to measure yet",
            false => "Waiting for numbers…",
        };
        let rows = shown.chunks(columns).map(|row| {
            let missing = columns - row.len();
            h_flex()
                .gap(size(12.))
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
                                    .h(size(150.))
                                    .when(is_waiting, |this| {
                                        this.child(
                                            div()
                                                .pt(size(40.))
                                                .text_center()
                                                .body()
                                                .text_color(cx.look().quiet)
                                                .child(empty),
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
        let look = *cx.look();
        let most = overview
            .databases
            .iter()
            .filter_map(|database| database.bytes);
        let most = most.fold(1., f64::max);
        let rows = overview.databases.iter().take(SHOWN).map(|database| {
            let share = database.bytes.map_or(0., |bytes| bytes / most) as f32;
            h_flex()
                .gap(size(12.))
                .body()
                .child(div().w(size(180.)).truncate().child(database.name.clone()))
                .child(
                    div().flex_1().h(size(10.)).child(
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
                        .w(size(80.))
                        .text_right()
                        .text_color(look.quiet)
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
                this.child(div().small_text().text_color(look.quiet).child(format!(
                    "and {}",
                    ui::count(more, "smaller one", "smaller ones")
                )))
            })
    }

    fn replication(&self, overview: &Overview, cx: &App) -> Div {
        let look = *cx.look();
        let delay = self
            .moments
            .back()
            .and_then(|last| last.sample.standby_delay);
        let line = |name: String, about: String, state: String, is_bad: bool| {
            h_flex()
                .gap(size(12.))
                .body()
                .child(div().w(size(180.)).truncate().child(name))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(look.quiet)
                        .child(about),
                )
                .child(
                    div()
                        .when(is_bad, |this| this.text_color(look.warning))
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
        let sources = overview.sources.iter().map(|source| {
            let behind = match source.behind_seconds {
                Some(seconds) if seconds < 1. => "up to date".to_owned(),
                Some(seconds) => format!("{} behind", age(seconds)),
                None => String::new(),
            };
            let is_bad = source.state != "running";
            let about = match source.sync.as_str() {
                "" => format!("this server follows it · {}", source.state),
                problem => format!("{} · {problem}", source.state),
            };
            line(source.name.clone(), about, behind, is_bad)
        });
        let is_alone = overview.replicas.is_empty() && overview.slots.is_empty();
        let none = self.server.read(cx).terms().no_replicas;
        Self::card("Replication", cx)
            .children(sources)
            .children(
                (overview.is_standby && overview.sources.is_empty()).then(|| {
                    let state = delay.map_or("up to date".into(), |delay| {
                        format!("last change {} ago", age(delay))
                    });
                    line(
                        "This server".into(),
                        "follows another one".into(),
                        state,
                        false,
                    )
                }),
            )
            .children(replicas)
            .children(slots)
            .when(is_alone && !overview.is_standby, |this| {
                this.child(div().body().text_color(look.quiet).child(none))
            })
    }
}

fn chart(panel: &Panel, moments: &VecDeque<Moment>) -> Chart {
    let line = |(ix, (name, value)): (usize, &(&'static str, PanelValue))| {
        let points: Vec<_> = moments
            .iter()
            .map(|m| (m.at, value(&m.sample, m.rates.as_ref())))
            .collect();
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

/// In the largest unit that fits. Nobody needs the seconds of a server's age.
fn about(seconds: f64) -> String {
    let whole = seconds.max(0.) as usize;
    match whole {
        0..60 => ui::count(whole, "second", "seconds"),
        60..3600 => format!("{} min", whole / 60),
        3600..86400 => ui::count(whole / 3600, "hour", "hours"),
        _ => ui::count(whole / 86400, "day", "days"),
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
                    .px(size(16.))
                    .pt(size(4.))
                    .pb(size(16.))
                    .gap(size(12.))
                    .child(self.tiles(cx))
                    .children(self.waiting(cx))
                    .children(self.panels(columns, cx))
                    .children(self.overview.as_ref().map(|overview| {
                        h_flex()
                            .gap(size(12.))
                            .items_start()
                            .child(self.sizes(overview, cx).flex_1().min_w_0())
                            .child(self.replication(overview, cx).flex_1().min_w_0())
                    })),
            )
    }
}
