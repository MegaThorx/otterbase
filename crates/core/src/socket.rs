//! Sockets that only the user can reach, as they are in a private folder.
//!
//! On Windows, named pipes do the same, and [`PipeListener`] is one there. Only
//! the programs of PostgreSQL don't know them, so a [`Listener`] is a real
//! socket on every system.

#[cfg_attr(unix, path = "socket/unix.rs")]
#[cfg_attr(windows, path = "socket/windows.rs")]
mod system;

pub use system::{Listener, PipeListener, Stream, connect, connect_pipe};

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;
    use crate::private::private_folder;

    #[tokio::test]
    async fn both_sides_can_talk() {
        if std::env::var_os("OTTERBASE_TEST_WINE").is_some() {
            eprintln!("SKIPPED: Wine has no sockets in folders");
            return;
        }
        let folder = private_folder().unwrap();
        let path = folder.path().join("a");
        let listener = Listener::bind(&path).unwrap();
        for text in ["one", "two"] {
            let (one, two) = tokio::join!(connect(&path), listener.accept());
            let (mut one, mut two) = (one.unwrap(), two.unwrap());
            one.write_all(text.as_bytes()).await.unwrap();
            one.shutdown().await.unwrap();
            let mut said = String::new();
            two.read_to_string(&mut said).await.unwrap();
            assert_eq!(said, text);
            // The other direction is still open.
            two.write_all(b"yes").await.unwrap();
            drop(two);
            said.clear();
            one.read_to_string(&mut said).await.unwrap();
            assert_eq!(said, "yes");
        }
    }

    #[tokio::test]
    async fn programs_find_the_pipe() {
        let folder = private_folder().unwrap();
        let mut listener = PipeListener::open(&folder.path().join("a")).unwrap();
        let name = listener.name().to_owned();
        let others: Vec<_> = (0..8)
            .map(|_| {
                let name = name.clone();
                std::thread::spawn(move || {
                    let mut stream = connect_pipe(&name).unwrap();
                    stream.write_all(b"?").unwrap();
                    let mut said = String::new();
                    stream.read_to_string(&mut said).unwrap();
                    said
                })
            })
            .collect();
        for _ in &others {
            let mut stream = listener.accept().await.unwrap();
            assert_eq!(stream.read_u8().await.unwrap(), b'?');
            stream.write_all(b"yes").await.unwrap();
        }
        for other in others {
            // A pipe only closes while the runtime goes on.
            let said = tokio::task::spawn_blocking(|| other.join().unwrap());
            assert_eq!(said.await.unwrap(), "yes");
        }
    }
}
