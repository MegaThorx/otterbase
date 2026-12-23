use std::{collections::BTreeMap, str::FromStr};

use tokio_postgres::{
    Config,
    config::{Host, SslMode, TargetSessionAttrs},
};

use crate::{ConnectError, ConnectionParams, HostPort, Password, TlsMode, TlsSettings};

pub(super) const APPLICATION_NAME: &str = "application_name";
pub(super) const OPTIONS: &str = "options";

pub(super) fn parse(url: &str) -> Result<(ConnectionParams, Option<Password>), ConnectError> {
    let (url, tls) = take_tls_mode(url)?;
    // The parser's message is not shown: it may quote part of the URL, which
    // can hold a password.
    let config = Config::from_str(&url).map_err(|_| {
        ConnectError::invalid(
            "This isn't a valid Postgres URL. Use postgres://user@host:5432/database.",
        )
    })?;
    if config.get_target_session_attrs() != TargetSessionAttrs::Any {
        return Err(ConnectError::unsupported(
            "target_session_attrs isn't supported yet. Remove it from the URL.",
        ));
    }

    let ports = config.get_ports();
    let port = |ix: usize| ports.get(ix).or(ports.first()).copied().unwrap_or(5432);
    let addresses = config.get_hostaddrs();
    let hosts: Vec<_> = match addresses.is_empty() {
        true => config.get_hosts().iter().map(host_name).collect(),
        false => addresses.iter().map(ToString::to_string).collect(),
    };
    let mut hosts = hosts.into_iter().enumerate().map(|(ix, host)| HostPort {
        host,
        port: port(ix),
    });
    let first = hosts
        .next()
        .ok_or_else(|| ConnectError::invalid("The URL has no host."))?;

    let mut options = BTreeMap::new();
    for (key, value) in [
        (APPLICATION_NAME, config.get_application_name()),
        (OPTIONS, config.get_options()),
    ] {
        if let Some(value) = value {
            options.insert(key.to_owned(), value.to_owned());
        }
    }
    let password = match config.get_password() {
        Some(bytes) => Some(Password::new(std::str::from_utf8(bytes).map_err(|_| {
            ConnectError::invalid("The password in the URL isn't valid UTF-8.")
        })?)),
        None => None,
    };
    let params = ConnectionParams {
        driver: "postgres".into(),
        host: first.host,
        port: first.port,
        fallback_hosts: hosts.collect(),
        user: config.get_user().unwrap_or_default().to_owned(),
        database: config.get_dbname().unwrap_or_default().to_owned(),
        tls: TlsSettings {
            mode: tls.unwrap_or(match config.get_ssl_mode() {
                SslMode::Disable => TlsMode::Disable,
                SslMode::Require => TlsMode::Require,
                _ => TlsMode::Prefer,
            }),
            ..TlsSettings::default()
        },
        options,
        ..ConnectionParams::default()
    };
    Ok((params, password))
}

fn host_name(host: &Host) -> String {
    match host {
        Host::Tcp(host) => host.clone(),
        #[cfg(unix)]
        Host::Unix(folder) => folder.display().to_string(),
    }
}

/// `tokio-postgres` doesn't know the two modes that check certificates, so
/// they are taken out before it reads the URL.
fn take_tls_mode(url: &str) -> Result<(String, Option<TlsMode>), ConnectError> {
    let Some((base, query)) = url.split_once('?') else {
        return Ok((url.to_owned(), None));
    };
    let mut mode = None;
    let rest: Vec<_> = query
        .split('&')
        .filter(|pair| {
            mode = match *pair {
                "sslmode=verify-ca" => Some(TlsMode::VerifyCa),
                "sslmode=verify-full" => Some(TlsMode::VerifyFull),
                _ => return true,
            };
            false
        })
        .collect();
    Ok((format!("{base}?{}", rest.join("&")), mode))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_a_url() {
        let (params, password) = parse(
            "postgres://me:p%40ss@a:1,b:2/shop?application_name=x&options=-c%20a%3Db&sslmode=verify-full",
        )
        .unwrap();
        assert_eq!(password.unwrap().reveal(), "p@ss");
        assert!(params.hosts().eq([("a", 1), ("b", 2)]));
        assert_eq!(params.label(), "me@a/shop");
        assert_eq!(params.tls.mode, TlsMode::VerifyFull);
        assert_eq!(params.options[OPTIONS], "-c a=b");
        assert!(!format!("{params:?}").contains("p@ss"));
    }

    #[test]
    fn unix_sockets_and_defaults() {
        let (params, password) = parse("postgres://me@%2Fvar%2Frun/db").unwrap();
        assert!(params.hosts().eq([("/var/run", 5432)]));
        assert_eq!(params.tls.mode, TlsMode::Prefer);
        assert!(password.is_none());
        let (params, _) = parse("postgresql://me@localhost?sslmode=require").unwrap();
        assert_eq!(params.label(), "me@localhost/me");
        assert_eq!(params.tls.mode, TlsMode::Require);
    }

    #[test]
    fn errors_do_not_quote_the_url() {
        for url in [
            "postgres://me:hunter2@h:port/db",
            "postgres://me:hunter2",
            "postgres://me:hunter2@/db",
            "postgres://me:hunter2@h/db?sslmode=hunter2",
        ] {
            let error = parse(url).unwrap_err();
            assert!(!error.message.contains("hunter2"), "{error}");
        }
    }
}
