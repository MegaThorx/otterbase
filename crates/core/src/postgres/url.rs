//! Reads what people paste: a URL, a `key=value` string as `libpq` takes it,
//! or a JDBC URL.
//!
//! Errors never quote any of it, because it can hold a password.

use std::collections::BTreeMap;

use crate::{
    ConnectError, ConnectionParams, Credentials, HostPort, Password, TlsMode, TlsSettings,
};

pub(super) const APPLICATION_NAME: &str = "application_name";
pub(super) const OPTIONS: &str = "options";
pub(super) const CHANNEL_BINDING: &str = "channel_binding";
pub(super) const SSL_NEGOTIATION: &str = "sslnegotiation";

/// Those that are kept as they are.
const KEPT: [&str; 4] = [APPLICATION_NAME, OPTIONS, CHANNEL_BINDING, SSL_NEGOTIATION];

/// Nothing changes about the connection if these are left out: we have a way
/// of our own, or they belong to other programs.
const IGNORED: &[&str] = &[
    "client_encoding",
    "connection_limit",
    "fallback_application_name",
    "gssdelegation",
    "gsslib",
    "keepalives_count",
    "keepalives_interval",
    "keepalives_retries",
    "krbsrvname",
    "load_balance_hosts",
    "pgbouncer",
    "pool_timeout",
    "schema",
    "sslcertmode",
    "sslcompression",
    "sslsni",
    "statement_cache_mode",
    "statement_cache_size",
    "supa",
    "tcp_user_timeout",
    "uselibpqcompat",
];

const UNSUPPORTED: &[&str] = &[
    "gssencmode",
    "max_protocol_version",
    "min_protocol_version",
    "passfile",
    "replication",
    "require_auth",
    "requirepeer",
    "requiressl",
    "service",
    "servicefile",
    "ssl_max_protocol_version",
    "ssl_min_protocol_version",
    "sslcrldir",
    "target_session_attrs",
];

const JDBC: &str = "jdbc:postgresql:";

type Pairs = Vec<(String, String)>;

/// Whether this looks like one of the forms [`parse`] reads.
pub(super) fn recognizes(text: &str) -> bool {
    let text = strip(text);
    is_url(text) || starts_with(text, JDBC) || is_key_values(text)
}

pub(super) fn parse(text: &str) -> Result<(ConnectionParams, Credentials), ConnectError> {
    let text = strip(text);
    let pairs = if starts_with(text, JDBC) {
        jdbc(&text[JDBC.len()..])?
    } else if is_url(text) {
        let (_, rest) = text.split_once("://").ok_or_else(invalid)?;
        url(rest)?
    } else {
        key_values(text).ok_or_else(|| {
            ConnectError::invalid(
                "These connection settings can't be read. Use a form such as \
                 host=localhost dbname=shop user=me.",
            )
        })?
    };
    settings(pairs)
}

/// Without what surrounds it in a shell or a source file.
fn strip(text: &str) -> &str {
    let text = text.trim();
    let text = text.strip_prefix("psql ").unwrap_or(text).trim();
    for quote in ['"', '\'', '`'] {
        let inner = text
            .strip_prefix(quote)
            .and_then(|text| text.strip_suffix(quote));
        if let Some(inner) = inner {
            return inner.trim();
        }
    }
    text
}

