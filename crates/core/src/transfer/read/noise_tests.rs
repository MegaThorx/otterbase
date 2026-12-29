//! Files that are broken, cut off, or not what their name says.

use std::io::Write as _;

use super::{
    CsvInput, Encoding, InputFormat, JsonInput, XmlInput, detect, json::find_rows, row_elements,
    sample,
};
use crate::{
    data::delimited::{parse, write_field},
    noise::{Dice, damage, each_seed, garble, jumble},
};

const CSV: &str = "id,name,note\n1,Ann,\"says \"\"hi\"\"\"\n2,\"Bö, b\",\n3,\"two\nlines\",x\n";
const JSON: &str = r#"{"data": {"items": [
    {"id": 1, "name": "Ann", "address": {"city": "Wien", "zip": [1, 2]}},
    {"id": 2, "name": "B\u00f6\ud83e\udda6", "address": null, "more": 1.5e3}
]}}"#;
const LINES: &str = "{\"id\": 1, \"name\": \"Ann\"}\n{\"id\": 2, \"tags\": [\"a\", {}]}\n";
const XML: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<shop><orders>\
    <order id=\"1\"><name>Ann &amp; B&#246;</name><note><![CDATA[a < b]]></note></order>\
    <order id=\"2\"><name/><!-- none --><items><item>1</item><item>2</item></items></order>\
    </orders></shop>\n";

const PIECES: [&str; 40] = [
    "\"",
    "\"\"",
    "'",
    ",",
    ";",
    "\t",
    "|",
    ":",
    "\n",
    "\r\n",
    "\r",
    "\\",
    "\\\"",
    "\\u",
    "\\ud83e",
    "{",
    "}",
    "[",
    "]",
    "null",
    "1e999",
    "-",
    "<",
    ">",
    "</",
    "/>",
    "<order>",
    "</order>",
    "&",
    "&amp;",
    "&#x110000;",
    "<![CDATA[",
    "]]>",
    "<!--",
    "<?xml",
    "<!DOCTYPE a [",
    "é",
    "🦦",
    "\0",
    "\u{feff}",
];

/// A file, how it is called, and how to read it.
fn file(dice: &mut Dice) -> (Vec<u8>, &'static str, InputFormat) {
    let csv = InputFormat::Csv(CsvInput {
        encoding: Encoding((*dice.pick(&Encoding::COMMON)).into()),
        delimiter: *dice.pick(&[',', ';', '\t', '"', 'é', '\n']),
        quote: *dice.pick(&[Some('"'), Some('\''), None, Some(',')]),
        backslash: dice.one_in(2),
        header: dice.one_in(2),
        skip_lines: dice.below(3) as u64,
        nulls: vec![String::new(), "\\N".into()],
    });
    let json = InputFormat::Json(JsonInput {
        path: match dice.below(3) {
            0 => vec!["data".into(), "items".into()],
            1 => vec!["data".into()],
            _ => Vec::new(),
        },
        flatten: dice.one_in(2),
    });
    let xml = InputFormat::Xml(XmlInput {
        row: (*dice.pick(&["shop/orders/order", "order", "", "item", "/"])).into(),
    });
    let text = *dice.pick(&[CSV, JSON, LINES, XML]);
    let text = match dice.below(6) {
        0 => jumble(dice, &PIECES, 40),
        1 => text.to_owned(),
        _ => garble(dice, text, &PIECES),
    };
    let mut bytes = match dice.below(6) {
        0 => text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
        1 => text.encode_utf16().flat_map(u16::to_be_bytes).collect(),
        _ => text.into_bytes(),
    };
    match dice.below(8) {
        0 => bytes.splice(0..0, [0xff, 0xfe]).for_each(drop),
        1 => bytes.splice(0..0, [0xfe, 0xff]).for_each(drop),
        2 => bytes.splice(0..0, [0xef, 0xbb, 0xbf]).for_each(drop),
        3 => bytes.splice(0..0, *b"PK\x03\x04").for_each(drop),
        _ => {}
    }
    if dice.one_in(3) {
        damage(dice, &mut bytes);
    }
    let name = *dice.pick(&[".csv", ".json", ".xml", ".txt", ".jsonl", ".xlsx", ""]);
    let format = match dice.below(3) {
        0 => csv,
        1 => json,
        _ => xml,
    };
    (bytes, name, format)
}

