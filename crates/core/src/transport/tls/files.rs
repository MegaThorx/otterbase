use std::{
    fs, io,
    path::{Path, PathBuf},
};

use rustls::pki_types::{
    CertificateDer, CertificateRevocationListDer,
    pem::{Error as PemError, PemObject as _},
};

use crate::{ConnectError, ConnectErrorKind};

/// A file as the user wrote it, where `~` is the home folder.
pub fn path(text: &str) -> PathBuf {
    let below = text.strip_prefix("~/");
    let below = below.or_else(|| text.strip_prefix(r"~\").filter(|_| cfg!(windows)));
    match (below, std::env::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(text),
    }
}

/// Reading files and deriving keys would hold up the network threads.
pub async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, ConnectError> + Send + 'static,
) -> Result<T, ConnectError> {
    let done = tokio::task::spawn_blocking(work).await;
    done.unwrap_or_else(|_| {
        Err(ConnectError::new(
            ConnectErrorKind::Invalid,
            "Reading the certificates stopped unexpectedly.",
        ))
    })
}

pub fn read(path: &Path) -> Result<Vec<u8>, ConnectError> {
    fs::read(path).map_err(|error| unreadable(path, &error))
}

pub fn unreadable(path: &Path, error: &io::Error) -> ConnectError {
    ConnectError::invalid(match error.kind() {
        io::ErrorKind::NotFound => format!("{} doesn't exist.", path.display()),
        _ => format!("{} can't be read: {error}.", path.display()),
    })
}

/// Every certificate in a file, whether it is PEM or DER.
pub fn certificates(path: &Path) -> Result<Vec<CertificateDer<'static>>, ConnectError> {
    let bytes = read(path)?;
    if !is_pem(&bytes) {
        return Ok(vec![CertificateDer::from(bytes)]);
    }
    let found = CertificateDer::pem_slice_iter(&bytes).collect::<Result<Vec<_>, _>>();
    not_empty(found, path, "certificate")
}

pub fn revocations(
    path: &Path,
) -> Result<Vec<CertificateRevocationListDer<'static>>, ConnectError> {
    let bytes = read(path)?;
    if !is_pem(&bytes) {
        return Ok(vec![CertificateRevocationListDer::from(bytes)]);
    }
    let found = CertificateRevocationListDer::pem_slice_iter(&bytes).collect::<Result<Vec<_>, _>>();
    not_empty(found, path, "revocation list")
}

pub fn is_pem(bytes: &[u8]) -> bool {
    bytes.windows(11).any(|window| window == b"-----BEGIN ")
}

fn not_empty<T>(
    found: Result<Vec<T>, PemError>,
    path: &Path,
    what: &str,
) -> Result<Vec<T>, ConnectError> {
    match found {
        Ok(found) if !found.is_empty() => Ok(found),
        _ => Err(ConnectError::invalid(format!(
            "{} holds no {what} that can be read.",
            path.display()
        ))),
    }
}
