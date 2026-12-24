//! Where the database is: a file, or nowhere but in memory.

use std::path::{Path, PathBuf};

use percent_encoding::percent_decode_str;

pub(super) use crate::params::file_options::{
    ATTACH, BUSY_TIMEOUT, DEFAULT_BUSY_TIMEOUT, FOREIGN_KEYS, IMMUTABLE,
};
use crate::{ConnectError, ConnectionParams, Credentials};

/// Endings that people give to databases.
pub(super) const ENDINGS: [&str; 8] = [
    "db", "sqlite", "sqlite3", "db3", "sl3", "s3db", "gpkg", "mbtiles",
];

const SCHEMES: [&str; 3] = ["sqlite", "sqlite3", "file"];

/// What stands behind the scheme.
fn behind_scheme(text: &str) -> Option<&str> {
    let text = match text.get(..5) {
        Some(start) if start.eq_ignore_ascii_case("jdbc:") => &text[5..],
        _ => text,
    };
    let (scheme, rest) = text.split_once(':')?;
    let is_known = SCHEMES
        .iter()
        .any(|other| scheme.eq_ignore_ascii_case(other));
    is_known.then_some(rest)
}

fn is_path(text: &str) -> bool {
    let starts = ["/", "./", "../", "~/"]
        .iter()
        .any(|start| text.starts_with(start));
    let ending = Path::new(text)
        .extension()
        .and_then(|ending| ending.to_str());
    let is_usual = ending.is_some_and(|ending| {
        ENDINGS
            .iter()
            .any(|other| ending.eq_ignore_ascii_case(other))
    });
    !text.contains(['\n', '\0'])
        && !text.contains("://")
        && (starts && !text.ends_with('/') || is_usual)
}

/// Without what surrounds it in a shell or a source file.
fn strip(text: &str) -> &str {
    let text = text.trim();
    let inner = ['"', '\'', '`'].into_iter().find_map(|quote| {
        let inner = text.strip_prefix(quote)?;
        inner.strip_suffix(quote)
    });
    inner.unwrap_or(text).trim()
}

/// Whether this looks like one of the forms [`parse`] reads. Never looks at
/// the disk.
pub(super) fn recognizes(text: &str) -> bool {
    let text = strip(text);
    behind_scheme(text).is_some() || text == ConnectionParams::IN_MEMORY || is_path(text)
}

/// The path from the root, so that it means the same tomorrow.
pub(super) fn absolute(path: &str) -> Result<String, ConnectError> {
    let invalid = || ConnectError::invalid("This isn't the path of a file.");
    let path = match path.strip_prefix("~/") {
        Some(rest) => std::env::home_dir().ok_or_else(invalid)?.join(rest),
        None => PathBuf::from(path),
    };
    let path = std::path::absolute(path).map_err(|_| invalid())?;
    path.into_os_string().into_string().map_err(|_| {
        ConnectError::unsupported("The path has letters that aren't Unicode, which can't be saved.")
    })
}

/// Windows writes `sqlite:///C:/shop.db`, where the last slash isn't a part of
/// the path.
fn with_drive(path: &str) -> &str {
    match path.as_bytes() {
        [b'/', drive, b':', ..] if drive.is_ascii_alphabetic() => &path[1..],
        _ => path,
    }
}

/// Reads `sqlite:///folder/file.db?mode=ro`, `file:…`, `jdbc:sqlite:…`, or a
/// plain path.
pub(super) fn parse(text: &str) -> Result<(ConnectionParams, Credentials), ConnectError> {
    let text = strip(text);
    let mut params = ConnectionParams {
        driver: "sqlite".into(),
        ..ConnectionParams::default()
    };
    let Some(rest) = behind_scheme(text) else {
        params.file = match text {
            ConnectionParams::IN_MEMORY => text.into(),
            path => absolute(path)?,
        };
        return Ok((params, Credentials::default()));
    };
    let decode = |text: &str| match percent_decode_str(text).decode_utf8() {
        Ok(text) if !text.contains('\0') => Ok(text.into_owned()),
        _ => Err(ConnectError::invalid(
            "The URL has a wrong escape, such as %zz.",
        )),
    };
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let path = path.strip_prefix("//").unwrap_or(path);
    let path = path
        .strip_prefix("localhost/")
        .map_or(path.into(), |path| format!("/{path}"));
    let mut path = decode(&path)?;
    if cfg!(windows) {
        path = with_drive(&path).to_owned();
    }
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let (key, value) = (decode(key)?, decode(value)?);
        let is_on = !matches!(
            value.to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        );
        let mut option = |name: &str, value: &str| {
            params.options.insert(name.into(), value.into());
        };
        match key.to_ascii_lowercase().trim_start_matches('_') {
            "mode" => match value.as_str() {
                "ro" => params.read_only = true,
                "memory" => path = ConnectionParams::IN_MEMORY.into(),
                // Even `rwc` doesn't create anything: a name with a mistake
                // in it would become an empty file.
                _ => {}
            },
            "immutable" if is_on => {
                params.read_only = true;
                option(IMMUTABLE, "true");
            }
            "foreign_keys" | "fk" if !is_on => option(FOREIGN_KEYS, "off"),
            "busy_timeout" | "timeout" => {
                let time: u32 = value.parse().map_err(|_| {
                    ConnectError::invalid("The busy timeout in the URL has to be a number.")
                })?;
                // Everybody else counts milliseconds.
                option(BUSY_TIMEOUT, &time.div_ceil(1000).to_string());
            }
            "attach" => {
                let (name, file) = value.split_once('=').ok_or_else(|| {
                    ConnectError::invalid("Write attached databases as attach=name%3Dpath.")
                })?;
                option(&format!("{ATTACH}{name}"), &absolute(file)?);
            }
            "key" | "hexkey" | "cipher" => return Err(encrypted()),
            // Hints for one library or another, such as `cache`.
            _ => {}
        }
    }
    params.file = match path.as_str() {
        "" | ConnectionParams::IN_MEMORY => ConnectionParams::IN_MEMORY.into(),
        path => absolute(path)?,
    };
    Ok((params, Credentials::default()))
}

