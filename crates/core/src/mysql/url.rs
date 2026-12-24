use percent_encoding::percent_decode_str;

use crate::{
    ConnectError, ConnectionParams, Credentials, HostPort, Password, TlsMode, TlsSettings,
};

pub(super) const PORT: u16 = 3306;

/// In [`ConnectionParams::options`]: `true` sends the password to a server
/// that can't prove who it is, see [`connect`](super::connect).
pub(super) const FETCH_KEY: &str = "get_server_public_key";

const JDBC: [&str; 2] = ["jdbc:mysql:", "jdbc:mariadb:"];

/// Whether this looks like one of the forms [`parse`] reads.
pub(super) fn recognizes(text: &str) -> bool {
    let text = strip(text);
    is_jdbc(text) || scheme(text).is_some_and(|scheme| SCHEMES.contains(&scheme.as_str()))
}

/// `mysql2` is what Ruby and some others call it.
const SCHEMES: [&str; 3] = ["mysql", "mariadb", "mysql2"];

/// Without what a library adds to it, as in `mysql+pymysql`.
fn scheme(text: &str) -> Option<String> {
    let (scheme, _) = text.split_once("://")?;
    Some(scheme.split('+').next()?.to_ascii_lowercase())
}

fn is_jdbc(text: &str) -> bool {
    let starts = |prefix: &str| {
        let start = text.get(..prefix.len());
        start.is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    };
    JDBC.into_iter().any(starts)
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

/// Reads `mysql://user:password@host:port,host/database?option=value`, also
/// with `jdbc:` in front of it. No error quotes any of it, as the password can
/// be anywhere if it holds an unescaped `@` or `/`.
pub(super) fn parse(url: &str) -> Result<(ConnectionParams, Credentials), ConnectError> {
    let invalid = || {
        ConnectError::invalid(
            "This isn't a valid MySQL URL. Use mysql://user@host:3306/database, and write \
             special characters in the password as in %40 for @.",
        )
    };
    let decode = |text: &str| match percent_decode_str(text).decode_utf8() {
        Ok(text) if !text.contains('\0') => Ok(text.into_owned()),
        _ => Err(invalid()),
    };
    let url = strip(url);
    let is_jdbc = is_jdbc(url);
    let (_, rest) = url.split_once("://").ok_or_else(invalid)?;
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (address, database) = rest.split_once('/').unwrap_or((rest, ""));
    if database.contains(['/', '@', '#']) || query.contains('@') {
        return Err(invalid());
    }
    let (login, hosts) = address.rsplit_once('@').unwrap_or(("", address));
    let (user, password) = match login.split_once(':') {
        Some((user, password)) => (user, Some(decode(password)?)),
        None => (login, None),
    };
    let mut params = ConnectionParams {
        driver: "mysql".into(),
        user: decode(user)?,
        database: decode(database)?,
        ..ConnectionParams::default()
    };
    let mut credentials = Credentials::password(password.map(Password::new));

    let mut socket = None;
    let mut tls = TlsSettings::default();
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let value = decode(value)?;
        // Every client spells them differently.
        let key = key.to_ascii_lowercase().replace(['-', '_'], "");
        match key.as_str() {
            "user" => params.user = value,
            "password" => credentials.password = Some(Password::new(value)),
            "socket" | "unixsocket" | "localsocket" => socket = Some(value),
            "sslmode" | "tls" | "ssl" | "usessl" => tls.mode = tls_mode(&value)?,
            "requiressl" => {
                if value == "true" && matches!(tls.mode, TlsMode::Disable | TlsMode::Prefer) {
                    tls.mode = TlsMode::Require;
                }
            }
            "sslca" | "serversslcert" => tls.ca_file = Some(value),
            "sslcert" => tls.certificate_file = Some(value),
            "sslkey" => tls.key_file = Some(value),
            "sslcrl" => tls.crl_file = Some(value),
            "allowpublickeyretrieval" | "getserverpublickey" => {
                if tls_mode(&value)? != TlsMode::Disable {
                    params.options.insert(FETCH_KEY.into(), "true".into());
                }
            }
            "connecttimeout" => {
                let time: u32 = value.parse().map_err(|_| invalid())?;
                params.connect_timeout = Some(match is_jdbc {
                    true => time.div_ceil(1000),
                    false => time,
                });
            }
            _ if key.contains("ssl") || key.contains("tls") => {
                return Err(ConnectError::unsupported(
                    "The URL has an option for encryption that isn't supported.",
                ));
            }
            // Hints for one client or another, such as `charset`.
            _ => {}
        }
    }

    let hosts = match socket {
        Some(path) => vec![HostPort {
            host: path,
            port: PORT,
        }],
        None if address.is_empty() => vec![HostPort {
            host: "localhost".into(),
            port: PORT,
        }],
        None => hosts
            .split(',')
            .map(|host| {
                let (host, port) = split_port(host).ok_or_else(invalid)?;
                let host = decode(host)?;
                match host.is_empty() || host.contains(char::is_whitespace) {
                    true => Err(invalid()),
                    false => Ok(HostPort { host, port }),
                }
            })
            .collect::<Result<Vec<_>, _>>()?,
    };
    let mut hosts = hosts.into_iter();
    let first = hosts.next().ok_or_else(invalid)?;
    (params.host, params.port) = (first.host, first.port);
    params.fallback_hosts = hosts.collect();
    params.tls = tls;
    Ok((params, credentials))
}

