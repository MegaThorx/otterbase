//! The keychain of the system the app runs on.

use std::sync::Arc;

use crate::Secrets;

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
mod secret_service;

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub use secret_service::SecretService;

/// GNOME Keyring, KWallet, or whatever else speaks the Secret Service
/// protocol.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn keychain() -> Arc<dyn Secrets> {
    Arc::new(SecretService::default())
}

/// The keychains of macOS and Windows go here.
#[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
pub fn keychain() -> Arc<dyn Secrets> {
    Arc::new(crate::NoSecrets)
}
