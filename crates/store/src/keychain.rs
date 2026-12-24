//! The keychain of the system the app runs on.

use std::sync::Arc;

use crate::Secrets;

#[cfg(windows)]
mod credential_manager;
#[cfg(target_os = "macos")]
mod macos;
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

/// The same for work that nobody watches: it never asks for anything, and says
/// that the keychain is locked instead.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub fn unattended_keychain() -> Arc<dyn Secrets> {
    Arc::new(SecretService::default().unattended())
}

#[cfg(target_os = "macos")]
pub fn keychain() -> Arc<dyn Secrets> {
    Arc::new(macos::Keychain::default())
}

#[cfg(target_os = "macos")]
pub fn unattended_keychain() -> Arc<dyn Secrets> {
    Arc::new(macos::Keychain::unattended())
}

#[cfg(windows)]
pub fn keychain() -> Arc<dyn Secrets> {
    Arc::new(credential_manager::CredentialManager)
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "macos",
    windows
)))]
pub fn keychain() -> Arc<dyn Secrets> {
    Arc::new(crate::NoSecrets)
}

#[cfg(not(any(target_os = "linux", target_os = "freebsd", target_os = "macos")))]
pub fn unattended_keychain() -> Arc<dyn Secrets> {
    keychain()
}
