//! `otterbase --bench` measures the real window against the speed targets in
//! docs/ROADMAP.md, prints the results, and quits. It needs OTTERBASE_URL.
//! With `--check` behind it, it fails if a result is over its limit in
//! [`check::LIMITS`].

mod check;

use std::{
    process::ExitCode,
    time::{Duration, Instant},
};

use gpui_kit::{component::input::Rope, *};
use lsp_types::{CompletionContext, CompletionResponse, CompletionTriggerKind};
use otterbase_core::catalog::{
    Catalog, Column, ForeignKey, KindFilter, NameQuery, ObjectName, Relation, Schema,
};
use otterbase_core::{arrival, data::Filter, diagram::Contents};
use uuid::Uuid;

use crate::{
    features::{
        design::table,
        diagram::{self, DiagramDocument},
        finder::Names,
        object_tree,
        query::{PAGE_ROWS, QueryEditor},
        table_data,
    },
    registry::Document as _,
    shell,
    state::State,
};

const SQL: &str = "select i, md5(i::text), i * 1.5, now(), i % 3 = 0, null, 'row ' || i, i / 7 \
                   from generate_series(1, 1000000) i";
const MYSQL: &str = "select i, md5(i), i * 1.5, now(), i % 3 = 0, null, concat('row ', i), i / 7 \
                     from (select row_number() over () as i from information_schema.collations a, \
                     information_schema.collations b, information_schema.collations c \
                     limit 1000000) t";
const SQLITE: &str = "with recursive n (i) as (select 1 union all select i + 1 from n where i < 1000000)
                      select i, hex(i * 7919), i * 1.5, datetime(), i % 3 = 0, null, 'row ' || i, i / 7
                      from n";
const FRAMES: usize = 400;
/// How often the first rows of a result are timed.
const FIRST_ROWS: usize = 20;
/// How long nothing has to happen before the memory is read.
const IDLE_AFTER: Duration = Duration::from_secs(2);
const TABLES: usize = 10_000;
const COLUMNS: usize = 10;
const SCRIPT_LINES: usize = 10_000;

pub fn mark(started: Instant, name: &str) {
    let took = ms(started.elapsed());
    println!("{name:<24} {took:>8.1} ms");
    check::note(name, took);
}

/// How the program ends after a bench: with a failure if `--check` found one.
pub fn exit_code() -> ExitCode {
    match check::has_failed() {
        true => ExitCode::FAILURE,
        false => ExitCode::SUCCESS,
    }
}

pub fn start(started: Instant, window: &mut Window, cx: &mut App) {
    window
        .spawn(cx, async move |cx| {
            next_frame(cx).await;
            mark(started, "window usable after");
            let stopped = measure(cx).await.err().map(|error| error.to_string());
            if let Some(error) = &stopped {
                println!("bench stopped: {error}");
            }
            if check::is_wanted() {
                let specs = cx.update(|window, _| window.gpu_specs());
                let in_software = specs.ok().flatten().is_some_and(|specs| {
                    if specs.is_software_emulated {
                        println!("drawn without a graphics card, by {}", specs.device_name);
                    }
                    specs.is_software_emulated
                });
                check::finish(stopped.as_deref(), in_software);
            }
            let _ = cx.update(|_, cx| cx.quit());
        })
        .detach();
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.
}

/// Resolves once the frame being prepared has been drawn.
async fn next_frame(cx: &mut AsyncWindowContext) {
    let (tx, rx) = async_channel::bounded(1);
    let _ = cx.update(|window, _| {
        window.refresh();
        window.on_next_frame(move |_, _| {
            let _ = tx.try_send(());
        });
    });
    let _ = rx.recv().await;
}

async fn wait(cx: &mut AsyncWindowContext, done: impl Fn(&App) -> bool) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !cx.update(|_, cx| done(cx))? {
        if Instant::now() > deadline {
            return Err(anyhow::anyhow!("timed out"));
        }
        cx.background_executor()
            .timer(Duration::from_millis(5))
            .await;
    }
    Ok(())
}

