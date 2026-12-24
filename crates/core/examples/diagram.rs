//! Draws made-up tables, to look at and to measure:
//! `cargo run --release -p otterbase-core --example diagram -- 500 out.svg`

use std::time::Instant;

use otterbase_core::{
    catalog::*,
    diagram::{Colors, Contents, Detail, Drawing, Graph, Letters, Spots, png, svg},
};

fn main() {
    let mut arguments = std::env::args().skip(1);
    let count: usize = arguments.next().and_then(|n| n.parse().ok()).unwrap_or(500);
    let catalog = made_up(count);
    let started = Instant::now();
    let graph = Graph::read(&catalog, &Contents::schema("large"));
    println!(
        "{} tables, {} links: {:?}",
        graph.tables.len(),
        graph.links.len(),
        started.elapsed()
    );
    for detail in [Detail::Names, Detail::Keys, Detail::Columns] {
        let started = Instant::now();
        let drawing = Drawing::new(graph.clone(), detail, &Letters::default(), &Spots::new());
        println!("{detail:?} laid out in {:?}", started.elapsed());
        let through = drawing.ways.iter().filter(|way| {
            way.windows(2).any(|pair| {
                let part = otterbase_core::diagram::Rect::between(pair[0], pair[1]);
                drawing
                    .cards
                    .iter()
                    .any(|card| card.rect.grown(-3.).overlaps(&part.grown(0.1)))
            })
        });
        println!("  {} lines go through a table", through.count());
        let most = (0..graph.tables.len()).max_by_key(|ix| drawing.links_of(*ix).count());
        let links: Vec<usize> = drawing.links_of(most.unwrap_or(0)).collect();
        let mut moved = drawing.clone();
        let started = Instant::now();
        moved.reroute(&links);
        println!(
            "  {} lines of one table led again in {:?}",
            links.len(),
            started.elapsed()
        );
        if detail == Detail::Columns
            && let Some(path) = arguments.next()
        {
            let text = svg(&drawing, "Made up", &colors());
            let started = Instant::now();
            let picture = png(&text, 1.);
            println!("  picture made in {:?}", started.elapsed());
            if let Ok(picture) = picture {
                let _ = std::fs::write(format!("{path}.png"), picture.bytes);
            }
            let _ = std::fs::write(path, text);
        }
    }
}

fn colors() -> Colors {
    let color = |text: &str| text.to_owned();
    Colors {
        background: color("#ffffff"),
        card: color("#ffffff"),
        head: color("#e8ecf3"),
        border: color("#b8c0cc"),
        text: color("#1c2430"),
        muted: color("#6b7686"),
        key: color("#b07a00"),
        line: color("#8894a6"),
        virtual_line: color("#7a5cf0"),
        heads: Vec::new(),
    }
}

/// Most tables refer to one or two others, and many to a few of them.
fn made_up(count: usize) -> Catalog {
    let mut seed = 7u64;
    let mut random = |below: usize| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize % below.max(1)
    };
    let relations = (0..count).map(|ix| {
        let column = |name: String, type_name: &str| Column {
            name,
            type_name: type_name.into(),
            ..Column::default()
        };
        let mut table = Relation {
            id: ix as u32 + 1,
            name: format!("table_{ix:04}"),
            columns: vec![column("id".into(), "bigint")],
            constraints: vec![Constraint {
                kind: ConstraintKind::PrimaryKey,
                columns: vec!["id".into()],
                ..Constraint::default()
            }],
            ..Relation::default()
        };
        for _ in 0..[0, 1, 1, 2, 2, 3][random(6)] {
            let to = match random(3) {
                0 => random(8.min(ix)),
                _ => ix.saturating_sub(1 + random(25)),
            };
            let name = format!("table_{to:04}_id");
            if table.column(&name).is_some() {
                continue;
            }
            table.columns.push(column(name.clone(), "bigint"));
            table.foreign_keys.push(ForeignKey {
                name: format!("{name}_key"),
                columns: vec![name],
                references: ObjectName::new("large", format!("table_{to:04}")),
                referenced_columns: vec!["id".into()],
                ..ForeignKey::default()
            });
        }
        for other in 0..random(14) {
            let kinds = [
                "text",
                "timestamp with time zone",
                "numeric(10,2)",
                "boolean",
            ];
            table
                .columns
                .push(column(format!("column_{other}"), kinds[other % 4]));
        }
        table
    });
    let schema = Schema {
        name: "large".into(),
        loaded: true,
        relations: relations.collect(),
        ..Schema::default()
    };
    Catalog {
        schemas: vec![schema.into()],
        server: None,
    }
}
