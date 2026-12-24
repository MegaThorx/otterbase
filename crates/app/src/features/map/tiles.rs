//! Pictures from the internet behind the shapes, if the user wants them.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{
    component::{
        Sizable as _, WindowExt as _,
        button::Button,
        dialog::DialogId,
        input::InputState,
        setting::{SettingField, SettingItem},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::geo::{
    Bounds as Part, Camera,
    tiles::{self, CONNECTIONS, Tile, Tiles},
};

use crate::{
    features::transfer::parts::{hint, input},
    registry::{Registry, Setting, SettingRow, switch},
    ui,
};

/// Off, as the server learns what is looked at.
pub static ON: Setting<bool> = Setting::new("map.tiles", false);
const OSM: &str = "https://tile.openstreetmap.org/{z}/{x}/{y}.png";
static SERVER: Setting<Option<String>> = Setting::new("map.tile_server", None);
static CREDIT: Setting<Option<String>> = Setting::new("map.tile_credit", None);

/// Pictures that are kept in memory.
const MAX_KEPT: usize = 400;
/// After a failure, the server is left alone for a while.
const PAUSE: Duration = Duration::from_secs(60);

pub fn register(registry: &mut Registry) {
    registry.setting(SettingRow::new("Map", |_| {
        switch(
            &ON,
            "Map tiles from the internet",
            "Shows streets and places behind your shapes. The tile server then sees which area \
             you look at and your internet address, but never your shapes or values.",
        )
    }));
    registry.setting(SettingRow::new("Map", |_| {
        let field = SettingField::render(|_, _, cx| {
            let address = address(cx);
            let host = address.split('/').nth(2).unwrap_or_default().to_owned();
            Button::new("tile-server")
                .label(format!("{host}…"))
                .small()
                .on_click(|_, window, cx| show(window, cx))
        });
        SettingItem::new("Tile server", field)
            .description("Where the map tiles come from. Follow the rules of the server.")
    }));
}

struct ServerForm {
    address: Entity<InputState>,
    credit: Entity<InputState>,
    error: Option<SharedString>,
    dialog: Option<DialogId>,
}

fn show(window: &mut Window, cx: &mut App) {
    let (address, credit) = (address(cx), credit(cx));
    let form = cx.new(|cx| ServerForm {
        address: cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(OSM)
                .default_value(address)
        }),
        credit: cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(OSM_CREDIT)
                .default_value(credit)
        }),
        error: None,
        dialog: None,
    });
    let first = form.read(cx).address.clone();
    let shown = form.clone();
    let id = window.open_dialog(cx, move |dialog, _, _| {
        let submitted = shown.clone();
        dialog
            .title("Tile server")
            .w(px(620.))
            .overlay_closable(false)
            .child(shown.clone())
            .footer(ui::dialog_footer("Save"))
            .on_ok(move |_, window, cx| {
                submitted.update(cx, |form, cx| form.submit(window, cx));
                false
            })
    });
    form.update(cx, |form, _| form.dialog = Some(id));
    first.update(cx, |first, cx| {
        first.focus(window, cx);
        first.select_all(window, cx);
    });
    ui::hold_focus(window, cx);
}

impl ServerForm {
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let own = |text: String, usual: &str| (!text.is_empty() && text != usual).then_some(text);
        let address = own(text(&self.address), OSM);
        let credit = own(text(&self.credit), OSM_CREDIT);
        let problem = address
            .as_deref()
            .and_then(|a| tiles::check_address(a).err());
        if let Some(problem) = problem {
            self.error = Some(problem.into());
            return cx.notify();
        }
        SERVER.set(address, cx);
        CREDIT.set(credit, cx);
        if let Some(dialog) = self.dialog.take() {
            window.close_dialog_by_id(dialog, cx);
        }
    }
}

impl Render for ServerForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_2()
            .child(input("Address", &self.address))
            .child(hint("With {z}, {x}, and {y} for the place of a tile.", cx))
            .child(input("Credit", &self.credit))
            .child(hint(
                "Whom to thank on the map, as the license asks for.",
                cx,
            ))
            .children(self.error.clone().map(|error| ui::banner(error, true, cx)))
    }
}

const OSM_CREDIT: &str = "© OpenStreetMap contributors";

fn address(cx: &App) -> String {
    SERVER.get(cx).unwrap_or_else(|| OSM.into())
}

pub fn credit(cx: &App) -> String {
    CREDIT.get(cx).unwrap_or_else(|| OSM_CREDIT.into())
}

/// Where the license is explained, if that is known.
pub fn license(cx: &App) -> Option<&'static str> {
    let is_osm = SERVER.get(cx).is_none() && CREDIT.get(cx).is_none();
    is_osm.then_some("https://www.openstreetmap.org/copyright")
}

/// The pictures of one map.
#[derive(Default)]
pub struct Layer {
    address: String,
    source: Option<Tiles>,
    ready: HashMap<Tile, Arc<RenderImage>>,
    failed: HashSet<Tile>,
    fetching: HashMap<Tile, Task<()>>,
    /// Those on the screen, the ones in the middle first.
    wanted: Vec<Tile>,
    paused: Option<Instant>,
    pub problem: Option<SharedString>,
}

