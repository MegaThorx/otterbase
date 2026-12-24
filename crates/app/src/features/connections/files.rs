//! Databases that are files: choosing them, making new ones, and opening what
//! was dropped on the window or named on the command line.

use std::path::{Path, PathBuf};

use gpui_kit::{App, AppContext as _, PathPromptOptions, Window};
use otterbase_core::{ConnectionParams, ConnectionProfile, Credentials, driver, parse_url};
use uuid::Uuid;

use super::quick;
use crate::{
    features::query,
    shell,
    state::{State, notices, settings},
};

const RECENT: &str = "connections.recent_files";
const MAX_RECENT: usize = 10;

/// Paths of databases that were opened, the latest first.
pub fn recent(cx: &App) -> Vec<String> {
    settings::get(RECENT, cx).unwrap_or_default()
}

pub fn remember(path: &str, cx: &mut App) {
    let mut recent = recent(cx);
    if recent.first().is_some_and(|first| first == path) {
        return;
    }
    recent.retain(|other| other != path);
    recent.insert(0, path.to_owned());
    recent.truncate(MAX_RECENT);
    settings::set(RECENT, Some(recent), cx);
}

/// Uses the connection there is for a file, or opens one that is gone after
/// this run.
pub fn connect(params: ConnectionParams, credentials: Credentials, cx: &mut App) -> Uuid {
    let connections = State::global(cx).connections.clone();
    let known = connections.read(cx).profiles().find(|profile| {
        // Two databases in memory are never the same.
        params.is_file()
            && params.file != ConnectionParams::IN_MEMORY
            && profile.params.file == params.file
            && (profile.params == params || params.options.is_empty() && !params.read_only)
    });
    let known = known.map(|profile| profile.id);
    let profile = ConnectionProfile::new(params);
    connections.update(cx, |connections, cx| {
        let id = known.unwrap_or(profile.id);
        if known.is_none() {
            connections.add_temporary(profile, cx);
        }
        connections.set_active(id, cx);
        if connections.connection(id).is_none() {
            connections.open_with(id, credentials, cx);
        }
        id
    })
}

/// Opens each file that is a database, and says so if one isn't.
pub fn open(paths: &[PathBuf], window: &mut Window, cx: &mut App) {
    let paths = paths.to_vec();
    let work = cx.background_spawn(async move {
        let sort = |path: PathBuf| match driver::by_file(&path) {
            Some(_) => Ok(path),
            None => Err(path),
        };
        paths.into_iter().map(sort).collect::<Vec<_>>()
    });
    window
        .spawn(cx, async move |cx| {
            let sorted = work.await;
            let _ = cx.update(|window, cx| {
                for path in sorted {
                    match path {
                        Ok(path) => open_text(&path.to_string_lossy(), window, cx),
                        Err(path) => {
                            let name = path.file_name().unwrap_or(path.as_os_str());
                            let title = format!("{} can't be opened", name.to_string_lossy());
                            notices::error(title, "It isn't a database file.", cx);
                        }
                    }
                }
            });
        })
        .detach();
}

/// Opens a URL or a path, with a first query if there is nothing else.
pub fn open_text(text: &str, window: &mut Window, cx: &mut App) {
    match quick::open(text, cx) {
        Ok(id) => {
            if shell::documents(cx).read(cx).is_empty() {
                query::open(sample(text), Some(id), window, cx);
            }
        }
        Err(error) => notices::error("This can't be opened", error.message, cx),
    }
}

pub fn sample(url: &str) -> &'static str {
    match parse_url(url).is_ok_and(|(params, _)| params.is_file()) {
        true => "select * from sqlite_schema;\n",
        false => "select * from information_schema.tables;\n",
    }
}

pub fn choose(window: &mut Window, cx: &mut App) {
    let paths = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: true,
        prompt: None,
    });
    window
        .spawn(cx, async move |cx| {
            if let Ok(Ok(Some(paths))) = paths.await {
                let _ = cx.update(|window, cx| open(&paths, window, cx));
            }
        })
        .detach();
}

pub fn create(window: &mut Window, cx: &mut App) {
    let Some(driver) = driver::ALL.iter().find(|driver| driver.is_file()) else {
        return;
    };
    let folder = std::env::home_dir().unwrap_or_default();
    let path = cx.prompt_for_new_path(&folder, Some("database.db"));
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            let path = path.to_string_lossy().into_owned();
            let new = path.clone();
            let work = cx.background_spawn(async move { driver.create_file(&new) });
            let result = work.await;
            let _ = cx.update(|window, cx| match result {
                Ok(()) => open_text(&path, window, cx),
                Err(error) => notices::error("There is no new database", error.message, cx),
            });
        })
        .detach();
}

/// What to call a path in a list: its name, and the folder it is in.
pub fn name_and_folder(path: &str) -> (String, String) {
    let path = Path::new(path);
    let text = |path: Option<&Path>| path.map(|path| path.to_string_lossy().into_owned());
    let folder = text(path.parent()).unwrap_or_default();
    let home = std::env::home_dir().map(|home| home.to_string_lossy().into_owned());
    let short = home
        .filter(|home| home.len() > 1)
        .and_then(|home| Some(format!("~{}", folder.strip_prefix(&home)?)));
    let name = text(path.file_name().map(Path::new)).unwrap_or_default();
    (name, short.unwrap_or(folder))
}
