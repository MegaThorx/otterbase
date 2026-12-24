//! Chooses what fits a column by its name, its type, and its constraints.

use jiff::civil::Date;

use super::{
    ColumnPlan,
    check::{Rule, rules},
    value::{Generator, Spread},
};
use crate::{
    TypeCategory,
    catalog::{Column, ConstraintKind, Generated},
    data::TableDetails,
};

/// `today` is the last day of dates that lie in the past.
pub fn propose(details: &TableDetails, today: Date) -> Vec<ColumnPlan> {
    let relation = &details.relation;
    let mut plans: Vec<_> = relation
        .columns
        .iter()
        .map(|column| {
            let generator = first_choice(details, column, today);
            let is_optional = column.nullable && !matches!(generator, Generator::Default);
            ColumnPlan {
                column: column.name.clone(),
                nulls: match generator {
                    Generator::Null => 0,
                    _ if is_optional => 10,
                    _ => 0,
                },
                generator,
            }
        })
        .collect();
    for constraint in &relation.constraints {
        if constraint.kind == ConstraintKind::Check {
            for (name, rule) in rules(&constraint.definition) {
                if let Some(plan) = plans.iter_mut().find(|plan| plan.column == name) {
                    refine(plan, rule);
                }
            }
        }
    }
    plans
}

fn first_choice(details: &TableDetails, column: &Column, today: Date) -> Generator {
    let relation = &details.relation;
    if column.generated != Generated::No {
        return Generator::Default;
    }
    for key in &relation.foreign_keys {
        if let Some(at) = key.columns.iter().position(|name| *name == column.name) {
            return Generator::Reference {
                table: key.references.clone(),
                column: key.referenced_columns[at].clone(),
            };
        }
    }
    if let Some(labels) = details.labels.get(&column.name) {
        return Generator::OneOf(labels.clone());
    }
    let default = column.default.as_deref().unwrap_or_default();
    if default.starts_with("nextval(")
        || default.contains("gen_random_uuid")
        || default.contains("uuid()")
    {
        return Generator::Default;
    }
    let type_name = column.type_name.to_lowercase();
    let (base, sizes) = split_type(&type_name);
    let is_key = relation
        .primary_key()
        .is_some_and(|key| key.columns == [column.name.clone()]);
    let name = super::super::tidy_name(&column.name);
    let words: Vec<&str> = name.split('_').collect();
    let first = sizes.first().copied();
    match column.category {
        // Those of MySQL and SQLite.
        TypeCategory::Number
            if base == "tinyint" && first == Some(1) || matches!(base, "boolean" | "bool") =>
        {
            Generator::Boolean {
                yes: if words.contains(&"deleted") { 5 } else { 60 },
            }
        }
        TypeCategory::Number => match number(&words, base, &sizes, is_key) {
            Generator::Number {
                min,
                max,
                decimals,
                spread,
            } if column.type_name.contains("unsigned") => Generator::Number {
                min: min.max(0.0),
                max,
                decimals,
                spread,
            },
            generator => generator,
        },
        TypeCategory::Boolean => Generator::Boolean {
            yes: if words.contains(&"deleted") { 5 } else { 60 },
        },
        TypeCategory::Text if base == "set" => {
            let labels = column.type_name.trim_start_matches("set(");
            let labels = labels.trim_end_matches(')').split("','");
            let labels = labels.map(|label| label.trim_matches('\'').replace("''", "'"));
            Generator::OneOf(labels.collect())
        }
        TypeCategory::Text => {
            let max = sizes.first().and_then(|size| u16::try_from(*size).ok());
            text(&words, relation.name.as_str(), max)
        }
        TypeCategory::DateTime => time(&words, base, today),
        TypeCategory::Uuid => Generator::Uuid,
        TypeCategory::Json => Generator::Json,
        TypeCategory::Network => Generator::IpAddress,
        TypeCategory::Interval => one_of(&["15 minutes", "1 hour", "8 hours", "1 day", "7 days"]),
        TypeCategory::Array => one_of(&["{}"]),
        TypeCategory::Binary if base == "bit" => {
            Generator::Pattern(format!("[01]{{{}}}", first.unwrap_or(1)))
        }
        TypeCategory::Binary if base != "bytea" => Generator::Pattern(format!(
            "0x([0-9a-f]{{2}}){{{}}}",
            first.unwrap_or(8).min(8)
        )),
        TypeCategory::Binary => Generator::Pattern(r"\\x([0-9a-f]{2}){8}".into()),
        TypeCategory::Xml => one_of(&["<a/>", "<a>1</a>"]),
        // SQLite takes anything there.
        TypeCategory::Other if type_name.is_empty() => text(&words, relation.name.as_str(), None),
        _ if column.nullable => Generator::Null,
        _ => Generator::Default,
    }
}