/// Whoever has a layer.
pub trait HasLayer: Sized + 'static {
    fn layer(&mut self) -> &mut Layer;
}

impl Layer {
    /// Forgets everything if there is another server now.
    fn check(&mut self, cx: &mut App) {
        let address = address(cx);
        if self.address == address && self.source.is_some() {
            return;
        }
        self.clear(cx);
        if let Some(folder) = otterbase_store::data_dir() {
            let folder = folder.join("tiles");
            self.source = Some(Tiles::new(&address, &folder));
            cx.background_spawn(async move {
                // What can't be removed now goes next time.
                let _ = Tiles::tidy(&folder);
            })
            .detach();
        }
        self.address = address;
    }

    pub fn clear(&mut self, cx: &mut App) {
        for (_, image) in std::mem::take(self).ready {
            cx.drop_image(image, None);
        }
    }

    pub fn look<T: HasLayer>(&mut self, seen: Part, camera: Camera, cx: &mut Context<T>) {
        self.check(cx);
        let mut wanted = Tile::seen(seen, camera.scale);
        let far = |tile: &Tile| {
            let bounds = tile.bounds();
            let x = (bounds.min.x + bounds.max.x) / 2. - camera.center.x;
            let y = (bounds.min.y + bounds.max.y) / 2. - camera.center.y;
            x.hypot(y)
        };
        wanted.sort_by(|a, b| far(a).total_cmp(&far(b)));
        self.wanted = wanted;
        self.fetch(cx);
    }

    fn fetch<T: HasLayer>(&mut self, cx: &mut Context<T>) {
        let Some(source) = &self.source else { return };
        if let Some(until) = self.paused {
            if until > Instant::now() {
                return;
            }
            self.paused = None;
            self.failed.clear();
        }
        for tile in &self.wanted {
            if self.fetching.len() >= CONNECTIONS {
                break;
            }
            let is_known = self.ready.contains_key(tile) || self.failed.contains(tile);
            if is_known || self.fetching.contains_key(tile) {
                continue;
            }
            let (tile, source, renderer) = (*tile, source.clone(), cx.svg_renderer());
            let work = cx.background_spawn(async move {
                let bytes = source.get(tile)?;
                let format = match bytes.as_slice() {
                    [0x89, ..] => ImageFormat::Png,
                    [0xff, ..] => ImageFormat::Jpeg,
                    _ => ImageFormat::Webp,
                };
                let image = Image::from_bytes(format, bytes);
                image.to_image_data(renderer).map_err(|e| e.to_string())
            });
            let task = cx.spawn(async move |this, cx| {
                let image = work.await;
                let _ = this.update(cx, |this, cx| {
                    this.layer().arrived(tile, image, cx);
                    cx.notify();
                });
            });
            self.fetching.insert(tile, task);
        }
    }

    fn arrived(&mut self, tile: Tile, image: Result<Arc<RenderImage>, String>, cx: &mut App) {
        // This runs in the task itself, which ends by itself.
        if let Some(task) = self.fetching.remove(&tile) {
            task.detach();
        }
        match image {
            Ok(image) => {
                self.problem = None;
                self.ready.insert(tile, image);
            }
            Err(error) => {
                self.failed.insert(tile);
                self.paused = Some(Instant::now() + PAUSE);
                self.problem = Some(format!("The map tiles can't be loaded. {error}").into());
            }
        }
        if self.ready.len() > MAX_KEPT {
            let wanted: HashSet<_> = self.wanted.iter().flat_map(|tile| lineage(*tile)).collect();
            let gone = self.ready.extract_if(|tile, _| !wanted.contains(tile));
            for (_, image) in gone.collect::<Vec<_>>() {
                cx.drop_image(image, None);
            }
        }
    }

    /// Each picture with its place on the map. Coarse ones stand in for those
    /// that aren't there yet.
    pub fn pictures(&self) -> Vec<(Tile, Tile, Arc<RenderImage>)> {
        let found = self.wanted.iter().filter_map(|tile| {
            let mut known = lineage(*tile);
            known.find_map(|from| Some((*tile, from, self.ready.get(&from)?.clone())))
        });
        found.collect()
    }
}

/// A tile and all that it is a part of.
fn lineage(tile: Tile) -> impl Iterator<Item = Tile> {
    std::iter::successors(Some(tile), |tile| tile.parent())
}

pub fn paint(
    pictures: &[(Tile, Tile, Arc<RenderImage>)],
    camera: Camera,
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    let place = |tile: Tile| {
        let part = tile.bounds();
        let (min, max) = (camera.to_screen(part.min), camera.to_screen(part.max));
        // Whole pixels leave no gaps between them.
        let at = |value: f64| px(value.round() as f32);
        let corner = bounds.center() + point(at(min.x), at(min.y));
        Bounds::from_corners(corner, bounds.center() + point(at(max.x), at(max.y)))
    };
    for (tile, from, image) in pictures {
        let _ = window.paint_image(
            place(*tile),
            place(*from),
            Corners::default(),
            image.clone(),
            0,
            false,
        );
    }
}
