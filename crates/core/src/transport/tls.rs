//! Encryption. Not built yet: this file is where it goes.
//!
//! A driver asks its server for encryption in its own protocol and then calls
//! [`encrypt`] on the same stream. The driver's cancel request does the same.

use super::BoxIo;
use crate::{ConnectError, TlsSettings};

/// Whether [`encrypt`] works in this build. Until then `prefer` means plain.
pub const AVAILABLE: bool = false;

/// Performs the TLS handshake for `host` and returns the readable stream.
pub async fn encrypt(_: BoxIo, _host: &str, _: &TlsSettings) -> Result<BoxIo, ConnectError> {
    Err(ConnectError::unsupported(
        "Encrypted connections aren't supported yet.",
    ))
}
