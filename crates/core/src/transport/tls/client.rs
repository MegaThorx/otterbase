//! The certificate that shows the server who we are.

use std::path::Path;

use pkcs8::{EncryptedPrivateKeyInfo, der::Decode as _};
use rustls::pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer,
    pem::{PemObject as _, SectionKind},
};

use super::files;
use crate::{Access, ConnectError, ConnectErrorKind, Password, Question, TlsSettings};

type Client = (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>);

enum Key {
    Plain(PrivateKeyDer<'static>),
    /// PKCS #8 with a passphrase.
    Encrypted(Vec<u8>),
}

/// Finds the certificate and its key. Neither has to exist unless the settings
/// name them.
pub async fn load(
    settings: &TlsSettings,
    defaults: Option<&Path>,
    access: &Access,
) -> Result<Option<Client>, ConnectError> {
    let default = |file: &str| defaults.map(|folder| folder.join(file));
    let named = settings.certificate_file.as_deref().map(files::path);
    let Some(certificate) =
        named.or_else(|| default("postgresql.crt").filter(|path| path.exists()))
    else {
        return Ok(None);
    };
    let key_file = settings.key_file.as_deref().map(files::path);
    let key_file = key_file.or_else(|| default("postgresql.key").filter(|path| path.exists()));
    let Some(key_file) = key_file else {
        return Err(ConnectError::invalid(format!(
            "The client certificate {} needs a key file too.",
            certificate.display()
        )));
    };
    let shown = key_file.display().to_string();
    let (certificates, key) =
        files::blocking(move || Ok((files::certificates(&certificate)?, read_key(&key_file)?)))
            .await?;
    let key = match key {
        Key::Plain(key) => key,
        Key::Encrypted(bytes) => unlock(bytes, shown, access).await?,
    };
    Ok(Some((certificates, key)))
}

fn read_key(path: &Path) -> Result<Key, ConnectError> {
    check_private(path)?;
    let bytes = files::read(path)?;
    let unreadable = || {
        ConnectError::invalid(format!(
            "{} holds no private key that can be read.",
            path.display()
        ))
    };
    if !files::is_pem(&bytes) {
        return match EncryptedPrivateKeyInfo::from_der(&bytes) {
            Ok(_) => Ok(Key::Encrypted(bytes)),
            Err(_) => PrivateKeyDer::try_from(bytes)
                .map(Key::Plain)
                .map_err(|_| unreadable()),
        };
    }
    if let Ok(text) = std::str::from_utf8(&bytes) {
        if text.contains("-----BEGIN ENCRYPTED PRIVATE KEY-----") {
            let start = text.find("-----BEGIN ENCRYPTED").unwrap_or_default();
            let end = "-----END ENCRYPTED PRIVATE KEY-----";
            let len = text[start..].find(end).ok_or_else(unreadable)? + end.len();
            let (_, document) = pkcs8::der::SecretDocument::from_pem(&text[start..start + len])
                .map_err(|_| unreadable())?;
            return Ok(Key::Encrypted(document.as_bytes().to_vec()));
        }
        if text.contains("Proc-Type: 4,ENCRYPTED") {
            return Err(ConnectError::unsupported(format!(
                "{0} is encrypted in an old format. Convert it with: \
                 openssl pkcs8 -topk8 -in {0} -out new.key",
                path.display()
            )));
        }
    }
    let keys = <(SectionKind, Vec<u8>)>::pem_slice_iter(&bytes).filter_map(Result::ok);
    for (kind, der) in keys {
        if let Some(key) = PrivateKeyDer::from_pem(kind, der) {
            return Ok(Key::Plain(key));
        }
    }
    Err(unreadable())
}

/// Like `libpq` and `ssh`, refuses a key that others can read.
#[cfg(unix)]
fn check_private(path: &Path) -> Result<(), ConnectError> {
    use std::os::unix::fs::MetadataExt as _;
    let metadata = std::fs::metadata(path).map_err(|error| files::unreadable(path, &error))?;
    // A key that belongs to root may be shared with a group.
    let allowed = if metadata.uid() == 0 { 0o640 } else { 0o600 };
    match metadata.is_file() && metadata.mode() & 0o777 & !allowed & 0o077 != 0 {
        true => Err(ConnectError::invalid(format!(
            "Others can read the key {0}. Make it private with: chmod 600 {0}",
            path.display()
        ))),
        false => Ok(()),
    }
}

/// `libpq` doesn't look at it on Windows either, where a home folder is private.
#[cfg(not(unix))]
fn check_private(_: &Path) -> Result<(), ConnectError> {
    Ok(())
}

async fn unlock(
    bytes: Vec<u8>,
    file: String,
    access: &Access,
) -> Result<PrivateKeyDer<'static>, ConnectError> {
    let mut known = access.credentials().key_passphrase.clone();
    let mut refused = false;
    loop {
        let passphrase = match known.take() {
            Some(passphrase) => passphrase,
            None => {
                let question = Question::KeyPassphrase {
                    file: file.clone(),
                    refused,
                };
                access.ask(question).await.ok_or_else(|| {
                    ConnectError::new(
                        ConnectErrorKind::Authentication,
                        match refused {
                            true => format!("The passphrase for {file} is wrong."),
                            false => format!("The key {file} needs its passphrase."),
                        },
                    )
                })?
            }
        };
        let (attempt, secret) = (bytes.clone(), passphrase.clone());
        if let Some(key) = files::blocking(move || Ok(decrypt(&attempt, &secret))).await? {
            access.credentials().key_passphrase = Some(passphrase);
            return Ok(key);
        }
        access.credentials().key_passphrase = None;
        refused = true;
    }
}

fn decrypt(bytes: &[u8], passphrase: &Password) -> Option<PrivateKeyDer<'static>> {
    let info = EncryptedPrivateKeyInfo::from_der(bytes).ok()?;
    let key = info.decrypt(passphrase.reveal()).ok()?;
    Some(PrivatePkcs8KeyDer::from(key.as_bytes().to_vec()).into())
}
