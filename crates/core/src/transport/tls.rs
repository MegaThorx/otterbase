//! Encryption, with the meaning `libpq` gives to its settings.
//!
//! A driver asks its server for encryption in its own protocol and then calls
//! [`Tls::encrypt`] on the same stream. The driver's cancel request does the
//! same.

mod client;
mod files;
pub(super) use files::path as home_path;
mod verify;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use rustls::{
    ClientConfig, ProtocolVersion, RootCertStore,
    pki_types::{CertificateDer, ServerName},
};
use tokio_rustls::TlsConnector;

use super::BoxIo;
use crate::{Access, ConnectError, ConnectErrorKind, Encryption, Identity, TlsMode, TlsSettings};
use verify::{Verifier, binding};

/// Settings with all the files read, ready for any number of connections.
#[derive(Clone)]
pub struct Tls {
    connector: TlsConnector,
    identity: Identity,
}

/// An encrypted stream and what is known about it.
pub struct Encrypted {
    pub stream: BoxIo,
    pub encryption: Encryption,
    /// The `tls-server-end-point` of RFC 5929, which ties a login to this very
    /// stream. Not every certificate has one.
    pub binding: Option<Vec<u8>>,
}

/// What clients of one kind of server have in common.
#[derive(Clone, Copy)]
pub struct Custom {
    /// The name of the protocol spoken inside, if servers want to hear it.
    pub protocol: Option<&'static [u8]>,
    /// Where in the user's home such clients look for files that aren't named.
    pub folder: Option<&'static str>,
}

/// What proves the server to be the right one.
enum Trust {
    Anyone,
    Authorities {
        roots: RootCertStore,
        /// The same certificates once more, as a server may show one of them.
        certificates: Vec<CertificateDer<'static>>,
        crl_file: Option<PathBuf>,
        /// Whether the name has to be right as well.
        name: bool,
    },
}

impl Tls {
    /// Reads the files, and asks for the passphrase of the client's key if it
    /// has one.
    pub async fn new(
        settings: &TlsSettings,
        access: &Access,
        custom: Custom,
    ) -> Result<Self, ConnectError> {
        let defaults = custom.folder.and_then(|folder| match cfg!(windows) {
            // Where libpq has them, without the dot.
            true => {
                let data = std::env::var_os("APPDATA")?;
                Some(PathBuf::from(data).join(folder.trim_start_matches('.')))
            }
            false => Some(std::env::home_dir()?.join(folder)),
        });
        let trust = {
            let (settings, defaults) = (settings.clone(), defaults.clone());
            files::blocking(move || trust(&settings, defaults.as_deref())).await?
        };
        let client = client::load(settings, defaults.as_deref(), access).await?;
        let identity = match &trust {
            Trust::Anyone => Identity::Unchecked,
            Trust::Authorities { name: false, .. } => Identity::Authority,
            Trust::Authorities { name: true, .. } => Identity::Host,
        };
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let verifier = Verifier::new(trust, provider.clone())?;
        let builder = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|error| ConnectError::invalid(error.to_string()))?
            .dangerous()
            // Whether it is checked, and how, is up to the settings.
            .with_custom_certificate_verifier(Arc::new(verifier));
        let mut config =
            match client {
                Some((certificates, key)) => builder
                    .with_client_auth_cert(certificates, key)
                    .map_err(|error| {
                        ConnectError::invalid(format!(
                            "The client certificate and its key can't be used: {error}."
                        ))
                    })?,
                None => builder.with_no_client_auth(),
            };
        config.alpn_protocols = custom.protocol.map(<[u8]>::to_vec).into_iter().collect();
        Ok(Self {
            connector: TlsConnector::from(Arc::new(config)),
            identity,
        })
    }

    /// Performs the handshake. `host` is the name the user gave the server.
    pub async fn encrypt(&self, stream: BoxIo, host: &str) -> Result<Encrypted, ConnectError> {
        let name = match ServerName::try_from(host.to_owned()) {
            Ok(name) => name,
            Err(_) if self.identity != Identity::Host => {
                ServerName::IpAddress(std::net::Ipv4Addr::UNSPECIFIED.into())
            }
            Err(_) => {
                return Err(untrusted(format!(
                    "“{host}” can't be checked against a certificate."
                )));
            }
        };
        let stream = self
            .connector
            .connect(name, stream)
            .await
            .map_err(|error| explain(&error, host))?;
        let (_, session) = stream.get_ref();
        let version = match session.protocol_version() {
            Some(ProtocolVersion::TLSv1_2) => "TLS 1.2",
            _ => "TLS 1.3",
        };
        let certificate = session.peer_certificates().and_then(<[_]>::first);
        let binding = certificate.and_then(|certificate| binding(certificate));
        Ok(Encrypted {
            encryption: Encryption {
                version: version.into(),
                identity: self.identity,
            },
            binding,
            stream: Box::new(stream),
        })
    }
}

