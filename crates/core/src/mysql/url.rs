use std::collections::BTreeMap;

use percent_encoding::percent_decode_str;

use crate::{ConnectError, ConnectionParams, HostPort, Password, TlsMode, TlsSettings};

pub(super) const PORT: u16 = 3306;

/// In [`ConnectionParams::options`]: `true` sends the password to a server
/// that can't prove who it is, see [`connect`](super::connect).
pub(super) const FETCH_KEY: &str = "get_server_public_key";

/// Reads `mysql://user:password@host:port,host/database?option=value`. No
/// error quotes any of it, as the password can be anywhere if it holds an
/// unescaped `@` or `/`.
pub(super) fn parse(url: &str) -> Result<(ConnectionParams, Option<Password>), ConnectError> {
    let invalid = || {
        ConnectError::invalid(
            "This isn't a valid MySQL URL. Use mysql://user@host:3306/database, and write \
             special characters in the password as in %40 for @.",
        )
    };
    let decode = |text: &str| match percent_decode_str(text).decode_utf8() {
        Ok(text) => Ok(text.into_owned()),
        Err(_) => Err(invalid()),
    };
    let (_, rest) = url.split_once("://").ok_or_else(invalid)?;
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (address, database) = rest.split_once('/').unwrap_or((rest, ""));
    if database.contains(['/', '@', '#']) || query.contains('@') {
        return Err(invalid());
    }
    let (login, hosts) = address.rsplit_once('@').unwrap_or(("", address));
    let (user, password) = match login.split_once(':') {
        Some((user, password)) => (user, Some(Password::new(decode(password)?))),
        None => (login, None),
    };

    let mut socket = None;
    let mut tls = TlsSettings::default();
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let value = decode(value)?;
        // Every client spells them differently.
        let key = key.to_ascii_lowercase().replace(['-', '_'], "");
        match key.as_str() {
            "socket" | "unixsocket" => socket = Some(value),
            "sslmode" | "tls" | "ssl" | "usessl" => tls.mode = tls_mode(&value)?,
            "sslca" => tls.ca_file = Some(value),
            "sslcert" => tls.certificate_file = Some(value),
            "sslkey" => tls.key_file = Some(value),
            "sslcrl" => tls.crl_file = Some(value),
            _ if key.contains("ssl") || key.contains("tls") => {
                return Err(ConnectError::unsupported(
                    "The URL has an option for encryption that isn't supported.",
                ));
            }
            // Hints for one client or another, such as `charset`.
            _ => {}
        }
    }

    let mut hosts = match socket {
        Some(path) => vec![HostPort {
            host: path,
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
    }
    .into_iter();
    let first = hosts.next().ok_or_else(invalid)?;
    let params = ConnectionParams {
        driver: "mysql".into(),
        host: first.host,
        port: first.port,
        fallback_hosts: hosts.collect(),
        user: decode(user)?,
        database: decode(database)?,
        tls,
        options: BTreeMap::new(),
        ..ConnectionParams::default()
    };
    Ok((params, password))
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
        "required" | "require" | "true" | "1" | "" | "skip-verify" => TlsMode::Require,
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
        let (params, password) =
            parse("mysql://me:p%40%2Fss@a:1,b/shop?ssl-mode=VERIFY_IDENTITY&charset=utf8").unwrap();
        assert_eq!(password.unwrap().reveal(), "p@/ss");
        assert!(params.hosts().eq([("a", 1), ("b", 3306)]));
        assert_eq!(params.label(), "me@a/shop");
        assert_eq!(params.tls.mode, TlsMode::VerifyFull);
        assert!(!format!("{params:?}").contains("p@"));
    }

    #[test]
    fn sockets_addresses_and_defaults() {
        let (params, password) = parse("mariadb://me@localhost?socket=/run/my.sock").unwrap();
        assert!(params.hosts().eq([("/run/my.sock", 3306)]));
        assert_eq!(params.database, "");
        assert_eq!(params.tls.mode, TlsMode::Prefer);
        assert!(password.is_none());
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
