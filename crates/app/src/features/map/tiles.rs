//! Pictures from the internet behind the shapes, if the user wants them.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{
    component::setting::{SettingField, SettingItem},
    *,
};
use otterbase_core::geo::{
    Bounds as Part, Camera,
    tiles::{self, CONNECTIONS, Tile, Tiles},
};

use crate::registry::{Registry, Setting, SettingRow, switch};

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
        let field = SettingField::input(
            |cx| address(cx).into(),
            |value, cx| {
                let value = value.trim();
                let is_own = value != OSM && tiles::check_address(value).is_ok();
                // While it is being typed, the last one that works stays.
                if is_own || value == OSM || value.is_empty() {
                    SERVER.set(is_own.then(|| value.to_owned()), cx);
                }
            },
        );
        SettingItem::new("Tile server", field).description(
            "An address with {z}, {x}, and {y} in it. Follow the rules of the server you choose.",
        )
    }));
    registry.setting(SettingRow::new("Map", |_| {
        let field = SettingField::input(
            |cx| credit(cx).into(),
            |value, cx| {
                let value = value.trim();
                let is_own = !value.is_empty() && value != OSM_CREDIT;
                CREDIT.set(is_own.then(|| value.to_owned()), cx);
            },
        );
        SettingItem::new("Credit on the map", field)
            .description("Whom to thank for the tiles, as their license asks for.")
    }));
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