fn starts_with(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

fn is_url(text: &str) -> bool {
    let Some((scheme, _)) = text.split_once("://") else {
        return false;
    };
    // Some libraries name a driver too, as in `postgresql+asyncpg`.
    let scheme = scheme.split('+').next().unwrap_or_default();
    ["postgres", "postgresql"]
        .iter()
        .any(|name| scheme.eq_ignore_ascii_case(name))
}

fn is_key_values(text: &str) -> bool {
    let known = ["host", "hostaddr", "port", "dbname", "user", "service"];
    key_values(text).is_some_and(|pairs| pairs.iter().any(|(key, _)| known.contains(&key.as_str())))
}

fn invalid() -> ConnectError {
    ConnectError::invalid(
        "This isn't a valid Postgres URL. Use postgres://user@host:5432/database. \
         In a password, characters such as @ / ? % have to be percent-encoded.",
    )
}

fn invalid_value(key: &str) -> ConnectError {
    ConnectError::invalid(format!("The value of “{key}” isn't valid."))
}

/// What comes after `postgres://`.
fn url(rest: &str) -> Result<Pairs, ConnectError> {
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let (path, query) = tail.split_once('?').unwrap_or((tail, ""));
    let mut pairs = Pairs::new();
    let hosts = match authority.rsplit_once('@') {
        Some((login, hosts)) => {
            let (user, password) = match login.split_once(':') {
                Some((user, password)) => (user, Some(password)),
                None => (login, None),
            };
            pairs.push(("user".into(), decode(user)?));
            if let Some(password) = password {
                pairs.push(("password".into(), decode(password)?));
            }
            hosts
        }
        // A password with a `/` or `?` in it, cut in the middle.
        None if tail.contains('@') && authority.contains(':') => return Err(invalid()),
        None => authority,
    };
    let (mut names, mut ports) = (Vec::new(), Vec::new());
    for host in hosts.split(',') {
        let (name, port) = match host.strip_prefix('[') {
            Some(rest) => {
                let (name, rest) = rest.split_once(']').ok_or_else(invalid)?;
                match rest.is_empty() {
                    true => (name, ""),
                    false => (name, rest.strip_prefix(':').ok_or_else(invalid)?),
                }
            }
            None => host.split_once(':').unwrap_or((host, "")),
        };
        if !port.is_empty() && port.parse::<u16>().is_err() {
            return Err(invalid());
        }
        names.push(decode(name)?);
        ports.push(port);
    }
    if names.iter().any(|name| !name.is_empty()) {
        pairs.push(("host".into(), names.join(",")));
    }
    if ports.iter().any(|port| !port.is_empty()) {
        pairs.push(("port".into(), ports.join(",")));
    }
    let database = decode(path.strip_prefix('/').unwrap_or(path))?;
    if !database.is_empty() {
        pairs.push(("dbname".into(), database));
    }
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=').ok_or_else(invalid)?;
        pairs.push((decode(key)?, decode(value)?));
    }
    Ok(pairs)
}

/// What comes after `jdbc:postgresql:`, with names as `libpq` has them.
fn jdbc(rest: &str) -> Result<Pairs, ConnectError> {
    let mut pairs = match rest.strip_prefix("//") {
        Some(rest) => url(rest)?,
        // `jdbc:postgresql:database` is on this machine.
        None => url(&format!("/{}", rest.trim_start_matches('/')))?,
    };
    if !pairs.iter().any(|(key, _)| key == "host") {
        pairs.push(("host".into(), "localhost".into()));
    }
    let find = |name: &str| {
        let pair = pairs.iter().find(|(key, _)| key == name);
        pair.map(|(_, value)| value.clone())
    };
    let any_certificate = find("sslfactory").is_some_and(|name| name.contains("NonValidating"));
    let has_mode = find("sslmode").is_some();
    let mut out = Pairs::new();
    for (key, value) in pairs {
        let (key, value) = match key.as_str() {
            "ssl" if !has_mode && value != "false" => match any_certificate {
                true => ("sslmode", "require".into()),
                false => ("sslmode", "verify-full".into()),
            },
            "ApplicationName" => (APPLICATION_NAME, value),
            "connectTimeout" | "loginTimeout" => ("connect_timeout", value),
            "currentSchema" => {
                let path = value.replace('\\', "\\\\").replace(' ', "\\ ");
                (OPTIONS, format!("-c search_path={path}"))
            }
            "channelBinding" => (CHANNEL_BINDING, value),
            "sslNegotiation" => (SSL_NEGOTIATION, value),
            "readOnly" => ("read_only", value),
            "tcpKeepAlive" if value == "false" => ("keepalives", "0".into()),
            "targetServerType" if value != "any" => ("target_session_attrs", value),
            "user" | "password" | "host" | "port" | "dbname" | "sslmode" | "sslrootcert"
            | "sslcert" | "sslkey" | "sslpassword" | "options" => (key.as_str(), value),
            // The rest tunes the Java driver.
            _ => continue,
        };
        out.push((key.to_owned(), value));
    }
    Ok(out)
}