/// Decides whom to trust, the way `libpq` does: an authority's certificate is
/// used wherever there is one, even if the mode doesn't demand it.
fn trust(settings: &TlsSettings, defaults: Option<&Path>) -> Result<Trust, ConnectError> {
    let checks = matches!(settings.mode, TlsMode::VerifyCa | TlsMode::VerifyFull);
    let name = settings.mode == TlsMode::VerifyFull;
    let default = |file: &str| Some(defaults?.join(file)).filter(|path| path.exists());
    let ca_file = match settings.ca_file.as_deref() {
        Some(TlsSettings::SYSTEM) => None,
        Some(file) => Some(files::path(file)),
        None => match default("root.crt") {
            Some(file) => Some(file),
            None if !checks => return Ok(Trust::Anyone),
            None => None,
        },
    };
    let crl_file = match &settings.crl_file {
        Some(file) => Some(files::path(file)),
        None => default("root.crl"),
    };
    let Some(ca_file) = ca_file else {
        // Anyone can get a certificate from a public authority, so without the
        // name it would prove nothing.
        if !name {
            return Err(ConnectError::invalid(
                "The system's authorities only help if the host name is checked too. \
                 Choose “Verify certificate and host name”, or a file with your own authority.",
            ));
        }
        return Ok(Trust::Authorities {
            roots: system_roots()?,
            certificates: Vec::new(),
            crl_file,
            name,
        });
    };
    let certificates = files::certificates(&ca_file)?;
    let mut roots = RootCertStore::empty();
    let (_, unusable) = roots.add_parsable_certificates(certificates.iter().cloned());
    // Very old ones are still fine if the server shows exactly the same.
    if unusable > 0 && certificates.is_empty() {
        return Err(ConnectError::invalid(format!(
            "{} holds no certificate that can be used.",
            ca_file.display()
        )));
    }
    Ok(Trust::Authorities {
        roots,
        certificates,
        crl_file,
        name,
    })
}

fn system_roots() -> Result<RootCertStore, ConnectError> {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    match roots.is_empty() {
        true => Err(ConnectError::invalid(
            "The system has no list of trusted authorities. Choose a file with one.",
        )),
        false => Ok(roots),
    }
}

fn untrusted(message: impl Into<String>) -> ConnectError {
    ConnectError::new(ConnectErrorKind::Untrusted, message)
}

fn explain(error: &std::io::Error, host: &str) -> ConnectError {
    let cause = error.get_ref().and_then(|cause| cause.downcast_ref());
    match cause {
        Some(cause) => describe(cause, host),
        None => ConnectError::unreachable(format!("The server broke off the encryption: {error}.")),
    }
}

/// What went wrong with the encryption, in words.
pub(crate) fn describe(error: &rustls::Error, host: &str) -> ConnectError {
    use rustls::{AlertDescription as Alert, CertificateError as Bad, Error};
    match error {
        Error::InvalidCertificate(bad) => untrusted(match bad {
            Bad::UnknownIssuer => {
                "The server's certificate isn't from an authority you trust.".into()
            }
            Bad::Expired | Bad::ExpiredContext { .. } => {
                "The server's certificate has expired.".into()
            }
            Bad::NotValidYet | Bad::NotValidYetContext { .. } => {
                "The server's certificate isn't valid yet.".into()
            }
            Bad::Revoked => "The server's certificate was taken back by its authority.".into(),
            Bad::NotValidForNameContext { presented, .. } if !presented.is_empty() => format!(
                "The server's certificate is for {}, not for {host}.",
                presented.join(", ")
            ),
            Bad::NotValidForName | Bad::NotValidForNameContext { .. } => {
                format!("The server's certificate isn't for {host}.")
            }
            // Shown by `rustls` for programmers only.
            Bad::Other(error) => format!("The server's certificate can't be trusted: {}.", error.0),
            other => format!("The server's certificate can't be trusted: {other}."),
        }),
        Error::AlertReceived(alert) => {
            let message = match alert {
                Alert::CertificateRequired | Alert::HandshakeFailure => {
                    "The server ended the handshake. It may ask for a client certificate."
                }
                Alert::UnknownCA
                | Alert::BadCertificate
                | Alert::CertificateUnknown
                | Alert::CertificateExpired
                | Alert::CertificateRevoked
                | Alert::UnsupportedCertificate
                | Alert::DecryptError
                | Alert::AccessDenied => "The server doesn't accept the client certificate.",
                other => {
                    return ConnectError::unreachable(format!(
                        "The server broke off the encryption: {other:?}."
                    ));
                }
            };
            ConnectError::new(ConnectErrorKind::Server, message)
        }
        other => ConnectError::unreachable(format!("The encryption failed: {other}.")),
    }
}
