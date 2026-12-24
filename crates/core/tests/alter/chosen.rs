//! Makes some of the differences between two databases, and looks whether
//! those and no others are gone, and whether the way back works.

use otterbase_core::{
    catalog::{Catalog, ObjectKind, RelationKind},
    compare::{SchemaDiff, SchemaPair, State},
    ddl::{ChangeOptions, Options, Plan, Renames, Warning},
};

use super::{
    Case, cases,
    common::{
        catalogs::differences,
        server::{Server, unordered},
    },
    own_servers, random, reversed,
};

fn diff(server: &Server, now: &Catalog, wanted: &Catalog, renames: &Renames) -> SchemaDiff {
    let pairs = SchemaPair::by_name(now, wanted);
    let dialect = server.admin.dialect();
    SchemaDiff::new(
        now,
        wanted,
        &pairs,
        Options::default(),
        renames.clone(),
        dialect,
        (&Default::default(), &Default::default()),
    )
}

/// Whether rows may have been the reason, and the plan said so.
fn is_about_rows(plan: &Plan, error: &str) -> bool {
    let warned = plan.steps.iter().any(|step| {
        let may_fail = |warning: &Warning| matches!(warning, Warning::MayFail(_));
        error.ends_with(&step.step.sql) && step.warnings.iter().any(may_fail)
    });
    warned && ["(22", "(23"].iter().any(|class| error.contains(class))
}

