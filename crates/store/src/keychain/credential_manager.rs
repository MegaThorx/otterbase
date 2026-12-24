use std::{io, ptr::null_mut, slice};

use otterbase_core::Password;
use windows_sys::Win32::{
    Foundation::{ERROR_NO_SUCH_LOGON_SESSION, ERROR_NOT_FOUND, FILETIME},
    Security::Credentials::{
        CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW,
        CredDeleteW, CredFree, CredReadW, CredWriteW,
    },
};

use crate::{SecretError, SecretKey, Secrets};

/// The Credential Manager of Windows. It is open whenever the user is logged
/// in, so it never asks for anything.
pub struct CredentialManager;

impl Secrets for CredentialManager {
    fn get(&self, key: SecretKey) -> Result<Option<Password>, SecretError> {
        let name = wide(&name(key));
        let mut found: *mut CREDENTIALW = null_mut();
        // SAFETY: the name ends with a zero, and `found` can be written to.
        if unsafe { CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &raw mut found) } == 0 {
            return match last_error() {
                ERROR_NOT_FOUND => Ok(None),
                code => Err(explain(code)),
            };
        }
        // SAFETY: it worked, so this is an entry with as many bytes as it says,
        // which is ours until it is freed. Without a secret there may be no
        // pointer to one.
        let text = unsafe {
            let entry = &*found;
            let bytes = match entry.CredentialBlob.is_null() {
                true => &[],
                false => {
                    slice::from_raw_parts(entry.CredentialBlob, entry.CredentialBlobSize as usize)
                }
            };
            let text = std::str::from_utf8(bytes).map(Password::new);
            CredFree(found.cast());
            text
        };
        text.map(Some)
            .map_err(|_| SecretError::Other("an entry isn't text".into()))
    }

    fn set(&self, key: SecretKey, label: &str, secret: &Password) -> Result<(), SecretError> {
        let secret = secret.reveal().as_bytes();
        let size = match u32::try_from(secret.len()) {
            Ok(size) if size <= CRED_MAX_CREDENTIAL_BLOB_SIZE => size,
            _ => return Err(SecretError::Other("the secret is too long for it".into())),
        };
        let mut name = wide(&name(key));
        let mut label = wide(label);
        let entry = CREDENTIALW {
            Flags: 0,
            Type: CRED_TYPE_GENERIC,
            TargetName: name.as_mut_ptr(),
            Comment: null_mut(),
            LastWritten: FILETIME::default(),
            CredentialBlobSize: size,
            // It is only read, whatever the type says.
            CredentialBlob: secret.as_ptr().cast_mut(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: null_mut(),
            TargetAlias: null_mut(),
            // Shown next to the name.
            UserName: label.as_mut_ptr(),
        };
        // SAFETY: everything the entry points to lives until the end.
        match unsafe { CredWriteW(&raw const entry, 0) } {
            0 => Err(explain(last_error())),
            _ => Ok(()),
        }
    }

    fn remove(&self, key: SecretKey) -> Result<(), SecretError> {
        let name = wide(&name(key));
        // SAFETY: the name ends with a zero.
        if unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) } != 0 {
            return Ok(());
        }
        match last_error() {
            ERROR_NOT_FOUND => Ok(()),
            code => Err(explain(code)),
        }
    }
}

/// What an entry is found by. Never change it, or saved passwords are lost.
fn name(key: SecretKey) -> String {
    format!("otterbase/{}/{}", key.connection, key.kind.name())
}

fn wide(text: &str) -> Vec<u16> {
    // A zero in the middle would cut it off.
    let text = text.encode_utf16().filter(|unit| *unit != 0);
    text.chain([0]).collect()
}

fn last_error() -> u32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32
}

fn explain(code: u32) -> SecretError {
    match code {
        ERROR_NO_SUCH_LOGON_SESSION => SecretError::Unavailable,
        code => {
            let text = io::Error::from_raw_os_error(code as i32).to_string();
            SecretError::Other(text.trim_end_matches('.').to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::SecretKind;

    /// Leaves nothing behind, as every run has a key of its own.
    #[test]
    fn keeps_replaces_and_forgets() {
        let key = |kind| SecretKey {
            connection: Uuid::new_v4(),
            kind,
        };
        let (one, other) = (key(SecretKind::Password), key(SecretKind::Ssh));
        let keychain = CredentialManager;
        assert_eq!(keychain.get(one), Ok(None));
        for text in ["first", "zweites „Wort“ 🦦", ""] {
            let secret = Password::new(text);
            keychain.set(one, "Otterbase: test", &secret).unwrap();
            assert_eq!(keychain.get(one), Ok(Some(secret)));
        }
        assert_eq!(keychain.get(other), Ok(None));
        keychain.remove(one).unwrap();
        keychain.remove(one).unwrap();
        assert_eq!(keychain.get(one), Ok(None));
        let long = Password::new("x".repeat(CRED_MAX_CREDENTIAL_BLOB_SIZE as usize + 1));
        assert!(keychain.set(one, "Otterbase: test", &long).is_err());
        assert_eq!(keychain.get(one), Ok(None));
    }
}
