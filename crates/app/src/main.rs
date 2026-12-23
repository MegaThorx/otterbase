mod bench;
mod grid;
mod workspace;

use std::time::Instant;

use gpui_kit::{component::Theme, *};
use workspace::{CancelQuery, RunQuery, Workspace};

fn main() {
    let started = Instant::now();
    let core = match otterbase_core::Core::new() {
        Ok(core) => core,
        Err(error) => {
            eprintln!("Otterbase couldn't start its network threads: {error}");
            std::process::exit(1);
        }
    };
    let bench = std::env::args().any(|arg| arg == "--bench");

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            if bench {
                bench::mark(started, "  platform ready");
            }
            gpui_kit::init(cx);
            if bench {
                bench::mark(started, "  toolkit ready");
            }
            // Registered after the toolkit's own bindings, so these win inside the editor.
            cx.bind_keys([
                KeyBinding::new("ctrl-enter", RunQuery, Some("Input")),
                KeyBinding::new("ctrl-enter", RunQuery, Some("Otterbase")),
                KeyBinding::new("ctrl-f2", CancelQuery, None),
            ]);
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
                let workspace = cx.new(|cx| Workspace::new(core, window, cx));
                if bench {
                    bench::mark(started, "  window and GPU ready");
                    bench::start(started, workspace.clone(), window, cx);
                }
                workspace
            })
            .detach_and_log_err(cx);
        });
}
