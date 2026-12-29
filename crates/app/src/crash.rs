//! Leaves a report on disk when Otterbase panics, so that there is something
//! to attach to an issue. Nothing is ever sent anywhere.
//!
//! The hook runs while the program dies. It must not panic itself, which
//! would end the program at once, so nothing here unwraps or cuts a text
//! where it may not be cut.

use std::{
    backtrace::Backtrace,
    borrow::Cow,
    fmt::Write as _,
    fs,
    ops::Range,
    panic::PanicHookInfo,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use otterbase_core::{dialect, driver, parse_url, private};

/// The newest stay, so the folder can't grow.
pub const KEPT: usize = 10;
/// Where bugs are reported.
pub const ISSUES: &str = "https://github.com/MegaThorx/otterbase/issues";

const HIDDEN: &str = "***";
const PREFIX: &str = "crash-";
const SUFFIX: &str = ".txt";
/// A message can hold a whole script.
const LONGEST_MESSAGE: usize = 8 * 1024;
/// With everything else, a report still fits into an issue.
const LONGEST_TRACE: usize = 40 * 1024;
/// Shorter ones would be found in every other word.
const SHORTEST_SECRET: usize = 4;

/// The folder of the reports, inside the one for everything else.
pub fn folder() -> Option<PathBuf> {
    Some(otterbase_store::data_dir()?.join("crashes"))
}

/// Call it first thing. From then on, every panic on any thread leaves a
/// report, and is then printed as before.
pub fn install() {
    // Measuring leaves nothing behind.
    if std::env::args_os().any(|arg| arg == "--bench") {
        return;
    }
    if let Some(folder) = folder() {
        install_in(folder, secrets_at_start());
    }
}

fn install_in(folder: PathBuf, secrets: Vec<String>) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = write(&folder, &report(info, &secrets));
        previous(info);
    }));
}

/// Passwords this run was started with. They are only ever compared with
/// what a report would say.
fn secrets_at_start() -> Vec<String> {
    let mut secrets = Vec::new();
    let args = std::env::args_os().skip(1);
    let mut urls = args
        .filter_map(|arg| arg.into_string().ok())
        .collect::<Vec<_>>();
    urls.extend(std::env::var("OTTERBASE_URL"));
    secrets.extend(std::env::var("OTTERBASE_PASSWORD"));
    for url in urls {
        // As it was written, which may be encoded, and as it is meant.
        let hidden = spans(&url);
        secrets.extend(
            hidden
                .iter()
                .filter_map(|span| url.get(span.clone()).map(String::from)),
        );
        if let Ok((_, credentials)) = parse_url(&url) {
            let passwords = [credentials.password, credentials.key_passphrase];
            secrets.extend(passwords.iter().flatten().map(|it| it.reveal().to_owned()));
        }
    }
    secrets.retain(|secret| secret.len() >= SHORTEST_SECRET && secret != HIDDEN);
    secrets
}

/// Only for trying it in the real window, which the shipped app can't do.
#[cfg(feature = "driver")]
pub fn panic_if_asked() {
    if let Ok(message) = std::env::var("OTTERBASE_DRIVER_PANIC") {
        panic!("{message}");
    }
}

fn report(info: &PanicHookInfo, secrets: &[String]) -> String {
    let thread = std::thread::current();
    let message = info.payload_as_str().unwrap_or("(no message)");
    let location = info.location().map(|at| at.to_string());
    compose(
        &jiff::Timestamp::now().to_string(),
        thread.name().unwrap_or("(no name)"),
        location.as_deref().unwrap_or("(unknown)"),
        message,
        &Backtrace::force_capture().to_string(),
        secrets,
    )
}

