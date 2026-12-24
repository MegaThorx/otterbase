//! `otterbase.com`, which Windows takes before `otterbase.exe` when somebody
//! types `otterbase`. The app is a program with windows, and a shell never
//! waits for those. This one waits, and passes on the exit code.

#[cfg(windows)]
fn main() {
    use std::process::Command;

    use windows_sys::{Win32::System::Console::SetConsoleCtrlHandler, core::BOOL};

    /// The app hears it too and ends by itself, which may take a moment.
    unsafe extern "system" fn wait_for_the_app(_: u32) -> BOOL {
        1
    }

    // SAFETY: the function lives as long as the program.
    unsafe { SetConsoleCtrlHandler(Some(wait_for_the_app), 1) };
    let ended = std::env::current_exe().and_then(|path| {
        let app = path.with_file_name("otterbase.exe");
        Command::new(app).args(std::env::args_os().skip(1)).status()
    });
    std::process::exit(match ended {
        Ok(status) => status.code().unwrap_or(1),
        Err(error) => {
            eprintln!("otterbase.exe can't be started: {error}");
            1
        }
    });
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Only Windows needs this program. Start otterbase instead.");
    std::process::exit(1);
}
