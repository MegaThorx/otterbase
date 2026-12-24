//! Makes some of the differences between two databases, and looks whether
//! those and no others are gone, and whether the way back works.

use otterbase_core::{
    catalog::Catalog,
    compare::{SchemaDiff, SchemaPair, State},
    ddl::{ChangeOptions, Options, Plan, Renames, Warning},
};

use crate::{
    alter::{Bench, cases, reversed},
    common::catalogs::differences,
    each,
    random::{Dice, Model},
};

fn diff(
    bench: &Bench<'_>,
    now: &Catalog,
    wanted: &Catalog,
    renames: &Renames,
    owners: bool,
) -> SchemaDiff {
    let server = bench.session.server();
    SchemaDiff::new(
        now,
        wanted,
        &SchemaPair::by_name(now, wanted),
        Options {
            owners,
            ..Options::default()
        },
        renames.clone(),
        bench.connection.dialect(),
        (server, server),
    )
}

/// Whether the server said no to something that the plan warned about.
fn is_warned(plan: &Plan, error: &str) -> bool {
    // What isn't expected to take locks is asked for with more words.
    let bare = |sql: &str| {
        let demands = ["ALGORITHM=INPLACE, ", "LOCK=NONE, "];
        let sql = demands
            .iter()
            .fold(sql.to_owned(), |sql, demand| sql.replace(demand, ""));
        sql.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let error = bare(error);
    plan.steps.iter().any(|step| {
        let may_fail = |warning: &Warning| matches!(warning, Warning::MayFail(_));
        error.ends_with(&bare(&step.step.sql)) && step.warnings.iter().any(may_fail)
    })
}

/// Makes one of the differences, or all of them. The window and the jobs leave
/// `owners` out.
fn try_some(
    bench: &Bench<'_>,
    (from, to): (&str, &str),
    renames: &Renames,
    owners: bool,
    pick: Option<&mut dyn FnMut(usize) -> usize>,
) -> Result<(), String> {
    bench.fill(to)?;
    let wanted = bench.read();
    bench.fill(from)?;
    let now = bench.read();
    let all = diff(bench, &now, &wanted, renames, owners);
    let items = all.items().iter();
    let different: Vec<_> = items.filter(|item| item.state != State::Same).collect();
    let whole = bench.plan(&now, &wanted, renames);
    if different.is_empty() {
        return match whole.is_empty() {
            true => Ok(()),
            false => Err(format!("nothing seems to differ, but there is\n{whole}")),
        };
    }
    if whole.is_empty() {
        return Err(format!("this seems to differ: {different:#?}"));
    }
    let is_all = pick.is_none();
    let asked: Vec<_> = match pick {
        None => different.iter().map(|item| item.object.clone()).collect(),
        Some(pick) => vec![different[pick(different.len())].object.clone()],
    };
    let chosen = all.choose(&asked);
    let options = ChangeOptions {
        major: bench.major,
        ..ChangeOptions::default()
    };
    let migration = all.migrate(&chosen, &options).unwrap();
    let (plan, back) = (&migration.plan, &migration.back);
    let wrong = |what: String| Err(format!("{what}\n\nchosen {chosen:#?}\nin\n{plan}"));
    if plan.is_empty() {
        return wrong(format!("there is no script for {different:#?}"));
    }
    if let Err(error) = bench.play(plan) {
        return match is_warned(plan, &error) {
            true => Ok(()),
            false => wrong(error),
        };
    }
    let rest = diff(bench, &bench.read(), &wanted, &Renames::default(), owners);
    for object in &chosen.objects {
        if let Some(item) = rest.item(object)
            && item.state != State::Same
        {
            return wrong(format!("still differs: {item:#?}"));
        }
    }
    if is_all && !rest.is_same() {
        return wrong("something is left".into());
    }
    for item in &different {
        if is_all || chosen.objects.contains(&item.object) || item.was.is_some() {
            continue;
        }
        let state = rest.item(&item.object).map(|item| item.state);
        if state != Some(item.state) {
            return wrong(format!("nobody chose this, but it is {state:?}: {item:#?}"));
        }
    }
    if let Err(error) = bench.play(back) {
        return match is_warned(back, &error) {
            true => Ok(()),
            false => wrong(format!("{error}\nin the way back\n{back}")),
        };
    }
    let left = differences(&now, &bench.read());
    match left.is_empty() {
        true => Ok(()),
        false => wrong(format!("{}\nafter the way back\n{back}", left.join("\n"))),
    }
}

fn report(failures: &[String]) {
    let count = failures.len();
    let text = failures.join("\n\n=== ");
    assert!(failures.is_empty(), "{text}\n\n{count} failed");
}

#[test]
fn some_differences_are_made_and_taken_back() {
    let only = std::env::var("OTTERBASE_ALTER_CASE").ok();
    each("chosen_cases", |server| {
        // The cases name it.
        let bench = Bench::new(server, "otter_alter_some");
        let own = if server.is_maria { "maria" } else { "mysql" };
        let mut failures = Vec::new();
        for case in cases() {
            let is_other = case.only.as_ref().is_some_and(|only| only != own);
            if is_other || only.as_ref().is_some_and(|only| !case.name.contains(only)) {
                continue;
            }
            let case = case.moved("otter_alter", "otter_alter_some");
            let from = format!("{}{}", case.both, case.from);
            let to = format!("{}{}", case.both, case.to);
            let back = reversed(&case.renames);
            for (way, from, to, renames) in [
                ("there", &from, &to, &case.renames),
                ("back", &to, &from, &back),
            ] {
                if case.one_way {
                    continue;
                }
                for part in ["all", "first", "last"] {
                    let mut pick = |count: usize| if part == "first" { 0 } else { count - 1 };
                    let pick: Option<&mut dyn FnMut(usize) -> usize> = match part {
                        "all" => None,
                        _ => Some(&mut pick),
                    };
                    if let Err(error) = try_some(&bench, (from, to), renames, part == "last", pick)
                    {
                        failures.push(format!("{} ({way}, {part}, {own})\n{error}", case.name));
                    }
                }
            }
        }
        report(&failures);
    });
}

/// OTTERBASE_ALTER_SEED runs one pair, OTTERBASE_ALTER_PAIRS says how many.
#[test]
fn random_differences_are_made_and_taken_back() {
    const OWN: &str = "otter_random_some";
    let number = |name: &str| std::env::var(name).ok().and_then(|text| text.parse().ok());
    let seed: Option<u64> = number("OTTERBASE_ALTER_SEED");
    let count = number("OTTERBASE_ALTER_PAIRS").unwrap_or(25);
    each("chosen_random", |server| {
        let bench = Bench::new(server, OWN);
        let start = 500_000;
        let mut failures = Vec::new();
        for seed in seed.map_or(start..start + count, |seed| seed..seed + 1) {
            let mut dice = Dice(seed);
            let from = Model::new(&mut dice);
            let mut to = from.clone();
            for _ in 0..2 + seed % 9 {
                to.change(&mut dice, true);
            }
            let renames = from.renames(&to, OWN);
            let maria = server.is_maria;
            let pair = [&from, &to].map(|model| model.sql(maria));
            let mut pick = |count: usize| dice.below(count);
            if let Err(error) = try_some(
                &bench,
                (&pair[0], &pair[1]),
                &renames,
                seed % 2 == 0,
                Some(&mut pick),
            ) {
                failures.push(format!(
                    "seed {seed}\n{error}\n\nfrom\n{}\nto\n{}",
                    pair[0], pair[1]
                ));
            }
        }
        report(&failures);
    });
}

/// On whose behalf something runs is nothing a comparison may change by itself.
#[test]
fn definers_stay_where_they_dont_count() {
    each("chosen_definers", |server| {
        let own = "otter_definers";
        let bench = Bench::new(server, own);
        let objects = |who: &str, number: u32| {
            format!(
                "create definer={who} function f() returns int deterministic return {number};
                 create definer={who} function same() returns int deterministic return 1;
                 create definer={who} view v as select a + {number} as b from t;
                 create definer={who} trigger r before insert on t for each row
                    set new.a = {number};
                 create definer={who} event e on schedule every 1 day disable do set @a = {number};"
            )
        };
        let table = "create table t (a int);";
        bench
            .fill(&format!(
                "{table}{}create definer='them'@'%' procedure made() select 1;",
                objects("'them'@'%'", 2)
            ))
            .unwrap();
        let wanted = bench.read();
        bench
            .fill(&format!("{table}{}", objects("'us'@'localhost'", 1)))
            .unwrap();
        let now = bench.read();
        let info = bench.session.server();
        let compare = |now: &Catalog| {
            SchemaDiff::new(
                now,
                &wanted,
                &SchemaPair::by_name(now, &wanted),
                Options {
                    owners: false,
                    ..Options::default()
                },
                Renames::default(),
                bench.connection.dialect(),
                (info, info),
            )
        };
        let definers = || {
            let sql = format!(
                "select concat(name, ' ', definer) from (
                    select routine_name as name, definer, routine_schema as s
                        from information_schema.routines
                    union all select table_name, definer, table_schema from information_schema.views
                    union all select trigger_name, definer, trigger_schema
                        from information_schema.triggers
                    union all select event_name, definer, event_schema from information_schema.events
                 ) x where s = '{own}' order by 1"
            );
            let rows = crate::common::fetch(bench.session, &sql).unwrap();
            let texts = rows.iter().map(|row| row.get(0).unwrap().to_owned());
            texts.collect::<Vec<_>>()
        };
        let old = definers();
        assert!(
            old.iter().all(|text| text.ends_with("us@localhost")),
            "{old:?}"
        );

        let diff = compare(&now);
        let same = |item: &&otterbase_core::compare::Item| item.object.name.name == "same";
        assert_eq!(diff.items().iter().find(same).unwrap().state, State::Same);
        let all: Vec<_> = diff
            .items()
            .iter()
            .map(|item| item.object.clone())
            .collect();
        let options = ChangeOptions {
            major: bench.major,
            ..ChangeOptions::default()
        };
        let migration = diff.migrate(&diff.choose(&all), &options).unwrap();
        bench.play(&migration.plan).unwrap();
        assert!(compare(&bench.read()).is_same());
        let mut new = definers();
        new.retain(|text| !text.starts_with("made "));
        assert_eq!(new, old, "{}", migration.plan);
        bench.play(&migration.back).unwrap();
        assert_eq!(definers(), old, "{}", migration.back);
        assert_eq!(differences(&now, &bench.read()), [""; 0]);
    });
}