/// Reads `key = value` pairs, where a value can be in single quotes and a
/// backslash takes the next character as it is.
fn key_values(text: &str) -> Option<Pairs> {
    let mut pairs = Pairs::new();
    let mut rest = text.trim_start();
    while !rest.is_empty() {
        let (key, after) = rest.split_once('=')?;
        let key = key.trim_end();
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
            return None;
        }
        let after = after.trim_start();
        let quoted = after.starts_with('\'');
        let mut chars = after.char_indices().skip(usize::from(quoted));
        let mut value = String::new();
        let mut end = None;
        while let Some((at, c)) = chars.next() {
            match c {
                '\\' => value.push(chars.next()?.1),
                '\'' if quoted => {
                    end = Some(at + 1);
                    break;
                }
                c if !quoted && c.is_whitespace() => {
                    end = Some(at);
                    break;
                }
                c => value.push(c),
            }
        }
        if quoted && end.is_none() {
            return None;
        }
        rest = &after[end.unwrap_or(after.len())..];
        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            return None;
        }
        rest = rest.trim_start();
        pairs.push((key.to_owned(), value));
    }
    (!pairs.is_empty()).then_some(pairs)
}

fn decode(text: &str) -> Result<String, ConnectError> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        let (next, byte) = match (first, tail) {
            (b'%', [high, low, tail @ ..]) => {
                let digit = |b: &u8| char::from(*b).to_digit(16).ok_or_else(invalid);
                (tail, (digit(high)? * 16 + digit(low)?) as u8)
            }
            (b'%', _) => return Err(invalid()),
            _ => (tail, *first),
        };
        bytes.push(byte);
        rest = next;
    }
    match String::from_utf8(bytes) {
        Ok(text) if !text.contains('\0') => Ok(text),
        _ => Err(invalid()),
    }
}

/// Gives the pairs their meaning. The last one of a name counts.
fn settings(pairs: Pairs) -> Result<(ConnectionParams, Credentials), ConnectError> {
    let mut params = ConnectionParams {
        driver: "postgres".into(),
        ..ConnectionParams::default()
    };
    let mut credentials = Credentials::default();
    let mut tls = TlsSettings::default();
    let mut options = BTreeMap::new();
    let (mut hosts, mut addresses, mut ports) = (None, None, None);
    let mut keepalive = true;
    let some = |value: String| Some(value).filter(|value| !value.is_empty());
    for (key, value) in pairs {
        match key.as_str() {
            "host" => hosts = some(value),
            "hostaddr" => addresses = some(value),
            "port" => ports = some(value),
            "user" => params.user = value,
            "dbname" => params.database = value,
            "password" => credentials.password = some(value).map(Password::new),
            "sslpassword" => credentials.key_passphrase = some(value).map(Password::new),
            "sslmode" => tls.mode = mode(&value).ok_or_else(|| invalid_value("sslmode"))?,
            "sslrootcert" => tls.ca_file = some(value),
            "sslcrl" => tls.crl_file = some(value),
            "sslcert" => tls.certificate_file = some(value),
            "sslkey" => tls.key_file = some(value),
            "connect_timeout" => {
                let seconds: i64 = value.parse().map_err(|_| invalid_value(&key))?;
                params.connect_timeout = Some(u32::try_from(seconds).unwrap_or(0));
            }
            "keepalives" => keepalive = value != "0",
            "keepalives_idle" => {
                let seconds: u32 = value.parse().map_err(|_| invalid_value(&key))?;
                // 0 means the system's default there, and ours here.
                params.keepalive = Some(seconds).filter(|seconds| *seconds > 0);
            }
            "read_only" => params.read_only = value == "true",
            "target_session_attrs" if value == "any" => {}
            "gssencmode" if value != "require" => {}
            CHANNEL_BINDING if !["require", "prefer", "disable"].contains(&value.as_str()) => {
                return Err(invalid_value(CHANNEL_BINDING));
            }
            SSL_NEGOTIATION if !["postgres", "direct"].contains(&value.as_str()) => {
                return Err(invalid_value(SSL_NEGOTIATION));
            }
            known if KEPT.contains(&known) => {
                options.insert(key, value);
            }
            known if IGNORED.contains(&known) => {}
            // Only names from our own list are repeated.
            known if UNSUPPORTED.contains(&known) => {
                return Err(ConnectError::unsupported(format!(
                    "“{known}” isn't supported yet. Remove it to go on."
                )));
            }
            _ => {
                return Err(ConnectError::invalid(
                    "There is a parameter in it that Otterbase doesn't know. \
                     In a password, characters such as @ / ? % have to be percent-encoded.",
                ));
            }
        }
    }
    if !keepalive {
        params.keepalive = Some(0);
    }
    // As in `libpq`, a public authority says nothing unless the name is right.
    if tls.ca_file.as_deref() == Some(TlsSettings::SYSTEM) && tls.mode == TlsMode::default() {
        tls.mode = TlsMode::VerifyFull;
    }
    let names = addresses.or(hosts).unwrap_or_else(default_host);
    let names: Vec<_> = names.split(',').collect();
    let ports: Vec<_> = ports.as_deref().unwrap_or_default().split(',').collect();
    if ports.len() > 1 && ports.len() != names.len() {
        return Err(ConnectError::invalid(
            "There are not as many ports as there are hosts.",
        ));
    }
    let mut hosts = names.iter().enumerate().map(|(ix, name)| {
        let port = match ports.get(ix).or(ports.first()).copied().unwrap_or("") {
            "" => 5432,
            port => port.trim().parse().map_err(|_| invalid_value("port"))?,
        };
        let host = match name.trim() {
            "" => default_host(),
            name => name.to_owned(),
        };
        Ok::<_, ConnectError>(HostPort { host, port })
    });
    if let Some(first) = hosts.next() {
        let first = first?;
        (params.host, params.port) = (first.host, first.port);
    }
    params.fallback_hosts = hosts.collect::<Result<_, _>>()?;
    params.tls = tls;
    params.options = options;
    Ok((params, credentials))
}