pub(super) fn encrypted() -> ConnectError {
    ConnectError::unsupported("Encrypted databases, such as those of SQLCipher, can't be opened.")
}

/// Attached databases by name, with their files.
pub(super) fn attached(params: &ConnectionParams) -> impl Iterator<Item = (&str, &str)> {
    params.options.iter().filter_map(|(key, file)| {
        let name = key.strip_prefix(ATTACH)?;
        Some((name, file.as_str()))
    })
}

/// How SQLite wants a path with settings: `file:/a%20b?immutable=1`.
pub(super) fn uri(path: &str, settings: &str) -> String {
    let mut uri = String::from("file:");
    for byte in path.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                uri.push(byte.into());
            }
            _ => uri.push_str(&format!("%{byte:02X}")),
        }
    }
    format!("{uri}?{settings}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> ConnectionParams {
        assert!(recognizes(text), "{text}");
        parse(text).unwrap().0
    }

    /// With the drive that Windows puts before it.
    fn full(path: &str) -> String {
        absolute(path).unwrap()
    }

    #[test]
    fn windows_has_drives() {
        for (path, wanted) in [
            ("/C:/a.db", "C:/a.db"),
            ("/a:b", "a:b"),
            ("/ab:/c", "/ab:/c"),
        ] {
            assert_eq!(with_drive(path), wanted);
        }
        if cfg!(windows) {
            for text in ["sqlite:///C:/a%20b.db", "C:\\a b.db", "file:///c:/a%20b.db"] {
                let file = read(text).file;
                assert!(file.eq_ignore_ascii_case("C:\\a b.db"), "{text}: {file}");
            }
        }
    }

    #[test]
    fn reads_every_usual_form() {
        for text in [
            "sqlite:///data/my%20shop.db",
            "sqlite:/data/my shop.db",
            "file:///data/my%20shop.db",
            "file://localhost/data/my%20shop.db",
            "jdbc:sqlite:/data/my shop.db",
            "'/data/my shop.db'",
            "SQLite:///data/my%20shop.db?cache=shared&mode=rwc",
        ] {
            let params = read(text);
            assert_eq!(params.file, full("/data/my shop.db"), "{text}");
            assert_eq!(params.driver, "sqlite");
            assert!(!params.read_only && params.options.is_empty(), "{text}");
        }
        for text in [
            "sqlite::memory:",
            "sqlite://",
            ":memory:",
            "file:x?mode=memory",
        ] {
            assert_eq!(read(text).file, ":memory:", "{text}");
        }
        let relative = std::env::current_dir().unwrap().join("shop.db");
        assert_eq!(read("shop.db").file, relative.to_str().unwrap());
        assert_eq!(read("sqlite://shop.db").file, relative.to_str().unwrap());
    }

    #[test]
    fn reads_settings() {
        let params = read(
            "sqlite:///a.db?mode=ro&foreign_keys=off&busy_timeout=2500&attach=old%3D/b.db&immutable=1",
        );
        assert!(params.read_only);
        let options: Vec<_> = params
            .options
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        assert_eq!(
            options,
            [
                &*format!("attach:old={}", full("/b.db")),
                "busy_timeout=3",
                "foreign_keys=off",
                "immutable=true"
            ]
        );
        let file = full("/b.db");
        assert_eq!(attached(&params).collect::<Vec<_>>(), [("old", &*file)]);
        assert!(parse("sqlite:///a.db?key=secret").is_err());
    }

    #[test]
    fn leaves_other_text_alone() {
        for text in [
            "postgres://a/b.db",
            "host=localhost dbname=a",
            "select 1",
            "/a/folder/",
            "",
            "https://example.com/a.db",
        ] {
            assert!(!recognizes(text), "{text}");
        }
        assert_eq!(
            uri("/a b?#%.db", "mode=ro"),
            "file:/a%20b%3F%23%25.db?mode=ro"
        );
    }
}