fn one_of(items: &[&str]) -> Generator {
    Generator::OneOf(items.iter().map(|item| (*item).to_owned()).collect())
}

/// `numeric(10,2)` is `numeric` with 10 and 2.
fn split_type(name: &str) -> (&str, Vec<u32>) {
    let name = name.trim_end_matches(" zerofill");
    let name = name.trim_end_matches(" unsigned");
    let Some((base, rest)) = name.split_once('(') else {
        return (name, Vec::new());
    };
    let sizes = rest.split(')').next().unwrap_or_default().split(',');
    (
        base.trim(),
        sizes.filter_map(|size| size.trim().parse().ok()).collect(),
    )
}

fn number(words: &[&str], base: &str, sizes: &[u32], is_key: bool) -> Generator {
    if is_key {
        return Generator::Sequence { start: 1, step: 1 };
    }
    let has = |any: &[&str]| words.iter().any(|word| any.contains(word));
    let is_whole = matches!(
        base,
        "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" | "year"
    );
    let (min, max, spread): (f64, f64, Spread) = if has(&[
        "price", "amount", "total", "cost", "fee", "salary", "balance",
    ]) {
        let max = if has(&["salary", "balance", "total"]) {
            5000.0
        } else {
            500.0
        };
        (1.0, max, Spread::Low)
    } else if has(&["quantity", "qty", "count"]) {
        (1.0, 20.0, Spread::Low)
    } else if has(&["age"]) {
        (18.0, 90.0, Spread::Even)
    } else if has(&["rating", "stars", "score"]) {
        (1.0, 5.0, Spread::Middle)
    } else if has(&["percent", "percentage", "progress"]) {
        (0.0, 100.0, Spread::Even)
    } else if has(&["year"]) || base == "year" {
        (1990.0, 2025.0, Spread::Even)
    } else if has(&["latitude", "lat"]) {
        (-60.0, 70.0, Spread::Even)
    } else if has(&["longitude", "lng", "lon"]) {
        (-180.0, 180.0, Spread::Even)
    } else if has(&["weight", "stock"]) {
        (0.0, 200.0, Spread::Low)
    } else {
        (0.0, 1000.0, Spread::Even)
    };
    let decimals = match (is_whole, sizes) {
        (true, _) => 0,
        (_, [_, scale]) => u8::try_from(*scale).unwrap_or(2).min(9),
        (_, [_]) => 0,
        _ if has(&["latitude", "lat", "longitude", "lng", "lon"]) => 6,
        _ => 2,
    };
    // What fits into the digits before the point.
    let room = match sizes {
        [digits, rest @ ..] => {
            let whole = digits.saturating_sub(rest.first().copied().unwrap_or(0));
            10_f64.powi(whole.min(18) as i32) - 1.0
        }
        [] => f64::MAX,
    };
    let room = if base == "tinyint" {
        room.min(127.0)
    } else {
        room
    };
    Generator::Number {
        min: min.max(-room),
        max: max.min(room),
        decimals,
        spread,
    }
}

