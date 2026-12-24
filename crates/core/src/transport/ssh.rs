//! SSH tunnels through the system's OpenSSH, which knows the user's
//! configuration, agents, hardware keys, and jump hosts better than we could.
//!
//! One `ssh` process per connection forwards a private Unix socket to each
//! server. Every session and every cancel request is one more stream through
//! it, so the user logs in once. The process ends with the last session.
//!
//! The `ssh` that comes with Windows can only forward TCP ports, which every
//! user of the computer could connect to. So there each stream has a process of
//! its own, and goes through its input and output.

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use tokio::sync::watch;

use super::{Target, Transport};
use crate::{Access, ConnectError, ConnectionParams, SshSettings};

mod messages;
mod said;
mod streams;
#[cfg(unix)]
mod tunnel;

static ONE_FOR_EACH: AtomicBool = AtomicBool::new(cfg!(windows));

/// Starts one `ssh` for each stream, as Windows needs it, on every system. For
/// tests.
#[doc(hidden)]
pub fn start_one_for_each_stream() {
    ONE_FOR_EACH.store(true, Ordering::Relaxed);
}

pub(super) fn transport(
    settings: &SshSettings,
    params: &ConnectionParams,
    targets: Vec<Target>,
    access: Arc<Access>,
    stop: watch::Sender<bool>,
) -> Result<Arc<dyn Transport>, ConnectError> {
    let forwards = targets
        .iter()
        .map(destination)
        .collect::<Result<Vec<_>, _>>()?;
    if settings.host.trim().is_empty() {
        return Err(ConnectError::invalid("The SSH tunnel has no host."));
    }
    if ONE_FOR_EACH.load(Ordering::Relaxed) {
        return Ok(Arc::new(streams::Ssh::new(
            arguments(settings, params),
            settings.host.trim().to_owned(),
            targets,
            forwards,
            params.connect_timeout(),
            access,
            stop,
        )?));
    }
    #[cfg(windows)]
    unreachable!();
    #[cfg(unix)]
    Ok(Arc::new(tunnel::Ssh::new(
        arguments(settings, params),
        settings.host.trim().to_owned(),
        targets,
        forwards,
        params.connect_timeout(),
        access,
        stop,
    )))
}

/// What comes after the socket in `ssh -L socket:…`.
fn destination(target: &Target) -> Result<String, ConnectError> {
    let bad = |name: &str| {
        Err(ConnectError::invalid(format!(
            "“{name}” can't be reached through an SSH tunnel."
        )))
    };
    match target {
        Target::Tcp { host, port } => {
            let plain = |c: char| c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '%');
            match host.is_empty() || !host.chars().all(plain) {
                true => bad(host),
                false if host.contains(':') => Ok(format!("[{host}]:{port}")),
                false => Ok(format!("{host}:{port}")),
            }
        }
        Target::Unix(path) => match path.to_str() {
            Some(path) if !path.contains([':', '\\']) => Ok(path.to_owned()),
            _ => bad(&path.display().to_string()),
        },
    }
}

/// Everything but the forwards and the host. Options given here win over the
/// user's configuration, so these are only the ones the tunnel relies on.
fn arguments(settings: &SshSettings, params: &ConnectionParams) -> Vec<String> {
    let mut arguments: Vec<String> = ["-N", "-T", "-S", "none"].map(Into::into).into();
    let mut option = |text: String| arguments.extend(["-o".to_owned(), text]);
    // It has to stay our child, or nobody would end it.
    option("ControlMaster=no".into());
    option("ControlPersist=no".into());
    option("ForkAfterAuthentication=no".into());
    option("PermitLocalCommand=no".into());
    option("StreamLocalBindUnlink=no".into());
    // The user's own forwards for this host may be taken by another `ssh`.
    option("ExitOnForwardFailure=no".into());
    // Errors are read from here, whatever the configuration says.
    option("LogLevel=INFO".into());
    if let Some(limit) = params.connect_timeout() {
        option(format!("ConnectTimeout={}", limit.as_secs()));
    }
    if let Some(idle) = params.keepalive() {
        option(format!("ServerAliveInterval={}", idle.as_secs()));
        option("ServerAliveCountMax=3".into());
    }
    let given = |text: &Option<String>| text.clone().filter(|text| !text.trim().is_empty());
    if let Some(file) = given(&settings.key_file) {
        // Offering every key of the agent first can use up all attempts.
        option("IdentitiesOnly=yes".into());
        arguments.extend(["-i".into(), expand(&file)]);
    }
    if let Some(file) = given(&settings.config_file) {
        arguments.extend(["-F".into(), expand(&file)]);
    }
    if let Some(user) = given(&settings.user) {
        arguments.extend(["-l".into(), user]);
    }
    if let Some(port) = settings.port {
        arguments.extend(["-p".into(), port.to_string()]);
    }
    if !settings.jump_hosts.is_empty() {
        arguments.extend(["-J".into(), settings.jump_hosts.join(",")]);
    }
    arguments
}

fn expand(file: &str) -> String {
    let path: PathBuf = super::tls::home_path(file);
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destinations_cannot_smuggle_anything_in() {
        let tcp = |host: &str| {
            destination(&Target::Tcp {
                host: host.into(),
                port: 1,
            })
        };
        assert_eq!(tcp("db.internal").unwrap(), "db.internal:1");
        assert_eq!(tcp("::1").unwrap(), "[::1]:1");
        for host in ["", "a b", "a]:1:[b", "a/b", "$(id)"] {
            assert!(tcp(host).is_err(), "{host}");
        }
        let unix = |path: &str| destination(&Target::Unix(path.into()));
        assert_eq!(unix("/run/.s.PGSQL.1").unwrap(), "/run/.s.PGSQL.1");
        assert!(unix("/run/a:b").is_err());
    }

    #[test]
    fn only_what_is_set_overrides_the_configuration() {
        let line =
            |settings: &SshSettings| arguments(settings, &ConnectionParams::default()).join(" ");
        let plain = line(&SshSettings::default());
        for option in ["-i", "-l", "-p", "-J", "-F", "StrictHostKeyChecking"] {
            assert!(!plain.contains(option), "{option}");
        }
        let full = line(&SshSettings {
            port: Some(2),
            user: Some("me".into()),
            key_file: Some("/k".into()),
            jump_hosts: vec!["a".into(), "b:3".into()],
            ..SshSettings::default()
        });
        assert!(
            full.ends_with("-o IdentitiesOnly=yes -i /k -l me -p 2 -J a,b:3"),
            "{full}"
        );
    }
}