async fn frames(
    name: &str,
    cx: &mut AsyncWindowContext,
    mut step: impl FnMut(usize, &mut Window, &mut App),
) -> Result<()> {
    next_frame(cx).await;
    let mut times = Vec::with_capacity(FRAMES);
    let before = busy_ms();
    for ix in 0..FRAMES {
        let started = Instant::now();
        cx.update(|window, cx| step(ix, window, cx))?;
        next_frame(cx).await;
        times.push(ms(started.elapsed()));
    }
    let busy = busy_ms()
        .zip(before)
        .map(|(after, before)| (after - before) / FRAMES as f64);
    if let Some(busy) = busy {
        check::note(name, busy);
    }
    let busy = busy.unwrap_or_default();
    times.sort_by(f64::total_cmp);
    println!(
        "{name:<24} median {:>5.1} ms, 99% {:>5.1} ms, worst {:>5.1} ms, busy {busy:.1} ms per frame",
        times[FRAMES / 2],
        times[FRAMES * 99 / 100],
        times[FRAMES - 1]
    );
    Ok(())
}

/// Processor time used by the interface thread. Unlike the time between
/// frames, it isn't rounded up to the display's refresh rate. `None` where
/// the system doesn't say.
fn busy_ms() -> Option<f64> {
    let stat = std::fs::read_to_string("/proc/thread-self/schedstat").ok()?;
    let ns = stat.split_whitespace().next()?.parse::<f64>().ok()?;
    Some(ns / 1e6)
}

/// The memory of the process that is really in use, 0 where the system
/// doesn't say.
fn memory_mb() -> f64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    status_mb(&status, "VmRSS").unwrap_or_default()
}

/// The part of it that isn't a file: what the program and the libraries
/// allocated. The rest is their code, which the system shares and can drop.
fn own_memory_mb() -> Option<f64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status_mb(&status, "RssAnon")
}

/// Reads a line of `/proc/self/status`, which counts in kB.
fn status_mb(status: &str, name: &str) -> Option<f64> {
    let mut lines = status.lines();
    let line = lines.find(|line| line.split(':').next() == Some(name))?;
    let kb = line.split_whitespace().nth(1)?.parse::<f64>().ok()?;
    Some(kb / 1024.)
}

async fn measure(cx: &mut AsyncWindowContext) -> Result<()> {
    // The tab that OTTERBASE_URL opens.
    let tab = |cx: &App| shell::active::<QueryEditor>(cx);
    wait(cx, |cx| tab(cx).is_some()).await?;
    let view = cx.update(|_, cx| tab(cx))?;
    let view = view.ok_or_else(|| anyhow::anyhow!("no tab"))?;
    cx.update(|_, cx| view.update(cx, |view, cx| view.connect(None, cx)))?;
    wait(cx, |cx| view.read(cx).is_connected()).await?;
    // Idle is when the catalog has been read and nothing moves any more.
    wait(cx, |cx| {
        let connection = view.read(cx).connection();
        let catalogs = State::global(cx).catalogs.read(cx);
        connection.is_some_and(|connection| catalogs.catalog(connection).is_some())
    })
    .await?;
    cx.background_executor().timer(IDLE_AFTER).await;
    let memory = memory_mb();
    let own = own_memory_mb().map_or(String::new(), |own| {
        format!(", {own:.0} MB without the code of the program and of the graphics driver")
    });
    println!("memory, connected idle   {memory:>8.0} MB{own}");
    if memory > 0. {
        check::note("memory, connected idle", memory);
    }

    let editor = cx.update(|_, cx| view.read(cx).editor.clone())?;
    frames("typing", cx, |ix, window, cx| {
        let text = if ix % 40 == 39 { "\n" } else { "x" };
        editor.update(cx, |editor, cx| editor.insert(text, window, cx));
    })
    .await?;
    first_rows(&view, cx).await?;

    let started = Instant::now();
    cx.update(|window, cx| {
        PAGE_ROWS.set(u32::MAX, cx);
        view.update(cx, |view, cx| {
            let rules = view.dialect(cx).lex_rules();
            let sql = match (rules.mysql, rules.sqlite) {
                (true, _) => MYSQL,
                (_, true) => SQLITE,
                _ => SQL,
            };
            view.editor
                .update(cx, |editor, cx| editor.set_value(sql, window, cx));
            view.run(cx);
        })
    })?;
    wait(cx, |cx| !view.read(cx).is_running(cx)).await?;
    let table = cx.update(|_, cx| view.read(cx).results.read(cx).table.clone())?;
    let rows = cx.update(|_, cx| table.read(cx).delegate().rows())?;
    println!("{rows} rows loaded in {:>8.0} ms", ms(started.elapsed()));
    println!("memory, rows loaded      {:>8.0} MB", memory_mb());

    frames("scrolling by lines", cx, |ix, _, cx| {
        table.update(cx, |table, cx| table.scroll_to_row(ix * 3, cx));
    })
    .await?;
    frames("jumping anywhere", cx, |ix, _, cx| {
        table.update(cx, |table, cx| {
            table.scroll_to_row(ix * 7919 * 131 % rows, cx)
        });
    })
    .await?;

    let connection = cx.update(|_, cx| view.read(cx).connection())?;
    let connection = connection.ok_or_else(|| anyhow::anyhow!("no connection"))?;
    big_table(connection, &view, cx).await?;
    designer(connection, cx).await?;
    diagram(connection, cx).await?;
    let (all, filtered) = cx.update(|_, cx| tree(connection, cx))?;
    println!("tree of {TABLES} tables     {:>8.1} ms", ms(all));
    println!("the same, filtered       {:>8.1} ms", ms(filtered));
    names(cx).await?;
    completion(&view, cx).await?;
    script(&view, cx).await
}

