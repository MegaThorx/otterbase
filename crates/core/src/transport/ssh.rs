//! SSH tunnels. Not built yet: this file is where they go.
//!
//! The plan is one `ssh -W host:port` process per stream, whose standard input
//! and output are the stream, returned with [`Endpoint::Remote`]. The system's
//! OpenSSH then handles configuration, agents, and jump hosts.
//!
//! [`Endpoint::Remote`]: super::Endpoint::Remote

use std::sync::Arc;

use super::Transport;
use crate::{ConnectError, SshSettings};

pub(super) fn transport(_: &SshSettings) -> Result<Arc<dyn Transport>, ConnectError> {
    Err(ConnectError::unsupported(
        "SSH tunnels aren't supported yet.",
    ))
}