/// The server's socket, if it has one here, as `libpq` would do.
fn default_host() -> String {
    let folders = ["/var/run/postgresql", "/tmp"];
    let folder = folders
        .iter()
        .find(|folder| std::path::Path::new(folder).join(".s.PGSQL.5432").exists());
    folder.map_or_else(|| "localhost".into(), |folder| (*folder).into())
}

fn mode(name: &str) -> Option<TlsMode> {
    Some(match name {
        "disable" => TlsMode::Disable,
        // “Allow” only encrypts if the server insists. We prefer it.
        "allow" | "prefer" | "" => TlsMode::Prefer,
        "require" => TlsMode::Require,
        "verify-ca" => TlsMode::VerifyCa,
        "verify-full" => TlsMode::VerifyFull,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_a_url() {
        let (params, credentials) = parse(
            "postgres://me:p%40ss@a:1,b:2/shop?application_name=x&options=-c%20a%3Db\
             &sslmode=verify-full&sslrootcert=/ca.pem&sslcert=c&sslkey=k&connect_timeout=5",
        )
        .unwrap();
        assert_eq!(credentials.password.unwrap().reveal(), "p@ss");
        assert!(params.hosts().eq([("a", 1), ("b", 2)]));
        assert_eq!(params.label(), "me@a:1/shop");
        assert_eq!(params.tls.mode, TlsMode::VerifyFull);
        assert_eq!(params.tls.ca_file.as_deref(), Some("/ca.pem"));
        assert_eq!(params.tls.key_file.as_deref(), Some("k"));
        assert_eq!(params.options[OPTIONS], "-c a=b");
        assert_eq!(params.connect_timeout, Some(5));
        assert!(!format!("{params:?}").contains("p@ss"));
    }

    #[test]
    fn unix_sockets_and_defaults() {
        let (params, credentials) = parse("postgres://me@%2Fvar%2Frun/db").unwrap();
        assert!(params.hosts().eq([("/var/run", 5432)]));
        assert_eq!(params.tls.mode, TlsMode::Prefer);
        assert_eq!(credentials, Credentials::default());
        let (params, _) = parse("postgresql://me@localhost?sslmode=require").unwrap();
        assert_eq!(params.label(), "me@localhost/me");
        assert_eq!(params.tls.mode, TlsMode::Require);
        let (params, _) = parse("postgres://[::1]:7,[fe80::1]/db").unwrap();
        assert!(params.hosts().eq([("::1", 7), ("fe80::1", 5432)]));
        let (params, _) = parse("postgres:///db").unwrap();
        assert!(!params.host.is_empty());
    }

    #[test]
    fn forms_people_paste() {
        for text in [
            "postgres://me:a@h:7/d",
            "  \"postgresql://me:a@h:7/d\" ",
            "psql 'postgres://me:a@h:7/d'",
            "postgresql+asyncpg://me:a@h:7/d",
            "host=h port=7 dbname=d user=me password=a",
            "host = 'h' port=7 dbname='d' user=me password='a'",
            "psql \"host=h port=7 dbname=d user=me password=a\"",
            "jdbc:postgresql://h:7/d?user=me&password=a",
            "jdbc:postgresql://me:a@h:7/d?prepareThreshold=0",
        ] {
            assert!(recognizes(text), "{text}");
            let (params, credentials) = parse(text).unwrap();
            assert!(params.hosts().eq([("h", 7)]), "{text}");
            assert_eq!(params.label(), "me@h:7/d", "{text}");
            assert_eq!(credentials.password.unwrap().reveal(), "a", "{text}");
        }
        for text in ["", "select 1", "a=b", "mysql://h/d", "select a='b'", "host"] {
            assert!(!recognizes(text), "{text}");
        }
    }

    #[test]
    fn key_values_with_quotes() {
        let (params, credentials) =
            parse(r"host=a,b port=1,2 password='it\'s \\ a ' user=me\ too dbname=''").unwrap();
        assert!(params.hosts().eq([("a", 1), ("b", 2)]));
        assert_eq!(credentials.password.unwrap().reveal(), r"it's \ a ");
        assert_eq!(params.user, "me too");
        assert_eq!(params.database, "");
        assert!(parse("host=a port=1,2").is_err());
        assert!(parse("host='a").is_err());
    }

    #[test]
    fn jdbc_has_its_own_names() {
        let (params, _) = parse(
            "jdbc:postgresql://h/d?ssl=true&currentSchema=a,b c&ApplicationName=x&readOnly=true\
             &tcpKeepAlive=false",
        )
        .unwrap();
        assert_eq!(params.tls.mode, TlsMode::VerifyFull);
        assert_eq!(params.options[OPTIONS], r"-c search_path=a,b\ c");
        assert_eq!(params.options[APPLICATION_NAME], "x");
        assert!(params.read_only);
        assert_eq!(params.keepalive(), None);
        let mode = |url: &str| parse(url).unwrap().0.tls.mode;
        let lax =
            "jdbc:postgresql://h/d?ssl=true&sslfactory=org.postgresql.ssl.NonValidatingFactory";
        assert_eq!(mode(lax), TlsMode::Require);
        assert_eq!(mode("jdbc:postgresql:shop"), TlsMode::Prefer);
        assert_eq!(parse("jdbc:postgresql:shop").unwrap().0.database, "shop");
    }

    #[test]
    fn errors_do_not_quote_the_url() {
        for url in [
            "postgres://me:hunter2@h:port/db",
            "postgres://me:hunter2",
            "postgres://me:hu?hunter2@h/db",
            "postgres://me:hu?hunter2=a@h/db",
            "postgres://me:hunter2/x@h/db",
            "postgres://me:hunter2%@h/db",
            "postgres://me:hunter2@h/db?sslmode=hunter2",
            "postgres://me:hunter2@h/db?service=hunter2",
            "postgres://me:hunter2@h/db?port=hunter2",
            "host=h password=hunter2 hunter=2",
            "host=h connect_timeout=hunter2",
        ] {
            let error = parse(url).unwrap_err();
            assert!(!error.message.contains("hunter"), "{error}");
        }
    }
}