/// From the moment the first row of a result is read from the server until
/// the frame that shows it has been drawn. The rows come one page at a time,
/// as large as the settings start with.
async fn first_rows(view: &Entity<QueryEditor>, cx: &mut AsyncWindowContext) -> Result<()> {
    let (mut times, mut waits, mut draws) = (Vec::new(), Vec::new(), Vec::new());
    for _ in 0..FIRST_ROWS {
        // The result before this one waits for somebody to scroll down.
        wait(cx, |cx| !view.read(cx).is_busy(cx)).await?;
        let before = cx.update(|_, cx| {
            PAGE_ROWS.set(10_000, cx);
            arrival::watch();
            view.update(cx, |view, cx| {
                let rules = view.dialect(cx).lex_rules();
                let sql = match (rules.mysql, rules.sqlite) {
                    (true, _) => MYSQL,
                    (_, true) => SQLITE,
                    _ => SQL,
                };
                view.run_sql(sql.into(), cx);
                view.results.entity_id()
            })
        })?;
        let deadline = Instant::now() + Duration::from_secs(30);
        let frame = loop {
            let (tx, rx) = async_channel::bounded(1);
            let view = view.clone();
            cx.update(|window, _| {
                window.refresh();
                // Asked right before a frame is drawn, so that frame has them.
                window.on_next_frame(move |_, cx| {
                    let results = &view.read(cx).results;
                    let rows = results.read(cx).table.read(cx).delegate().rows();
                    let has_rows = results.entity_id() != before && rows > 0;
                    let _ = tx.try_send(has_rows.then(Instant::now));
                });
            })?;
            if let Some(frame) = rx.recv().await? {
                break frame;
            }
            if Instant::now() > deadline {
                return Err(anyhow::anyhow!("no rows arrived"));
            }
        };
        let drawn = Instant::now();
        let Some(first) = arrival::first_row() else {
            return Err(anyhow::anyhow!("nobody saw the rows arrive"));
        };
        times.push(ms(drawn.saturating_duration_since(first)));
        waits.push(ms(frame.saturating_duration_since(first)));
        draws.push(ms(drawn.saturating_duration_since(frame)));
    }
    // The next run would be refused while this page is still arriving.
    wait(cx, |cx| !view.read(cx).is_busy(cx)).await?;
    for times in [&mut times, &mut waits, &mut draws] {
        times.sort_by(f64::total_cmp);
    }
    let (middle, worst) = (FIRST_ROWS / 2, times[FIRST_ROWS - 1]);
    println!(
        "first rows on screen     median {:>5.1} ms, worst {worst:>5.1} ms in {FIRST_ROWS} runs; \
         typically {:.1} ms until the frame with them begins and {:.1} ms to draw it",
        times[middle], waits[middle], draws[middle]
    );
    check::note("first rows on screen", worst);
    Ok(())
}