#[test]
fn broken_files_are_read_or_refused() {
    each_seed(1500, file, |(bytes, name, format)| {
        let mut file = tempfile::Builder::new().suffix(name).tempfile().unwrap();
        file.write_all(bytes).unwrap();
        let path = file.path();
        let read = sample(path, format, usize::MAX);
        assert_eq!(read, sample(path, format, usize::MAX));
        if let Ok(read) = read {
            for row in &read.rows {
                row.iter().for_each(drop);
            }
        }
        // Whatever the file seems to be, it can be read that way or not.
        let guessed = detect(path);
        assert_eq!(guessed, detect(path));
        if let Ok(guessed) = guessed {
            let _ = sample(path, &guessed, 100);
        }
        let _ = row_elements(path);
        find_rows(&String::from_utf8_lossy(bytes));
    });
}

#[test]
fn whole_files_are_read() {
    let texts = [
        (CSV, InputFormat::Csv(CsvInput::default()), 3),
        (LINES, InputFormat::Json(JsonInput::default()), 2),
        (
            JSON,
            InputFormat::Json(JsonInput {
                path: vec!["data".into(), "items".into()],
                flatten: true,
            }),
            2,
        ),
        (
            XML,
            InputFormat::Xml(XmlInput {
                row: "shop/orders/order".into(),
            }),
            2,
        ),
    ];
    for (text, format, rows) in texts {
        let read = super::tests::sample_text(text.as_bytes(), &format).unwrap();
        assert_eq!((read.rows.len(), &read.bad), (rows, &Vec::new()), "{text}");
    }
}

/// Deeper than any file is, to see that reading doesn't go as deep.
#[test]
fn deep_files_are_refused() {
    const DEPTH: usize = 200_000;
    let texts = [
        "[".repeat(DEPTH),
        "{\"a\":".repeat(DEPTH),
        format!("{}1{}", "[".repeat(DEPTH), "]".repeat(DEPTH)),
        format!("[{}1{}]", "{\"a\":".repeat(DEPTH), "}".repeat(DEPTH)),
        "<a>".repeat(DEPTH),
        format!("{}1{}", "<a>".repeat(DEPTH), "</a>".repeat(DEPTH)),
        "<!DOCTYPE a [".repeat(DEPTH),
    ];
    let formats = [
        InputFormat::Json(JsonInput::default()),
        InputFormat::Json(JsonInput {
            path: vec!["a".into(), "a".into()],
            flatten: false,
        }),
        InputFormat::Xml(XmlInput { row: "a".into() }),
        InputFormat::Xml(XmlInput { row: "a/a".into() }),
    ];
    for text in &texts {
        let mut file = tempfile::Builder::new().tempfile().unwrap();
        file.write_all(text.as_bytes()).unwrap();
        for format in &formats {
            let _ = sample(file.path(), format, usize::MAX);
        }
        let _ = detect(file.path());
        let _ = row_elements(file.path());
        find_rows(text);
    }
}

#[test]
fn copied_fields_are_the_same_again() {
    let make = |dice: &mut Dice| {
        let delimiter = *dice.pick(&[',', '\t', ';', 'é']);
        let rows: Vec<Vec<String>> = (0..1 + dice.below(4))
            .map(|_| {
                (0..1 + dice.below(4))
                    .map(|_| jumble(dice, &PIECES, 4))
                    .collect()
            })
            .collect();
        (delimiter, rows, dice.one_in(3))
    };
    each_seed(3000, make, |(delimiter, rows, force)| {
        let mut text = String::new();
        for row in rows {
            for (ix, field) in row.iter().enumerate() {
                if ix > 0 {
                    text.push(*delimiter);
                }
                // A line with nothing on it would be no row.
                let is_alone = row.len() == 1 && field.is_empty();
                write_field(&mut text, field, *delimiter, *force || is_alone);
            }
            text.push('\n');
        }
        let read: Vec<Vec<String>> = parse(&text, *delimiter)
            .into_iter()
            .map(|row| row.into_iter().map(|field| field.text).collect())
            .collect();
        assert_eq!(&read, rows, "{text:?}");
    });
}

#[test]
fn any_copied_text_has_rows() {
    let make = |dice: &mut Dice| {
        (
            jumble(dice, &PIECES, 30),
            *dice.pick(&[',', '\t', '"', '\n']),
        )
    };
    each_seed(3000, make, |(text, delimiter)| {
        let rows = parse(text, *delimiter);
        let fields: usize = rows.iter().flatten().map(|field| field.text.len()).sum();
        assert!(fields <= text.len() && rows.len() <= text.len());
    });
}
