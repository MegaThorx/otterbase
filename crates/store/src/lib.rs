//! What Otterbase remembers between runs, in one SQLite file.
//!
//! [`Store`] owns a thread that does all the reading and writing. Every method
//! returns at once with a [`Reply`], so the interface thread never waits for
//! the disk. Passwords never go in here; they belong into a [`Vault`].

mod connections;
mod diagrams;
mod documents;
mod error;
mod history;
mod keychain;
mod layouts;
mod migrate;
mod paths;
mod schedules;
mod secrets;
mod settings;
mod snippets;
mod store;

pub use connections::{Connections, Folder};
pub use diagrams::{Diagrams, Place, StoredDiagram};
pub use documents::{Documents, StoredDocument};
pub use error::StoreError;
pub use history::{History, HistoryEntry, HistoryFilter};
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub use keychain::SecretService;
pub use keychain::{keychain, unattended_keychain};
pub use layouts::Layouts;
pub use paths::data_dir;
pub use schedules::{RunState, Schedule, ScheduleRun, Schedules};
pub use secrets::{
    Known, MemorySecrets, NoSecrets, SecretError, SecretKey, SecretKind, Secrets, Vault,
};
pub use settings::Settings;
pub use snippets::{Snippet, Snippets};
pub use store::{Reply, Store};