/// Typing in a script of 10,000 lines that is checked against a large schema.
async fn script(view: &Entity<QueryEditor>, cx: &mut AsyncWindowContext) -> Result<()> {
    let statements = (0..SCRIPT_LINES / 4).map(|ix| {
        let table = ix * 7 % TABLES;
        format!(
            "select t.column_1_of_{table}, count(*)\nfrom bench.table_{table:05} t\n\
             where t.column_2_of_{table} > {ix}\ngroup by t.column_1_of_{table};\n"
        )
    });
    let mut text: String = statements.collect();
    let middle = text.len() / 2;
    let middle = middle + text[middle..].find(";\n").map_or(0, |at| at + 2);
    text.push_str("delete from bench.table_00001;\n");
    let editor = cx.update(|_, cx| view.read(cx).editor.clone())?;
    cx.update(|window, cx| {
        editor.update(cx, |editor, cx| editor.set_value(text, window, cx));
        // Text that nobody typed doesn't count as a change.
        view.update(cx, |view, cx| view.check_again(cx));
    })?;
    let checks = cx.update(|_, cx| view.read(cx).time_checks(cx))?;
    let (first, again, count) = checks.await;
    println!(
        "{SCRIPT_LINES} lines checked in   {:>8.1} ms, {:.1} ms after a change, {count} found",
        ms(first),
        ms(again)
    );
    // The last statement is the only one with a problem.
    wait(cx, |cx| view.read(cx).problems().count() > 0).await?;
    cx.update(|window, cx| view.update(cx, |view, cx| view.go_to(middle, window, cx)))?;
    frames("typing, long script", cx, |ix, window, cx| {
        let text = if ix % 40 == 39 { "\n" } else { "x" };
        editor.update(cx, |editor, cx| editor.insert(text, window, cx));
    })
    .await?;
    // With a rest after every key, so that each one leads to a check.
    frames("the same, with checks", cx, |ix, window, cx| {
        if ix % 50 == 0 {
            editor.update(cx, |editor, cx| editor.insert("x", window, cx));
        }
    })
    .await
}

/// From pressing the key until the list is there, with a large schema.
async fn completion(view: &Entity<QueryEditor>, cx: &mut AsyncWindowContext) -> Result<()> {
    let mut times = Vec::new();
    for sql in [
        "select * from ",
        "select * from t",
        "select * from bench.table_77",
    ] {
        let started = Instant::now();
        let answer = cx.update(|window, cx| {
            let text = Rope::from(sql);
            let provider = view.update(cx, |view, cx| {
                let editor = view.editor.clone();
                editor.update(cx, |editor, _| editor.lsp_mut().completion_provider.clone())
            });
            let context = CompletionContext {
                trigger_kind: CompletionTriggerKind::INVOKED,
                trigger_character: None,
            };
            provider.map(|provider| provider.completions(&text, text.len(), context, window, cx))
        })?;
        let answer = answer.ok_or_else(|| anyhow::anyhow!("no completion"))?;
        let CompletionResponse::Array(items) = answer.await? else {
            continue;
        };
        if items.is_empty() {
            return Err(anyhow::anyhow!("nothing to complete"));
        }
        times.push(ms(started.elapsed()));
    }
    let slowest = times.into_iter().fold(0., f64::max);
    println!("completion, slowest      {slowest:>8.1} ms");
    check::note("completion, slowest", slowest);
    Ok(())
}

/// A table with millions of rows: `big` in the usual schema, which whoever
/// measures has made, with a number `id` as its key.
async fn big_table(
    connection: Uuid,
    query: &Entity<QueryEditor>,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let table = cx.update(|_, cx| {
        let catalog = State::global(cx).catalogs.read(cx).catalog(connection)?;
        let mut schemas = catalog.schemas.iter();
        let schema = schemas.find(|schema| schema.relation("big").is_some())?;
        Some(ObjectName::new(schema.name.clone(), "big"))
    })?;
    let Some(table) = table else {
        println!("no table called big");
        return Ok(());
    };
    for (what, page) in [("first page of big", 10_000), ("all of big", u32::MAX)] {
        let started = Instant::now();
        let tab = cx.update(|window, cx| {
            PAGE_ROWS.set(page, cx);
            table_data::open(connection, table.clone(), Filter::default(), window, cx)
        })?;
        if page == u32::MAX {
            cx.update(|_, cx| tab.update(cx, |tab, cx| tab.load(true, cx)))?;
        }
        let grid = cx.update(|_, cx| tab.read(cx).results.read(cx).table.clone())?;
        wait(cx, |cx| grid.read(cx).delegate().rows() > 0).await?;
        next_frame(cx).await;
        println!("{what}, on screen {:>8.1} ms", ms(started.elapsed()));
        // A result that waits for somebody to scroll down stays busy.
        wait(cx, |cx| {
            grid.read(cx).delegate().rows() == page as usize || !tab.read(cx).is_busy(cx)
        })
        .await?;
        let rows = cx.update(|_, cx| grid.read(cx).delegate().rows())?;
        println!(
            "{what}, {rows} rows {:>8.1} ms, memory {:.0} MB",
            ms(started.elapsed()),
            memory_mb()
        );
        frames("jumping around in it", cx, |ix, _, cx| {
            grid.update(cx, |grid, cx| {
                grid.scroll_to_row(ix * 7919 * 131 % rows, cx)
            });
        })
        .await?;
    }
    let sql = format!("select count(*) from {table} a, {table} b where a.id + b.id < 0");
    cx.update(|_, cx| query.update(cx, |query, cx| query.run_sql(sql, cx)))?;
    cx.background_executor()
        .timer(Duration::from_millis(1500))
        .await;
    if !cx.update(|_, cx| query.read(cx).is_running(cx))? {
        return Err(anyhow::anyhow!("nothing to cancel"));
    }
    let started = Instant::now();
    cx.update(|_, cx| query.update(cx, QueryEditor::cancel))?;
    wait(cx, |cx| !query.read(cx).is_running(cx)).await?;
    println!("cancelled after          {:>8.1} ms", ms(started.elapsed()));
    Ok(())
}

