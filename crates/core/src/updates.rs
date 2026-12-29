//! Whether there is a newer release, for those who want to know. One question
//! to GitHub, which learns nothing but the version that asks. Nothing is ever
//! downloaded or installed.

use std::{fmt, time::Duration};

use serde::Deserialize;
use ureq::{Agent, http::StatusCode};

/// The list of releases. The newest of all is asked for elsewhere, but that
/// leaves out the pre-releases, which all versions below 1.0 are.
pub const RELEASES: &str = "https://api.github.com/repos/MegaThorx/otterbase/releases?per_page=20";
/// A day, in seconds. Nobody is asked more often by themselves.
pub const DAY: u64 = 24 * 60 * 60;

const NAME: &str = concat!("otterbase/", env!("CARGO_PKG_VERSION"));
const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BYTES: u64 = 2 << 20;

/// A version such as 0.1.10: numbers with dots between them.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(Vec<u64>);

impl Version {
    /// The one of this program.
    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Self(Vec::new()))
    }

    /// With or without a `v` in front. Nothing for whatever else there is,
    /// such as `1.0.0-beta`.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix(['v', 'V']).unwrap_or(text);
        let numbers = text.split('.').map(|part| {
            let is_number = !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
            is_number.then(|| part.parse::<u64>().ok())?
        });
        let mut numbers = numbers.collect::<Option<Vec<_>>>()?;
        if numbers.len() > 4 {
            return None;
        }
        // 1.0 is 1.0.0.
        while numbers.last() == Some(&0) {
            numbers.pop();
        }
        Some(Self(numbers))
    }

    /// Where its release is described. Made here, so that no answer of a
    /// server decides what is opened.
    pub fn page(&self) -> String {
        format!("https://github.com/MegaThorx/otterbase/releases/tag/v{self}")
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // As it is written in a tag: three numbers at least.
        let count = self.0.len().max(3);
        for ix in 0..count {
            if ix > 0 {
                f.write_str(".")?;
            }
            write!(f, "{}", self.0.get(ix).copied().unwrap_or(0))?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
}

/// The newest release in an answer to [`RELEASES`], if there is one. Drafts
/// and tags that aren't versions don't count.
pub fn newest(answer: &str) -> Result<Option<Version>, String> {
    let releases: Vec<Release> =
        serde_json::from_str(answer).map_err(|_| "The answer wasn't a list of releases.")?;
    let versions = releases
        .iter()
        .filter(|release| !release.draft)
        .filter_map(|release| Version::parse(&release.tag_name));
    Ok(versions.max())
}

/// Whether it is time to ask again. `last` and `now` are seconds since 1970.
/// A clock that was set back doesn't keep it from asking forever.
pub fn is_due(last: Option<u64>, now: u64) -> bool {
    last.is_none_or(|last| last > now || now - last >= DAY)
}

/// Asks for the releases. This waits for the network and reads the system's
/// certificates, so it doesn't belong on the thread of the interface.
pub fn fetch(address: &str) -> Result<String, String> {
    let agent: Agent = Agent::config_builder()
        .tls_config(crate::geo::tiles::tls())
        .user_agent(NAME)
        .timeout_global(Some(TIMEOUT))
        .http_status_as_error(false)
        // Never to another place than the one that was asked.
        .max_redirects(0)
        .build()
        .into();
    let mut response = agent
        .get(address)
        .call()
        .map_err(|error| error.to_string())?;
    let status = response.status();
    if status != StatusCode::OK {
        return Err(format!("The server answered with {status}."));
    }
    let body = response.body_mut().with_config().limit(MAX_BYTES);
    body.read_to_string().map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead as _, BufReader, Write as _},
        net::TcpListener,
        sync::{Arc, Mutex},
    };

    use super::*;

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn versions_are_numbers() {
        assert!(version("0.1.10") > version("0.1.9"));
        assert!(version("v0.2.0") > version("0.1.99"));
        assert!(version("1.0.0") > version("0.99.99"));
        assert_eq!(version("v1.2.3"), version("1.2.3"));
        assert_eq!(version("1.0"), version("1.0.0"));
        assert!(version("1.0.1") > version("1.0"));
        assert_eq!(version(" v0.1.1\n").to_string(), "0.1.1");
        assert_eq!(version("2").to_string(), "2.0.0");
        for wrong in [
            "",
            "v",
            "1.",
            ".1",
            "1..2",
            "1.0.0-beta",
            "1.0.0+7",
            "latest",
            "1.-2",
            "+1.2",
            "1.2.3.4.5",
            "99999999999999999999999.1",
        ] {
            assert_eq!(Version::parse(wrong), None, "{wrong}");
        }
        assert_eq!(Version::current().to_string(), env!("CARGO_PKG_VERSION"));
        assert_eq!(
            version("v0.1.2").page(),
            "https://github.com/MegaThorx/otterbase/releases/tag/v0.1.2"
        );
    }

    #[test]
    fn finds_the_newest_release() {
        // As GitHub sends them: the latest first, which need not be the newest.
        let answer = r#"[
            {"tag_name": "v0.1.9", "draft": false, "prerelease": true, "html_url": "https://example.com"},
            {"tag_name": "v0.3.0", "draft": true, "prerelease": true},
            {"tag_name": "v0.1.10", "prerelease": true},
            {"tag_name": "nightly", "draft": false},
            {"tag_name": "v9.0.0-beta", "draft": false},
            {"tag_name": "v0.1.1", "draft": false}
        ]"#;
        assert_eq!(newest(answer).unwrap(), Some(version("0.1.10")));
        assert_eq!(newest("[]").unwrap(), None);
        assert_eq!(newest(r#"[{"tag_name": "nightly"}]"#).unwrap(), None);
        for wrong in [
            "",
            "<html>Sign in</html>",
            r#"{"message": "Not Found"}"#,
            "[1]",
        ] {
            assert!(newest(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn asks_once_a_day() {
        assert!(is_due(None, 1_000_000));
        assert!(!is_due(Some(1_000_000), 1_000_000));
        assert!(!is_due(Some(1_000_000), 1_000_000 + DAY - 1));
        assert!(is_due(Some(1_000_000), 1_000_000 + DAY));
        // The clock was set back.
        assert!(is_due(Some(2_000_000), 1_000_000));
    }

    /// Answers one request after another and notes them.
    fn serve(answers: Vec<String>) -> (String, Arc<Mutex<Vec<String>>>) {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!(
            "http://{}/releases?per_page=20",
            server.local_addr().unwrap()
        );
        let seen = Arc::new(Mutex::new(Vec::new()));
        let notes = seen.clone();
        std::thread::spawn(move || {
            for answer in answers {
                let (mut stream, _) = server.accept().unwrap();
                let lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let request: Vec<_> = lines
                    .map_while(Result::ok)
                    .take_while(|line| !line.is_empty())
                    .collect();
                notes
                    .lock()
                    .unwrap()
                    .push(request.join("\n").to_lowercase());
                stream.write_all(answer.as_bytes()).unwrap();
            }
        });
        (address, seen)
    }

    fn answer(status: &str, headers: &str, body: &str) -> String {
        let length = body.len();
        format!(
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {length}\r\n{headers}\r\n{body}"
        )
    }

    #[test]
    fn says_nothing_about_the_user() {
        let list = r#"[{"tag_name": "v0.1.2"}]"#;
        let (address, seen) = serve(vec![
            answer("200 OK", "", list),
            answer("403 Forbidden", "", "{}"),
            answer("302 Found", "Location: http://127.0.0.1:1/\r\n", ""),
        ]);
        assert_eq!(fetch(&address).unwrap(), list);
        assert!(fetch(&address).unwrap_err().contains("403"));
        // It doesn't follow to somewhere else.
        assert!(fetch(&address).unwrap_err().contains("302"));
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 3);
        let mut lines: Vec<_> = seen[0].lines().collect();
        assert_eq!(lines.remove(0), "get /releases?per_page=20 http/1.1");
        // Only what a request needs, and the version that asks.
        let names: Vec<_> = lines
            .iter()
            .filter_map(|line| line.split_once(':').map(|(name, _)| name))
            .collect();
        for name in &names {
            assert!(["host", "user-agent", "accept"].contains(name), "{name}");
        }
        let agent = format!("user-agent: otterbase/{}", env!("CARGO_PKG_VERSION"));
        assert!(lines.contains(&agent.as_str()), "{lines:?}");
    }

    #[test]
    fn a_server_that_is_not_there_is_an_error() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/", server.local_addr().unwrap());
        drop(server);
        assert!(fetch(&address).is_err());
    }
}
