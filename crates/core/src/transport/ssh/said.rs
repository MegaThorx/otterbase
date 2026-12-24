//! What `ssh` says while it runs.

use std::sync::{Mutex, PoisonError};

use tokio::{
    io::{AsyncBufReadExt as _, BufReader},
    process::ChildStderr,
};

use super::messages;

/// Lines of `ssh` that are kept for messages.
const MAX_LINES: usize = 60;

#[derive(Debug, Default)]
pub struct Said {
    pub lines: Vec<String>,
    pub channel_problem: Option<String>,
    /// Whether it has logged in. It only says so if it is asked to be verbose.
    pub is_in: bool,
}

pub async fn listen(stderr: Option<ChildStderr>, said: &Mutex<Said>) {
    let Some(stderr) = stderr else { return };
    let mut lines = BufReader::new(stderr).split(b'\n');
    while let Ok(Some(line)) = lines.next_segment().await {
        let line = String::from_utf8_lossy(&line).trim_end().to_owned();
        let mut said = said.lock().unwrap_or_else(PoisonError::into_inner);
        if line.starts_with("Authenticated to ") {
            said.is_in = true;
            continue;
        }
        if line.starts_with("Transferred: ") || line.starts_with("Bytes per second: ") {
            continue;
        }
        if let Some(problem) = messages::channel_problem(&line) {
            said.channel_problem = Some(problem);
        }
        if said.lines.len() == MAX_LINES {
            said.lines.remove(0);
        }
        said.lines.push(line);
    }
}