/// From the click until the table can be changed, and how long the longest
/// frame takes meanwhile. The tables come from `examples/alter.rs` of the core.
async fn designer(connection: Uuid, cx: &mut AsyncWindowContext) -> Result<()> {
    let is_there = cx.update(|_, cx| {
        let catalog = State::global(cx).catalogs.read(cx).catalog(connection);
        catalog.is_some_and(|catalog| catalog.schema("many_links").is_some())
    })?;
    if !is_there {
        println!("no designer: the tables of the example `alter` are missing");
        return Ok(());
    }
    for (name, note) in [("t4999", "alone"), ("t0", "used by 5,000")] {
        let table = ObjectName::new("many_links", name);
        let started = Instant::now();
        let tab = cx.update(|window, cx| table::open(connection, table, window, cx))?;
        let mut longest = Duration::ZERO;
        while !cx.update(|_, cx| tab.read(cx).design(cx).is_some())? {
            let frame = Instant::now();
            next_frame(cx).await;
            longest = longest.max(frame.elapsed());
            if started.elapsed() > Duration::from_secs(30) {
                return Err(anyhow::anyhow!("the designer never opened"));
            }
        }
        next_frame(cx).await;
        let took = ms(started.elapsed());
        println!(
            "designer, {note:<14} {took:>8.1} ms, longest frame {:.1} ms",
            ms(longest)
        );
    }
    Ok(())
}

/// From the click until 500 tables are drawn, and how smooth they are.
async fn diagram(connection: Uuid, cx: &mut AsyncWindowContext) -> Result<()> {
    const TABLES: usize = 500;
    let key = |from: usize, column: usize, to: usize| ForeignKey {
        name: format!("table_{from}_{column}"),
        columns: vec![format!("column_{column}")],
        references: ObjectName::new("bench", format!("table_{to:03}")),
        referenced_columns: vec!["column_0".into()],
        ..ForeignKey::default()
    };
    // Names in a catalog are in order.
    let relations = (0..TABLES).map(|ix| {
        // Half of them refer to a table near them, and many to a few others.
        let near = (ix % 4 != 0).then(|| key(ix, 1, ix - ix % 4));
        let far = (ix % 2 == 1).then(|| key(ix, 2, ix * 7919 % 25));
        let columns = (0..4 + ix % 17).map(|column| Column {
            name: format!("column_{column}"),
            type_name: "integer".into(),
            ..Column::default()
        });
        Relation {
            name: format!("table_{ix:03}"),
            columns: columns.collect(),
            foreign_keys: near.into_iter().chain(far).collect(),
            ..Relation::default()
        }
    });
    let catalog = Catalog {
        schemas: vec![
            Schema {
                name: "bench".into(),
                loaded: true,
                relations: relations.collect(),
                ..Schema::default()
            }
            .into(),
        ],
        ..Catalog::default()
    };
    let started = Instant::now();
    cx.update(|window, cx| {
        let catalogs = State::global(cx).catalogs.clone();
        catalogs.update(cx, |catalogs, cx| catalogs.put(connection, catalog, cx));
        diagram::open(connection, Contents::schema("bench"), window, cx);
    })?;
    let tab = |cx: &App| {
        let tab = shell::active::<DiagramDocument>(cx)?;
        let view = tab.read(cx).view.clone();
        (view.read(cx).graph().tables.len() == TABLES).then_some(view)
    };
    let mut longest = Duration::ZERO;
    let view = loop {
        let frame = Instant::now();
        next_frame(cx).await;
        longest = longest.max(frame.elapsed());
        if let Some(view) = cx.update(|_, cx| tab(cx))? {
            break view;
        }
        if started.elapsed() > Duration::from_secs(30) {
            return Err(anyhow::anyhow!("the diagram was never drawn"));
        }
    };
    println!(
        "diagram of {TABLES} tables    {:>8.1} ms, longest frame {:.1} ms",
        ms(started.elapsed()),
        ms(longest)
    );
    let table = |name: usize| ObjectName::new("bench", format!("table_{name:03}"));
    frames("diagram, all in view", cx, |_, _, _| {}).await?;
    cx.update(|_, cx| view.update(cx, |view, cx| view.reveal(&table(0), cx)))?;
    frames("diagram, moving a hub", cx, |ix, _, cx| {
        let step = if ix % 40 < 20 { 8. } else { -8. };
        view.update(cx, |view, cx| view.move_selected(step, step, cx));
    })
    .await?;
    frames("diagram, going around", cx, |ix, _, cx| {
        let table = table(ix * 7 % TABLES);
        view.update(cx, |view, cx| view.reveal(&table, cx));
    })
    .await?;
    frames("diagram, zooming", cx, |ix, _, cx| {
        let by = if ix % 80 < 40 { 0.95 } else { 1. / 0.95 };
        view.update(cx, |view, cx| view.zoom(by, None, cx));
    })
    .await
}