/// Makes the differences whose numbers are given, or all of them.
fn try_some(
    server: &Server,
    renames: &Renames,
    pick: Option<&mut dyn FnMut(usize) -> usize>,
) -> Result<(), String> {
    let (now, wanted) = (server.read(0), server.read(1));
    let all = diff(server, &now, &wanted, renames);
    let whole = server.plan(&now, &wanted, renames);
    let different: Vec<_> = all
        .items()
        .iter()
        .filter(|item| item.state != State::Same)
        .collect();
    if different.is_empty() {
        // Publications and foreign servers aren't compared.
        let others = ["PUBLICATION", "SERVER"];
        let is_other = |sql: &str| others.iter().any(|word| sql.contains(word));
        let mut steps = whole.steps.iter().filter(|step| !is_other(&step.step.sql));
        return match steps.next() {
            Some(_) => Err(format!("nothing seems to differ, but there is\n{whole}")),
            None => Ok(()),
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
        major: server.major,
        ..ChangeOptions::default()
    };
    let migration = all.migrate(&chosen, &options).unwrap();
    let (plan, back) = (&migration.plan, &migration.back);
    let wrong = |what: String| Err(format!("{what}\n\nchosen {chosen:#?}\nin\n{plan}"));
    if plan.is_empty() {
        return wrong(format!("there is no script for {different:#?}"));
    }
    if let Err(error) = server.play(0, plan) {
        return match is_about_rows(plan, &error) {
            true => Ok(()),
            false => wrong(error),
        };
    }
    let after = server.read(0);
    let rest = diff(server, &after, &wanted, &Renames::default());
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
    if !is_all {
        for item in &different {
            if chosen.objects.contains(&item.object) || item.was.is_some() {
                continue;
            }
            let now = rest.item(&item.object).map(|item| item.state);
            // Once a column has its new name, the server writes `name` where
            // `name AS name` had to stand.
            let is_view = item.object.kind == ObjectKind::Relation(RelationKind::View);
            if now != Some(item.state) && !(is_view && now == Some(State::Same)) {
                return wrong(format!("nobody chose this, but it is {now:?}: {item:#?}"));
            }
        }
    }
    if let Err(error) = server.play(0, back) {
        return match is_about_rows(back, &error) {
            true => Ok(()),
            false => wrong(format!("{error}\nin the way back\n{back}")),
        };
    }
    let again = server.read(0);
    let left = differences(&unordered(&now), &unordered(&again));
    // What was checked once stays that way, and that a table was published
    // isn't compared.
    let is_known = |text: &String| text.contains("validated: ") || text.starts_with("otter_");
    match left.iter().all(is_known) {
        true => Ok(()),
        false => wrong(format!("{}\nafter the way back\n{back}", left.join("\n"))),
    }
}

fn run_case(server: &Server, case: &Case, failures: &mut Vec<String>) {
    let (from, to) = (
        format!("{}{}", case.both, case.from),
        format!("{}{}", case.both, case.to),
    );
    let back = reversed(&case.renames);
    for (way, from, to, renames) in [
        ("there", &from, &to, &case.renames),
        ("back", &to, &from, &back),
    ] {
        if way == "back" && case.one_way {
            continue;
        }
        for part in ["all", "first", "last"] {
            let filled = server.fill(0, from).and_then(|()| server.fill(1, to));
            let result = filled.and_then(|()| {
                let mut pick = |count: usize| if part == "first" { 0 } else { count - 1 };
                let pick: Option<&mut dyn FnMut(usize) -> usize> = match part {
                    "all" => None,
                    _ => Some(&mut pick),
                };
                try_some(server, renames, pick)
            });
            if let Err(error) = result {
                failures.push(format!(
                    "{} ({way}, {part}, PostgreSQL {})\n{error}",
                    case.name, server.major
                ));
            }
        }
    }
}

#[test]
fn some_differences_are_made_and_taken_back() {
    let only = std::env::var("OTTERBASE_ALTER_CASE").ok();
    let threads: Vec<_> = own_servers()
        .into_iter()
        .map(|url| {
            let only = only.clone();
            std::thread::spawn(move || {
                let server = Server::new(&url, "chosen");
                let mut failures = Vec::new();
                for case in cases() {
                    let wanted = only.as_ref().is_none_or(|only| case.name.contains(only));
                    if wanted && case.since <= server.major {
                        run_case(&server, &case, &mut failures);
                    }
                }
                failures
            })
        })
        .collect();
    let failures: Vec<_> = threads
        .into_iter()
        .flat_map(|t| t.join().unwrap())
        .collect();
    assert!(
        failures.is_empty(),
        "{} failures\n{}",
        failures.len(),
        failures.join("\n\n=== ")
    );
}

/// OTTERBASE_ALTER_SEED runs one pair, OTTERBASE_ALTER_PAIRS says how many.
#[test]
fn random_differences_are_made_and_taken_back() {
    let number = |name: &str| std::env::var(name).ok().and_then(|text| text.parse().ok());
    let seed: Option<u64> = number("OTTERBASE_ALTER_SEED");
    let count = number("OTTERBASE_ALTER_PAIRS").unwrap_or(25);
    let threads: Vec<_> = own_servers()
        .into_iter()
        .enumerate()
        .map(|(ix, url)| {
            std::thread::spawn(move || {
                let server = Server::new(&url, "some");
                let start = ix as u64 * 1_000_000 + 500_000;
                let seeds = seed.map_or(start..start + count, |seed| seed..seed + 1);
                let mut failures = Vec::new();
                for seed in seeds {
                    let mut dice = random::Dice(seed);
                    let from = random::Model::new(&mut dice);
                    let mut to = from.clone();
                    for _ in 0..2 + seed % 9 {
                        to.change(&mut dice, true);
                    }
                    let renames = from.renames(&to);
                    let (old, new) = (from.sql(true), to.sql(false));
                    let filled = server.fill(0, &old).and_then(|()| server.fill(1, &new));
                    let mut pick = |count: usize| dice.below(count);
                    let result = filled.and_then(|()| try_some(&server, &renames, Some(&mut pick)));
                    if let Err(error) = result {
                        failures.push(format!(
                            "seed {seed} on PostgreSQL {}\n{error}\n\nfrom\n{old}\nto\n{new}",
                            server.major
                        ));
                    }
                }
                failures
            })
        })
        .collect();
    let failures: Vec<_> = threads
        .into_iter()
        .flat_map(|t| t.join().unwrap())
        .collect();
    assert!(
        failures.is_empty(),
        "{} failures\n{}",
        failures.len(),
        failures.join("\n\n=== ")
    );
}
