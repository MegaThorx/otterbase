//! A keychain that forgets everything, to try the app with. Only ever run it
//! inside `scripts/hidden`, which has a bus of its own.

#[cfg(target_os = "linux")]
#[path = "../tests/mock/mod.rs"]
mod mock;

fn main() {
    if std::env::var("OTTERBASE_HIDDEN").is_err() {
        eprintln!("Run this inside scripts/hidden, or it would hide the real keychain.");
        std::process::exit(1);
    }
    #[cfg(target_os = "linux")]
    futures_lite::future::block_on(async {
        let bus = zbus::Connection::session().await.expect("a session bus");
        let _keychain = mock::serve(bus).await;
        std::future::pending::<()>().await;
    });
}