/// From typing until the names are found, in all tables and columns.
async fn names(cx: &mut AsyncWindowContext) -> Result<()> {
    let started = Instant::now();
    let names = cx.update(|_, cx| {
        let names = Names::global(cx);
        names.update(cx, |names, cx| names.want_all(cx));
        names
    })?;
    wait(cx, |cx| names.read(cx).len() > TABLES * COLUMNS).await?;
    println!("names ready for search   {:>8.1} ms", ms(started.elapsed()));
    let (mut slowest, mut found) = (0f64, 0);
    for text in [
        "t",
        "co",
        "table_77",
        "tbl99",
        "clmn3of77",
        "nothing at all",
    ] {
        let started = Instant::now();
        let query = NameQuery::new(text);
        let search = cx.update(|_, cx| {
            let names = names.read(cx);
            names.search(query, KindFilter::All, 100, cx)
        })?;
        found += search.await.len();
        slowest = slowest.max(ms(started.elapsed()));
    }
    println!("search by name, slowest  {slowest:>8.1} ms");
    check::note("search by name, slowest", slowest);
    let all = cx.update(|_, cx| names.read(cx).len())?;
    println!("found {found} in {all} names");
    Ok(())
}

/// How long the interface stands still when a large schema is shown.
fn tree(connection: Uuid, cx: &mut App) -> (Duration, Duration) {
    let relations = (0..TABLES).map(|ix| Relation {
        name: format!("table_{ix:05}"),
        columns: (0..COLUMNS)
            .map(|column| Column {
                name: format!("column_{column}_of_{ix}"),
                ..Column::default()
            })
            .collect(),
        ..Relation::default()
    });
    let schema = Schema {
        name: "bench".into(),
        loaded: true,
        relations: relations.collect(),
        ..Schema::default()
    };
    let catalog = Catalog {
        schemas: vec![schema.into()],
        // Reading it would show that there is no such schema.
        server: Some(Default::default()),
    };
    let catalogs = State::global(cx).catalogs.clone();
    catalogs.update(cx, |catalogs, cx| catalogs.put(connection, catalog, cx));
    let mut time = |filter| {
        let started = Instant::now();
        object_tree::show_all(connection, "bench", filter, cx);
        started.elapsed()
    };
    (time(""), time("77"))
}

#[cfg(test)]
mod tests {
    // Not all of it: the toolkit has a `test` of its own.
    use super::status_mb;

    #[test]
    fn reads_the_memory_in_use() {
        let status =
            "Name:\totterbase\nVmHWM:\t  160000 kB\nVmRSS:\t  153600 kB\nRssAnon:\t 90000 kB\n";
        assert_eq!(status_mb(status, "VmRSS"), Some(150.));
        assert_eq!(status_mb(status, "RssAnon"), Some(90000. / 1024.));
        assert_eq!(status_mb(status, "Rss"), None);
        assert_eq!(status_mb("Name:\totterbase\n", "VmRSS"), None);
        assert_eq!(status_mb("VmRSS:\tmuch\n", "VmRSS"), None);
    }
}
