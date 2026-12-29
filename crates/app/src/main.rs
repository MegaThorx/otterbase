// Otherwise a console opens next to the window. `otterbase.com` is for those
// who want one, see `crates/console`.
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod bench;
mod cli;
mod crash;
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

use gpui_kit::{
    component::{Theme, TitleBar},
    *,
};
use otterbase_core::{Core, transfer};
use otterbase_store::{NoSecrets, Store, Vault};
use registry::{Registry, commands};
use shell::Workspace;

fn main() -> ExitCode {
    crash::install();
    #[cfg(feature = "driver")]
    crash::panic_if_asked();
    otterbase_core::transport::askpass::answer_if_asked();
    #[cfg(windows)]
    if std::env::args_os().len() > 1 {
        use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        // SAFETY: it has no conditions. Without a console, there is none to
        // write to, which is fine.
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
    // Before anything that needs a display.
    if let Some(code) = cli::run() {
        return code;
    }
    let started = Instant::now();
    let core = match Core::new() {
        Ok(core) => core,
        Err(error) => {
            fail(&format!(
                "Otterbase couldn't start its network threads: {error}"
            ));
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
        .with_assets(ui::Assets)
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
            if !bench {
                features::crash::look_in(crash::folder(), cx);
            }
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
                    // In the middle of our own title bar.
                    traffic_light_position: Some(point(px(16.), px(17.))),
                    ..TitleBar::title_bar_options()
                }),
                // The bar moves the window itself.
                app_owns_titlebar_drag: true,
                // The system may insist on its own. Then ours has no buttons.
                window_decorations: Some(WindowDecorations::Client),
                // The name of the `.desktop` file, which has the icon.
                app_id: Some("otterbase".into()),
                #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                icon: icon(),
                ..Default::default()
            };
            let window = gpui_kit::open_window(options, cx, move |window, cx| {
                Theme::sync_system_appearance(Some(window), cx);
                features::appearance::apply(window, cx);
                let workspace = cx.new(|cx| Workspace::new(window, cx));
                if bench {
                    bench::mark(started, "  window and GPU ready");
                    bench::start(started, window, cx);
                }
                shell::start(opened, window, cx);
                workspace
            });
            cx.spawn(async move |_| {
                if let Err(error) = window.await {
                    fail(&format!("Otterbase couldn't open its window: {error:#}"));
                }
            })
            .detach();
        });
    bench::exit_code()
}

/// Ends the program, as nothing would be left of it to see.
fn fail(message: &str) -> ! {
    eprintln!("{message}");
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};
        let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<_>>();
        let (text, title) = (wide(message), wide("Otterbase"));
        // SAFETY: both end with a zero and outlive the call.
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                MB_ICONERROR,
            )
        };
    }
    std::process::exit(1)
}

/// For X11, which gets it from the program itself.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn icon() -> Option<Arc<image::RgbaImage>> {
    let picture = include_bytes!("../../../assets/icon/128.png");
    let picture = image::load_from_memory_with_format(picture, image::ImageFormat::Png);
    Some(Arc::new(picture.ok()?.into_rgba8()))
}

/// Sets up everything that doesn't need a window.
fn init(core: Core, store: Store, vault: Vault, cx: &mut App) {
    cx.set_global(registry());
    features::appearance::init(cx);
    ui::grid::bind(cx);
    ui::menus::init(cx);
    commands::bind(cx);
    // Below the title bar.
    let notices = &mut Theme::global_mut(cx).notification;
    notices.placement = Anchor::TopRight;
    notices.margins.top = px(56.);
    notices.margins.right = px(20.);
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