fn text(words: &[&str], table: &str, max: Option<u16>) -> Generator {
    let has = |any: &[&str]| words.iter().any(|word| any.contains(word));
    let table = super::super::tidy_name(table);
    let about = |any: &[&str]| table.split('_').any(|word| any.contains(&word));
    let is_name = has(&["name", "title", "label"]);
    if has(&["email", "mail"]) {
        Generator::Email
    } else if has(&["username", "login", "nickname", "handle"]) || (has(&["user"]) && is_name) {
        Generator::Username
    } else if (has(&["first", "given"]) && is_name) || has(&["firstname", "forename"]) {
        Generator::FirstName
    } else if (has(&["last", "family"]) && is_name) || has(&["lastname", "surname"]) {
        Generator::LastName
    } else if has(&["phone", "mobile", "tel", "telephone", "fax"]) {
        Generator::Phone
    } else if has(&["street", "address", "address1", "line1"]) && !has(&["ip"]) {
        Generator::Street
    } else if has(&["ip"]) {
        Generator::IpAddress
    } else if has(&["city", "town"]) {
        Generator::City
    } else if has(&["zip", "zipcode", "postal", "postcode"]) {
        Generator::PostalCode
    } else if has(&["country"]) {
        match max {
            Some(..=3) => Generator::CountryCode,
            _ if has(&["code"]) => Generator::CountryCode,
            _ => Generator::Country,
        }
    } else if has(&["region", "state", "province"]) && !has(&["status"]) {
        Generator::Region
    } else if has(&[
        "company",
        "organization",
        "organisation",
        "employer",
        "vendor",
        "supplier",
    ]) {
        Generator::Company
    } else if has(&["job", "profession", "occupation", "position"]) {
        Generator::Job
    } else if has(&["color", "colour"]) {
        Generator::Color
    } else if has(&["currency"]) {
        Generator::Currency
    } else if has(&["url", "website", "link", "homepage"]) {
        Generator::Url
    } else if has(&["uuid", "guid"]) {
        Generator::Uuid
    } else if has(&["status"]) {
        one_of(&["new", "active", "paused", "closed"])
    } else if has(&["sku", "code", "number", "reference", "ref"]) {
        let digits = max.map_or(6, |max| max.saturating_sub(3).clamp(1, 6));
        Generator::Pattern(format!("[A-Z]{{2}}-[0-9]{{{digits}}}"))
    } else if is_name
        && about(&[
            "product", "products", "item", "items", "article", "articles",
        ])
    {
        Generator::Product
    } else if is_name
        && about(&[
            "company",
            "companies",
            "supplier",
            "suppliers",
            "organizations",
        ])
    {
        Generator::Company
    } else if is_name && about(&["city", "cities"]) {
        Generator::City
    } else if has(&["name", "fullname", "author", "contact"])
        && (words.len() > 1
            || has(&["author", "contact", "fullname"])
            || about(&[
                "person",
                "people",
                "user",
                "users",
                "customer",
                "customers",
                "employee",
                "employees",
                "member",
                "members",
                "author",
                "authors",
                "contacts",
                "patients",
            ]))
    {
        Generator::FullName
    } else if has(&[
        "description",
        "comment",
        "comments",
        "note",
        "notes",
        "body",
        "text",
        "content",
        "bio",
        "message",
        "summary",
    ]) && max.is_none_or(|max| max >= 80)
    {
        Generator::Sentences { min: 1, max: 3 }
    } else {
        match max {
            Some(max @ ..12) => Generator::Pattern(format!("[a-z]{{1,{}}}", max.max(1))),
            _ => Generator::Words { min: 1, max: 3 },
        }
    }
}

fn time(words: &[&str], base: &str, today: Date) -> Generator {
    let has = |any: &[&str]| words.iter().any(|word| any.contains(word));
    let years = |count: i32| today.saturating_sub(jiff::Span::new().years(count));
    let (from, to) = if has(&["birth", "birthday", "birthdate", "born", "dob"]) {
        (years(80), years(18))
    } else if has(&[
        "due", "expires", "expiry", "until", "deadline", "end", "ends",
    ]) {
        (today, today.saturating_add(jiff::Span::new().years(1)))
    } else {
        (years(2), today)
    };
    match base {
        "date" => Generator::Date { from, to },
        base if base.starts_with("timestamp") || base == "datetime" => {
            Generator::DateTime { from, to }
        }
        _ => Generator::Time,
    }
}

/// Makes a plan meet a check constraint.
fn refine(plan: &mut ColumnPlan, rule: Rule) {
    match (&mut plan.generator, rule) {
        (Generator::Reference { .. } | Generator::Default, _) => {}
        (generator, Rule::OneOf(items)) if !items.is_empty() => {
            *generator = Generator::OneOf(items);
        }
        (generator, Rule::Matches(regex)) => *generator = Generator::Pattern(regex),
        (generator, Rule::Length { min, max }) => {
            let max = max.min(min.saturating_add(20)).max(1);
            if min > 1 || max < 12 {
                *generator = Generator::Pattern(format!("[A-Za-z]{{{},{max}}}", min.max(1)));
            }
        }
        (Generator::Sequence { start, .. }, Rule::Above { limit, .. }) => {
            *start = (*start).max(limit as i64 + 1);
        }
        (
            Generator::Number {
                min, max, decimals, ..
            },
            rule @ (Rule::Above { .. } | Rule::Below { .. }),
        ) => {
            let step = 10_f64.powi(-i32::from(*decimals));
            let width = *max - *min;
            match rule {
                Rule::Above { limit, included } => {
                    *min = min.max(if included { limit } else { limit + step });
                    if *max < *min {
                        *max = *min + width;
                    }
                }
                Rule::Below { limit, included } => {
                    *max = max.min(if included { limit } else { limit - step });
                    if *max < *min {
                        *min = *max - width;
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
}
