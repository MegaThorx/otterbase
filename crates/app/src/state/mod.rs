//! What the whole app shares. Each part is an entity of its own: subscribe to
//! its events to hear about changes, and never block in its methods.

pub mod catalogs;
pub mod connections;
pub mod jobs;
pub mod links;
pub mod notices;
pub mod settings;
pub mod work;

use std::rc::Rc;

use gpui_kit::{App, AppContext as _, Entity, Global};
use otterbase_core::Core;
use otterbase_store::{Store, Vault};

use catalogs::Catalogs;
use connections::Connections;
use jobs::Jobs;
use links::Links;
use notices::Notices;
use settings::SettingValues;

pub struct State {
    pub core: Rc<Core>,
    pub store: Store,
    pub connections: Entity<Connections>,
    pub catalogs: Entity<Catalogs>,
    pub jobs: Entity<Jobs>,
    pub links: Entity<Links>,
    pub notices: Entity<Notices>,
}

impl Global for State {}

impl State {
    pub fn global(cx: &App) -> &Self {
        cx.global()
    }
}

pub fn init(core: Core, store: Store, vault: Vault, cx: &mut App) {
    let core = Rc::new(core);
    let connections = cx.new(|cx| Connections::new(core.clone(), store.clone(), vault, cx));
    let state = State {
        catalogs: cx.new(|cx| Catalogs::new(&connections, cx)),
        jobs: cx.new(|_| Jobs::default()),
        links: cx.new(|_| Links::new(store.clone())),
        notices: cx.new(|_| Notices::default()),
        connections,
        core,
        store,
    };
    cx.set_global(state);
    cx.set_global(SettingValues::default());
}
