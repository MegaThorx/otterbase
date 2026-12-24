mod bench;
mod cli;
mod features;
mod guard;
mod registry;
mod schedule;
mod shell;
mod state;
#[cfg(test)]
mod tests;
mod ui;

use std::{
    process::ExitCode,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{component::Theme, *};
use otterbase_core::{Core, transfer};
use otterbase_store::{NoSecrets, Store, Vault};
use registry::{Registry, commands};
use shell::Workspace;

fn main() -> ExitCode {
    otterbase_core::transport::askpass::answer_if_asked();
    // Before anything that needs a display.
    if let Some(code) = cli::run() {
        return code;
    }
    let started = Instant::now();
    let core = match Core::new() {
        Ok(core) => core,
        Err(error) => {
            eprintln!("Otterbase couldn't start its network threads: {error}");
            return ExitCode::FAILURE;
        }
    };
    let bench = std::env::args().any(|arg| arg == "--bench");
    // Measuring starts empty and leaves nothing behind.
    let (store, opened) = match bench {
        true => {
            let store = Store::in_memory();
            let opened = store.flush();
            (store, opened)
        }
        false => Store::open(otterbase_store::data_dir()),
    };

    gpui_kit::application()
        // All icons, so that features can use any without a shared list.
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            if bench {
                bench::mark(started, "  platform ready");
            }
            gpui_kit::init(cx);
            if bench {
                bench::mark(started, "  toolkit ready");
            }
            let keychain = match bench {
                true => Arc::new(NoSecrets),
                false => otterbase_store::keychain(),
            };
            init(core, store, Vault::new(keychain), cx);
            App::on_app_quit(cx, |_| {
                // They need their connections to stop, so they go first.
                transfer::stop_all(Duration::from_secs(3));
                otterbase_core::debug::stop_all(Duration::from_secs(3));
                async {}
            })
            .detach();
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(1280.), px(800.)), cx)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Otterbase".into()),
                    ..Default::default()
                }),
                app_id: Some("otterbase".into()),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                Theme::sync_system_appearance(Some(window), cx);
                let workspace = cx.new(|cx| Workspace::new(window, cx));
                if bench {
                    bench::mark(started, "  window and GPU ready");
                    bench::start(started, window, cx);
                }
                shell::start(opened, window, cx);
                workspace
            })
            .detach_and_log_err(cx);
        });
    ExitCode::SUCCESS
}

/// Sets up everything that doesn't need a window.
fn init(core: Core, store: Store, vault: Vault, cx: &mut App) {
    cx.set_global(registry());
    ui::grid::bind(cx);
    commands::bind(cx);
    // Above the status bar, where they cover no toolbar and no "Save".
    let notices = &mut Theme::global_mut(cx).notification;
    notices.placement = Anchor::BottomRight;
    notices.margins.bottom = px(44.);
    state::init(core, store, vault, cx);
}

/// Everything the shell and the features bring.
fn registry() -> Registry {
    let mut registry = Registry::default();
    shell::register(&mut registry);
    for register in features::ALL {
        register(&mut registry);
    }
    registry
}