fn split_port(host: &str) -> Option<(&str, u16)> {
    let (host, port) = match host.strip_prefix('[') {
        // An IPv6 address.
        Some(rest) => {
            let (host, rest) = rest.split_once(']')?;
            (
                host,
                rest.strip_prefix(':').or(rest.is_empty().then_some(""))?,
            )
        }
        None => host.split_once(':').unwrap_or((host, "")),
    };
    match port {
        "" => Some((host, PORT)),
        port => Some((host, port.parse().ok()?)),
    }
}

fn tls_mode(value: &str) -> Result<TlsMode, ConnectError> {
    let value = value.to_ascii_lowercase().replace('_', "-");
    Ok(match value.as_str() {
        "disabled" | "disable" | "false" | "0" => TlsMode::Disable,
        "preferred" | "prefer" => TlsMode::Prefer,
        "required" | "require" | "true" | "1" | "" | "skip-verify" | "trust" => TlsMode::Require,
        "verify-ca" => TlsMode::VerifyCa,
        "verify-identity" | "verify-full" => TlsMode::VerifyFull,
        _ => {
            return Err(ConnectError::invalid(
                "The URL asks for an unknown kind of encryption. Use ssl-mode=required, or \
                 disabled, preferred, verify-ca, or verify-identity.",
            ));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_a_url() {
        let (params, credentials) =
            parse("mysql://me:p%40%2Fss@a:1,b/shop?ssl-mode=VERIFY_IDENTITY&charset=utf8").unwrap();
        assert_eq!(credentials.password.unwrap().reveal(), "p@/ss");
        assert!(params.hosts().eq([("a", 1), ("b", 3306)]));
        assert_eq!(params.label(), "me@a:1/shop");
        assert_eq!(params.tls.mode, TlsMode::VerifyFull);
        assert!(!format!("{params:?}").contains("p@"));
    }

    #[test]
    fn sockets_addresses_and_defaults() {
        let (params, credentials) = parse("mariadb://me@localhost?socket=/run/my.sock").unwrap();
        assert!(params.hosts().eq([("/run/my.sock", 3306)]));
        assert_eq!(params.database, "");
        assert_eq!(params.tls.mode, TlsMode::Prefer);
        assert!(credentials.password.is_none());
        let (params, _) = parse("mysql://me@%2Frun%2Fmy.sock/db").unwrap();
        assert_eq!(params.host, "/run/my.sock");
        let (params, _) = parse("mysql://[::1]:33/a%20b").unwrap();
        assert!(params.hosts().eq([("::1", 33)]));
        assert_eq!(
            (params.user.as_str(), params.database.as_str()),
            ("", "a b")
        );
    }

    #[test]
    fn reads_what_other_programs_use() {
        for (url, label) in [
            (
                "jdbc:mysql://h:1/d?user=me&password=x&useSSL=true",
                "me@h:1/d",
            ),
            ("  'mysql2://me:x@h:1/d' ", "me@h:1/d"),
            ("MySQL+pymysql://me:x@h:1/d?charset=utf8mb4", "me@h:1/d"),
            ("jdbc:mariadb://h:1/?user=me&password=x", "me@h:1"),
        ] {
            assert!(recognizes(url), "{url}");
            let (params, credentials) = parse(url).unwrap();
            assert_eq!((params.label().as_str(), params.port), (label, 1));
            assert_eq!(credentials.password.unwrap().reveal(), "x");
        }
        for text in [
            "postgres://h",
            "jdbc:postgresql://h/d",
            "mysql",
            "select 1",
            "",
        ] {
            assert!(!recognizes(text), "{text}");
        }
        assert_eq!(parse("mysql://").unwrap().0.host, "localhost");
        let (params, _) =
            parse("jdbc:mysql://h/?allowPublicKeyRetrieval=true&connectTimeout=1500").unwrap();
        assert_eq!(params.options[FETCH_KEY], "true");
        assert_eq!(params.connect_timeout, Some(2));
        let (params, _) = parse("jdbc:mysql://h/?allowPublicKeyRetrieval=false").unwrap();
        assert!(params.options.is_empty());
        let (params, _) = parse("mariadb://h/?requireSSL=true").unwrap();
        assert_eq!(params.tls.mode, TlsMode::Require);
    }

    #[test]
    fn errors_do_not_quote_the_url() {
        for url in [
            "mysql://me:hunter2@h:port/db",
            "mysql://me:hunter2",
            "mysql://me:hunter2@/db",
            "mysql://me:hun/ter2@h/db",
            "mysql://me:hun?ter2@h/db",
            "mysql://me:hunter2@h/db?ssl-mode=hunter2",
            "mysql://me:hunter2@h/db?ssl-cipher=hunter2",
            "mysql://me:hunter2%ff@h/db",
        ] {
            let error = parse(url).unwrap_err();
            for part in ["hunter", "ter2", "hun"] {
                assert!(!error.message.contains(part), "{error}");
            }
        }
    }
}