/// The text of a report. Neither arguments nor the environment are part of
/// it, and the message loses what looks like a password.
fn compose(
    time: &str,
    thread: &str,
    location: &str,
    message: &str,
    trace: &str,
    secrets: &[String],
) -> String {
    let (system, machine) = (std::env::consts::OS, std::env::consts::ARCH);
    // Cut afterwards: half a URL would no longer look like one.
    let message = redact(message, secrets);
    let message = start(&message, LONGEST_MESSAGE);
    let mut text = String::new();
    let _ = writeln!(text, "Otterbase closed unexpectedly.\n");
    let _ = writeln!(text, "Version: {}", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(text, "System: {system} {machine}");
    let _ = writeln!(text, "Time: {time}");
    let _ = writeln!(text, "Thread: {thread}");
    let _ = writeln!(text, "Location: {location}");
    let _ = writeln!(text, "Message: {message}\n");
    let _ = writeln!(
        text,
        "Passwords are replaced by {HIDDEN}. The message can still name tables or hold SQL, so \
         read it before you share it.\n"
    );
    let _ = writeln!(text, "Backtrace:");
    let _ = writeln!(text, "{}", start(trace, LONGEST_TRACE).trim_end());
    text
}

/// The first `longest` bytes, or a few less, as a letter is never cut.
fn start(text: &str, longest: usize) -> &str {
    let mut end = longest.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or(text)
}

/// Writes it into a file of its own and deletes the oldest ones.
fn write(folder: &Path, report: &str) -> std::io::Result<PathBuf> {
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    private::make_folder(folder)?;
    // Sorted by name is sorted by time. Two threads can panic at once.
    let time = jiff::Timestamp::now().as_millisecond().max(0);
    let (process, count) = (std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
    let name = format!("{PREFIX}{time:013}-{process}-{count}{SUFFIX}");
    let path = folder.join(name);
    private::write_private(&path, report.as_bytes())?;
    prune(folder);
    Ok(path)
}

/// The names of the reports, the oldest first.
fn names(folder: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let names = entries.filter_map(|entry| entry.ok()?.file_name().into_string().ok());
    let mut names = names
        .filter(|name| name.starts_with(PREFIX) && name.ends_with(SUFFIX))
        .collect::<Vec<_>>();
    names.sort();
    names
}

fn prune(folder: &Path) {
    let names = names(folder);
    for name in names.iter().rev().skip(KEPT) {
        let _ = fs::remove_file(folder.join(name));
    }
}

/// What the last run that panicked left on disk.
#[derive(Clone, Debug)]
pub struct Found {
    /// Of its latest report. Later reports have greater names.
    pub name: String,
    /// Its first report, which is the cause of the others.
    pub path: PathBuf,
    /// A few of its reports, the first one first.
    pub text: String,
}

/// How many reports of one run are shown. A panic on one thread often makes
/// those panic that wait for it.
const SHOWN: usize = 3;

/// The reports of the run that panicked last, if its latest is newer than the
/// one called `told`. Reads the disk, so not on the interface thread.
pub fn newest_after(folder: &Path, told: Option<&str>) -> Option<Found> {
    let mut names = names(folder);
    let name = names.pop()?;
    if told.is_some_and(|told| name.as_str() <= told) {
        return None;
    }
    // `crash-TIME-PROCESS-COUNT.txt`
    let run = name.split('-').nth(2)?.to_owned();
    let is_new = |other: &String| told.is_none_or(|told| other.as_str() > told);
    names.retain(|other| other.split('-').nth(2) == Some(&run) && is_new(other));
    names.push(name.clone());
    let mut texts = Vec::new();
    for name in names.iter().take(SHOWN) {
        let text = fs::read(folder.join(name)).ok()?;
        texts.push(String::from_utf8_lossy(&text).trim_end().to_owned());
    }
    Some(Found {
        name,
        path: folder.join(names.first()?),
        text: texts.join("\n\n\n") + "\n",
    })
}

/// The text without what looks like a password: in URLs, behind words like
/// `password`, in SQL that sets one, and wherever one stands that this run was
/// started with. It rather hides too much.
pub fn redact(text: &str, secrets: &[String]) -> String {
    let mut text = Cow::Borrowed(text);
    for secret in secrets {
        if secret.len() >= SHORTEST_SECRET && text.contains(secret.as_str()) {
            text = Cow::Owned(text.replace(secret.as_str(), HIDDEN));
        }
    }
    // The message may be SQL, or quote some.
    let text = match driver::ALL.first() {
        Some(driver) => dialect::redact(&text, driver.dialect().lex_rules()),
        None => Cow::Borrowed(&*text),
    };
    let mut out = String::new();
    let mut copied = 0;
    for span in spans(&text) {
        // Hidden before, with its quotes.
        let is_hidden = matches!(text.get(span.clone()), Some("***" | "'***'"));
        if !is_hidden
            && span.start >= copied
            && let Some(kept) = text.get(copied..span.start)
        {
            out.push_str(kept);
            out.push_str(HIDDEN);
            copied = span.end;
        }
    }
    out.push_str(text.get(copied..).unwrap_or_default());
    out
}

/// Where passwords are in a text that may be anything, in order. All of them
/// start and end next to an ASCII character or at an end of the text.
fn spans(text: &str) -> Vec<Range<usize>> {
    let mut spans = Vec::new();
    let bytes = text.as_bytes();
    // `scheme://user:password@host`. The password may hold anything but
    // white space, so it goes up to the last `@`.
    for (at, separator) in text.match_indices("://") {
        let start = at + separator.len();
        let rest = bytes.get(start..).unwrap_or_default();
        let end = rest.iter().position(|byte| {
            byte.is_ascii_whitespace() || matches!(byte, b'\'' | b'"' | b'`' | b'<' | b'>')
        });
        let rest = rest.get(..end.unwrap_or(rest.len())).unwrap_or_default();
        let host = rest.iter().rposition(|byte| *byte == b'@');
        let colon = rest.iter().position(|byte| *byte == b':');
        if let (Some(host), Some(colon)) = (host, colon)
            && colon < host
        {
            spans.push(start + colon + 1..start + host);
        }
    }
    // `password=x`, `"password": "x"`, `PGPASSWORD=x`, `password 'x'`.
    let lower = text.to_ascii_lowercase();
    for key in ["password", "passwd", "pwd", "passphrase", "identified by"] {
        for (at, _) in lower.match_indices(key) {
            let mut start = at + key.len();
            // The quote that ends the key itself.
            if matches!(bytes.get(start), Some(b'"' | b'\'')) {
                start += 1;
            }
            start += blanks(bytes, start);
            let is_assigned = matches!(bytes.get(start), Some(b'=' | b':'));
            if is_assigned {
                start += 1;
                start += blanks(bytes, start);
            }
            let rest = bytes.get(start..).unwrap_or_default();
            let end = match rest.first() {
                Some(quote @ (b'"' | b'\'')) => {
                    let inner = rest.get(1..).unwrap_or_default();
                    let end = inner.iter().position(|byte| byte == quote);
                    end.map_or(rest.len(), |end| end + 2)
                }
                // Words follow the key all the time: "password authentication failed".
                _ if !is_assigned => continue,
                _ => {
                    let end = rest.iter().position(|byte| {
                        byte.is_ascii_whitespace()
                            || matches!(byte, b'&' | b',' | b';' | b')' | b'}' | b'"' | b'\'')
                    });
                    end.unwrap_or(rest.len())
                }
            };
            if end > 0 {
                spans.push(start..start + end);
            }
        }
    }
    spans.sort_by_key(|span| span.start);
    spans
}

fn blanks(bytes: &[u8], from: usize) -> usize {
    let rest = bytes.get(from..).unwrap_or_default();
    let blanks = rest.iter().take_while(|byte| matches!(byte, b' ' | b'\t'));
    blanks.count()
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    /// Set for a test that runs itself again to panic there. Names the folder.
    const CHILD: &str = "OTTERBASE_TEST_CHILD";

    fn clean(text: &str) -> String {
        redact(text, &[])
    }

    #[test]
    fn passwords_leave_a_message() {
        for (message, safe) in [
            (
                "index out of bounds: the len is 3",
                "index out of bounds: the len is 3",
            ),
            (
                "can't reach postgres://otter:hunter2@db.example.com:5432/shop",
                "can't reach postgres://otter:***@db.example.com:5432/shop",
            ),
            (
                "mysql://root:a/b@c:d@h/x?ssl=1",
                "mysql://root:***@h/x?ssl=1",
            ),
            (
                "see https://example.com:8080/a for more",
                "see https://example.com:8080/a for more",
            ),
            ("postgres://otter@db/shop", "postgres://otter@db/shop"),
            (
                "host=h password=hunter2 user=u",
                "host=h password=*** user=u",
            ),
            (
                "host=h password = 'hun ter2' user=u",
                "host=h password = '***' user=u",
            ),
            (
                r#"{"user":"u","password":"hun,ter2"}"#,
                r#"{"user":"u","password":***}"#,
            ),
            (
                "PGPASSWORD=hunter2 pg_dump failed",
                "PGPASSWORD=*** pg_dump failed",
            ),
            ("MYSQL_PWD: hunter2", "MYSQL_PWD: ***"),
            ("url?a=1&password=hunter2&b=2", "url?a=1&password=***&b=2"),
            (
                "password authentication failed for user \"otter\"",
                "password authentication failed for user \"otter\"",
            ),
            (
                "alter role a password 'hunter2' login",
                "alter role a password '***' login",
            ),
            (
                "create user a identified by \"hunter2\"",
                "create user a identified by ***",
            ),
            ("Passphrase: é🦦é end", "Passphrase: *** end"),
            ("password=", "password="),
        ] {
            assert_eq!(clean(message), safe, "{message}");
            assert!(!clean(message).contains("hunter2"));
        }
    }

    #[test]
    fn what_the_run_was_started_with_is_hidden_anywhere() {
        let secrets = ["s3cr3t-of-the-run".to_owned(), "abc".to_owned()];
        let safe = redact("thread saw [s3cr3t-of-the-run] in abc", &secrets);
        // Too short a word would take every other one with it.
        assert_eq!(safe, "thread saw [***] in abc");
    }

    #[test]
    fn any_text_can_be_cleaned() {
        // A panic in the hook would end the program without a report.
        const PIECES: [&str; 24] = [
            "://",
            "@",
            ":",
            "password",
            "PWD",
            "=",
            "'",
            "\"",
            " ",
            "é",
            "🦦",
            "/",
            "$$",
            "--",
            "/*",
            "*/",
            "identified by",
            "\n",
            "a",
            ";",
            "\\",
            "`",
            "passphrase:",
            "\0",
        ];
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        for _ in 0..20_000 {
            let mut text = String::new();
            for _ in 0..12 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                text.push_str(PIECES[(seed % PIECES.len() as u64) as usize]);
            }
            let report = compose("now", "main", "here", &text, "trace", &["🦦é://".into()]);
            assert!(report.contains("Backtrace:"));
        }
        // A password where the message is cut.
        let filler = "a ".repeat(LONGEST_MESSAGE / 2 - 12);
        let cut = format!("{filler}postgres://otter:hunter2-hunter2@db/shop and river-stone");
        let report = compose(
            "now",
            "main",
            "here",
            &cut,
            "trace",
            &["river-stone".into()],
        );
        assert!(
            !report.contains("hunter2") && !report.contains("river"),
            "{report}"
        );
        // Cut in the middle of a letter.
        let long = "🦦".repeat(LONGEST_MESSAGE);
        assert!(compose("now", "main", "here", &long, &long, &[]).len() < 60 * 1024);
    }

    #[test]
    fn a_report_says_what_happened_and_no_password() {
        let secrets = ["hunter2".to_owned()];
        let message = "no answer from postgres://otter:hunter2@db/shop, hunter2";
        let trace = "0: otterbase::main";
        let report = compose(
            "2026-12-29T10:00:00Z",
            "main",
            "a.rs:1:2",
            message,
            trace,
            &secrets,
        );
        assert!(report.contains(concat!("Version: ", env!("CARGO_PKG_VERSION"))));
        assert!(report.contains(std::env::consts::OS) && report.contains(std::env::consts::ARCH));
        assert!(report.contains("Time: 2026-12-29T10:00:00Z"));
        assert!(report.contains("Thread: main\nLocation: a.rs:1:2\n"));
        assert!(report.contains("Message: no answer from postgres://otter:***@db/shop, ***\n"));
        assert!(report.ends_with("Backtrace:\n0: otterbase::main\n"));
        assert!(!report.contains("hunter2"));
    }

    #[test]
    fn only_the_newest_reports_are_kept() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().join("deep").join("crashes");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("notes.txt"), "mine").unwrap();
        fs::write(folder.join("crash-0000000000001-1-0.txt"), "old").unwrap();
        let mut paths = Vec::new();
        for ix in 0..KEPT + 3 {
            paths.push(write(&folder, &format!("report {ix}")).unwrap());
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let left = names(&folder);
        assert_eq!(left.len(), KEPT);
        assert!(!folder.join("crash-0000000000001-1-0.txt").exists());
        // What isn't a report is nobody's to delete.
        assert!(folder.join("notes.txt").exists());
        let kept = paths.split_off(3);
        assert!(paths.iter().all(|path| !path.exists()));
        assert!(kept.iter().all(|path| path.exists()));

        // All of these are of one run, so the first ones are shown.
        let newest = newest_after(&folder, None).unwrap();
        assert_eq!(newest.text, "report 3\n\n\nreport 4\n\n\nreport 5\n");
        assert_eq!(Some(&newest.path), kept.first());
        assert_eq!(Some(folder.join(&newest.name)), kept.last().cloned());
        assert!(newest_after(&folder, Some(&newest.name)).is_none());
        let after = newest_after(&folder, Some(&left[KEPT - 2])).unwrap();
        assert_eq!(after.text, format!("report {}\n", KEPT + 2));
        assert!(newest_after(&folder.join("missing"), None).is_none());
    }

    #[test]
    fn reports_of_an_earlier_run_are_left_out() {
        let folder = tempfile::tempdir().unwrap();
        for (name, text) in [
            ("crash-0000000000001-7-0.txt", "old"),
            ("crash-0000000000002-8-0.txt", "cause\n"),
            ("crash-0000000000003-8-1.txt", "what followed\n"),
        ] {
            fs::write(folder.path().join(name), text).unwrap();
        }
        let found = newest_after(folder.path(), None).unwrap();
        assert_eq!(found.name, "crash-0000000000003-8-1.txt");
        assert_eq!(
            found.path,
            folder.path().join("crash-0000000000002-8-0.txt")
        );
        assert_eq!(found.text, "cause\n\n\nwhat followed\n");
    }

    #[cfg(unix)]
    #[test]
    fn nobody_else_can_read_a_report() {
        use std::os::unix::fs::PermissionsExt as _;
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().join("crashes");
        let path = write(&folder, "report").unwrap();
        assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o077, 0);
        assert_eq!(
            fs::metadata(folder).unwrap().permissions().mode() & 0o077,
            0
        );
    }

    #[test]
    fn a_panic_leaves_a_report() {
        if let Some(folder) = std::env::var_os(CHILD) {
            install_in(folder.into(), vec!["river-stone".into()]);
            let work = || panic!("lost postgres://otter:hunter2@db/shop and river-stone");
            let thread = std::thread::Builder::new().name("otterbase-test".into());
            let _ = thread.spawn(work).unwrap().join();
            // Even a second one, on this thread.
            panic!("password=hunter2");
        }
        let folder = tempfile::tempdir().unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "crash::tests::a_panic_leaves_a_report",
                "--exact",
                "--nocapture",
            ])
            .env(CHILD, folder.path())
            .output()
            .unwrap();
        assert!(!output.status.success());
        // What was printed before is still printed.
        let printed = String::from_utf8_lossy(&output.stderr);
        assert!(printed.contains("panicked at"), "{printed}");
        let names = names(folder.path());
        assert_eq!(names.len(), 2, "{printed}");
        let first = fs::read_to_string(folder.path().join(&names[0])).unwrap();
        assert!(first.contains("Thread: otterbase-test\n"), "{first}");
        assert!(
            first.contains("Location: crates/app/src/crash.rs:") || cfg!(windows),
            "{first}"
        );
        assert!(
            first.contains("Message: lost postgres://otter:***@db/shop and ***\n"),
            "{first}"
        );
        assert!(first.contains("a_panic_leaves_a_report"), "{first}");
        let second = fs::read_to_string(folder.path().join(&names[1])).unwrap();
        assert!(second.contains("Message: password=***\n"), "{second}");
        assert!(!first.contains("hunter2") && !second.contains("hunter2"));
    }
}
