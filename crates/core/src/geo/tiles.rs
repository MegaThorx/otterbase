//! Pictures of the map from a server on the internet, for those who want it.
//! What was fetched is kept on the disk for as long as the server says, and at
//! least for a week. After that the server is only asked whether there is
//! something new. Nothing is fetched that isn't looked at.

use std::{
    fs, io,
    io::Write as _,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use ureq::{
    Agent,
    http::{HeaderMap, StatusCode, header},
    tls::{RootCerts, TlsConfig},
};

use super::{Bounds, Point};

/// Pixels of a tile in each direction.
pub const SIZE: f64 = 256.;
/// Servers seldom have more.
pub const MAX_ZOOM: u8 = 19;
/// Fetches at the same time.
pub const CONNECTIONS: usize = 2;

const NAME: &str = concat!("Otterbase/", env!("CARGO_PKG_VERSION"));
const WEEK: u64 = 7 * 24 * 60 * 60;
/// A year. Nothing has to stay longer without a question.
const LONGEST: u64 = 365 * 24 * 60 * 60;
const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_BYTES: u64 = 4 << 20;
/// How much of the disk the tiles may take.
const MAX_CACHE: u64 = 256 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Tile {
    pub zoom: u8,
    pub x: u32,
    pub y: u32,
}

impl Tile {
    /// Its place on the map.
    pub fn bounds(self) -> Bounds {
        let size = 1. / f64::from(1u32 << self.zoom);
        let min = Point::new(f64::from(self.x) * size, f64::from(self.y) * size);
        Bounds {
            min,
            max: Point::new(min.x + size, min.y + size),
        }
    }

    /// The one that has this and three others in it.
    pub fn parent(self) -> Option<Self> {
        Some(Self {
            zoom: self.zoom.checked_sub(1)?,
            x: self.x / 2,
            y: self.y / 2,
        })
    }

    /// Those in a part of the map, at the zoom that fits best.
    pub fn seen(seen: Bounds, scale: f64) -> Vec<Self> {
        let zoom = (scale / SIZE).log2().round();
        let zoom = zoom.clamp(0., f64::from(MAX_ZOOM)) as u8;
        let count = 1u32 << zoom;
        let range = |from: f64, to: f64| {
            let at = |value: f64| (value * f64::from(count)).floor();
            let last = f64::from(count - 1);
            // Nothing is there beyond the edges of the world.
            (from <= 1. && to >= 0.)
                .then(|| at(from).clamp(0., last) as u32..=at(to).clamp(0., last) as u32)
        };
        let rows = range(seen.min.y, seen.max.y);
        let Some((rows, columns)) = rows.zip(range(seen.min.x, seen.max.x)) else {
            return Vec::new();
        };
        rows.flat_map(|y| columns.clone().map(move |x| Self { zoom, x, y }))
            .collect()
    }
}

/// Says what is wrong with the address of a server.
pub fn check_address(address: &str) -> Result<(), String> {
    if !address.starts_with("https://") && !address.starts_with("http://") {
        return Err("The address has to start with https://.".into());
    }
    for part in ["{z}", "{x}", "{y}"] {
        if !address.contains(part) {
            return Err(format!("The address has to contain {part}."));
        }
    }
    let filled = address_of(
        address,
        Tile {
            zoom: 0,
            x: 0,
            y: 0,
        },
    );
    match filled.parse::<ureq::http::Uri>() {
        Ok(uri) if uri.host().is_some_and(|host| !host.is_empty()) => Ok(()),
        _ => Err("This isn't an address.".into()),
    }
}

fn address_of(address: &str, tile: Tile) -> String {
    address
        .replace("{z}", &tile.zoom.to_string())
        .replace("{x}", &tile.x.to_string())
        .replace("{y}", &tile.y.to_string())
}

/// What is known of a tile on the disk, in a line before its bytes.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Known {
    /// Seconds since 1970.
    until: u64,
    etag: Option<String>,
    modified: Option<String>,
}

/// A server and what is kept of it. Everything here waits, so it doesn't
/// belong on the thread of the interface.
#[derive(Clone)]
pub struct Tiles {
    agent: Agent,
    address: Arc<str>,
    folder: PathBuf,
}

impl Tiles {
    /// `cache` is a folder for the tiles of all servers.
    pub fn new(address: &str, cache: &Path) -> Self {
        let agent = Agent::config_builder()
            .tls_config(tls())
            .user_agent(NAME)
            .timeout_global(Some(TIMEOUT))
            .http_status_as_error(false)
            .max_idle_connections_per_host(CONNECTIONS)
            .build()
            .into();
        // The tiles of each server are kept apart.
        let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, address.as_bytes());
        let name: String = digest.as_ref()[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Self {
            agent,
            address: address.into(),
            folder: cache.join(name),
        }
    }

    /// The picture of a tile, as PNG, JPEG, or WebP.
    pub fn get(&self, tile: Tile) -> Result<Vec<u8>, String> {
        self.get_at(tile, now())
    }

    fn get_at(&self, tile: Tile, now: u64) -> Result<Vec<u8>, String> {
        let path = self
            .folder
            .join(format!("{}-{}-{}", tile.zoom, tile.x, tile.y));
        let kept = read(&path);
        if let Some((known, bytes)) = &kept
            && known.until > now
        {
            return Ok(bytes.clone());
        }
        match self.fetch(tile, kept.as_ref().map(|(known, _)| known), now) {
            Ok((known, Some(bytes))) => {
                // Without a cache there is still a map.
                let _ = write(&path, &known, &bytes);
                Ok(bytes)
            }
            Ok((known, None)) => {
                let (_, bytes) = kept.ok_or("The server sent nothing.")?;
                let _ = write(&path, &known, &bytes);
                Ok(bytes)
            }
            // An old one is better than none.
            Err(error) => kept.map(|(_, bytes)| bytes).ok_or(error),
        }
    }

    /// No bytes if those that are known are still right.
    fn fetch(
        &self,
        tile: Tile,
        known: Option<&Known>,
        now: u64,
    ) -> Result<(Known, Option<Vec<u8>>), String> {
        let mut request = self.agent.get(address_of(&self.address, tile));
        if let Some(etag) = known.and_then(|known| known.etag.as_ref()) {
            request = request.header(header::IF_NONE_MATCH, etag);
        }
        if let Some(modified) = known.and_then(|known| known.modified.as_ref()) {
            request = request.header(header::IF_MODIFIED_SINCE, modified);
        }
        let mut response = request.call().map_err(|error| error.to_string())?;
        let status = response.status();
        let text = |name| {
            let value = response.headers().get(name);
            value.and_then(|value| value.to_str().ok().map(str::to_owned))
        };
        let mut new = Known {
            until: now + lifetime(response.headers()),
            etag: text(header::ETAG),
            modified: text(header::LAST_MODIFIED),
        };
        match status {
            StatusCode::NOT_MODIFIED if known.is_some() => {
                let old = known.map(|known| (known.etag.clone(), known.modified.clone()));
                let (etag, modified) = old.unwrap_or_default();
                new.etag = new.etag.or(etag);
                new.modified = new.modified.or(modified);
                Ok((new, None))
            }
            StatusCode::OK => {
                let body = response.body_mut().with_config().limit(MAX_BYTES);
                let bytes = body.read_to_vec().map_err(|error| error.to_string())?;
                match is_picture(&bytes) {
                    true => Ok((new, Some(bytes))),
                    false => Err("The server didn't send a picture.".into()),
                }
            }
            _ => Err(format!("The server answered with {status}.")),
        }
    }

    /// Makes room on the disk if there is too much, with the oldest first.
    pub fn tidy(cache: &Path) -> io::Result<()> {
        tidy(cache, MAX_CACHE)
    }
}

/// Encryption with the authorities that the system trusts. Reads them from
/// the disk.
pub(crate) fn tls() -> TlsConfig {
    let roots = rustls_native_certs::load_native_certs().certs;
    let roots = roots
        .iter()
        .map(|cert| ureq::tls::Certificate::from_der(cert).to_owned());
    TlsConfig::builder()
        .root_certs(RootCerts::new_with_certs(&roots.collect::<Vec<_>>()))
        .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .build()
}

pub fn is_picture(bytes: &[u8]) -> bool {
    match bytes {
        // Its size is right at the start.
        [
            0x89,
            b'P',
            b'N',
            b'G',
            _,
            _,
            _,
            _,
            _,
            _,
            _,
            _,
            b'I',
            b'H',
            b'D',
            b'R',
            w0,
            w1,
            w2,
            w3,
            h0,
            h1,
            h2,
            h3,
            ..,
        ] => {
            let size = |bytes| (1..=2048).contains(&u32::from_be_bytes(bytes));
            size([*w0, *w1, *w2, *w3]) && size([*h0, *h1, *h2, *h3])
        }
        [0xff, 0xd8, 0xff, ..] => true,
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => true,
        _ => false,
    }
}

/// How long a tile is good without asking again.
fn lifetime(headers: &HeaderMap) -> u64 {
    let value = headers.get(header::CACHE_CONTROL);
    let value = value.and_then(|value| value.to_str().ok()).unwrap_or("");
    let said = value.split(',').find_map(|part| {
        let (name, seconds) = part.trim().split_once('=')?;
        let is_age = name.eq_ignore_ascii_case("max-age");
        is_age.then(|| seconds.trim_matches('"').parse::<u64>().ok())?
    });
    said.unwrap_or(WEEK).clamp(WEEK, LONGEST)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn read(path: &Path) -> Option<(Known, Vec<u8>)> {
    let mut bytes = fs::read(path).ok()?;
    let end = bytes.iter().position(|byte| *byte == b'\n')?;
    let known = serde_json::from_slice(&bytes[..end]).ok()?;
    let picture = bytes.split_off(end + 1);
    is_picture(&picture).then_some((known, picture))
}

fn write(path: &Path, known: &Known, bytes: &[u8]) -> io::Result<()> {
    let folder = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(folder)?;
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    serde_json::to_writer(&mut file, known)?;
    file.write_all(b"\n")?;
    file.write_all(bytes)?;
    file.persist(path)?;
    Ok(())
}

fn tidy(cache: &Path, limit: u64) -> io::Result<()> {
    let mut files = Vec::new();
    let servers = match fs::read_dir(cache) {
        Ok(servers) => servers,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for server in servers {
        let server = server?;
        // Never through a link to somewhere else.
        if !server.file_type()?.is_dir() {
            continue;
        }
        for file in fs::read_dir(server.path())? {
            let file = file?;
            if file.file_type()?.is_file() {
                let about = file.metadata()?;
                files.push((about.modified()?, about.len(), file.path()));
            }
        }
    }
    let mut size: u64 = files.iter().map(|(_, size, _)| size).sum();
    if size <= limit {
        return Ok(());
    }
    files.sort();
    for (_, bytes, path) in files {
        // Some room, so that this isn't needed again right away.
        if size <= limit / 4 * 3 {
            break;
        }
        fs::remove_file(path)?;
        size -= bytes;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead as _, BufReader},
        net::TcpListener,
        sync::Mutex,
    };

    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\x01\0\0\0\x01\0rest";

    /// Answers one request after another and notes them.
    fn serve(answers: Vec<Vec<u8>>) -> (String, Arc<Mutex<Vec<String>>>) {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!(
            "http://{}/{{z}}/{{x}}/{{y}}.png",
            server.local_addr().unwrap()
        );
        let seen = Arc::new(Mutex::new(Vec::new()));
        let notes = seen.clone();
        std::thread::spawn(move || {
            for answer in answers {
                let (mut stream, _) = server.accept().unwrap();
                let lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let request: Vec<_> = lines
                    .map_while(Result::ok)
                    .take_while(|line| !line.is_empty())
                    .collect();
                notes
                    .lock()
                    .unwrap()
                    .push(request.join("\n").to_lowercase());
                stream.write_all(&answer).unwrap();
            }
        });
        (address, seen)
    }

    fn answer(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
        let length = body.len();
        let head = format!(
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {length}\r\n{headers}\r\n"
        );
        [head.as_bytes(), body].concat()
    }

    #[test]
    fn asks_politely_and_only_when_needed() {
        let folder = tempfile::tempdir().unwrap();
        let (address, seen) = serve(vec![
            answer(
                "200 OK",
                "ETag: \"a\"\r\nCache-Control: max-age=60\r\n",
                PNG,
            ),
            answer("304 Not Modified", "", b""),
            answer("500 Oops", "", b""),
        ]);
        let tiles = Tiles::new(&address, folder.path());
        let tile = Tile {
            zoom: 3,
            x: 4,
            y: 2,
        };
        let start = 1_000_000;
        assert_eq!(tiles.get_at(tile, start).unwrap(), PNG);
        // A minute is less than the week that tiles are kept at least.
        assert_eq!(tiles.get_at(tile, start + WEEK - 1).unwrap(), PNG);
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert_eq!(tiles.get_at(tile, start + WEEK).unwrap(), PNG);
        assert_eq!(tiles.get_at(tile, start + 2 * WEEK - 1).unwrap(), PNG);
        // The server is in trouble, and the old picture still there.
        assert_eq!(tiles.get_at(tile, start + 3 * WEEK).unwrap(), PNG);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 3);
        assert!(seen[0].starts_with("get /3/4/2.png "));
        assert!(seen[0].contains("user-agent: otterbase/"));
        for unwanted in ["referer", "no-cache", "if-none-match", "cookie"] {
            assert!(!seen[0].contains(unwanted), "{}", seen[0]);
        }
        assert!(seen[1].contains("if-none-match: \"a\""));
        // The tag survives an answer without one.
        assert!(seen[2].contains("if-none-match: \"a\""));
    }

    #[test]
    fn only_pictures_are_kept() {
        let folder = tempfile::tempdir().unwrap();
        let (address, _) = serve(vec![
            answer("200 OK", "", b"<html>Sign in</html>"),
            answer("404 Not Found", "", PNG),
        ]);
        let tiles = Tiles::new(&address, folder.path());
        let tile = Tile {
            zoom: 0,
            x: 0,
            y: 0,
        };
        assert!(tiles.get(tile).unwrap_err().contains("picture"));
        assert!(tiles.get(tile).unwrap_err().contains("404"));
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 0);
    }

    #[test]
    fn the_cache_stays_small() {
        let folder = tempfile::tempdir().unwrap();
        let server = folder.path().join("a");
        fs::create_dir(&server).unwrap();
        for ix in 0..10u64 {
            let file = fs::File::create(server.join(ix.to_string())).unwrap();
            file.set_len(100).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(ix))
                .unwrap();
        }
        tidy(folder.path(), 1000).unwrap();
        assert_eq!(fs::read_dir(&server).unwrap().count(), 10);
        tidy(folder.path(), 800).unwrap();
        assert_eq!(fs::read_dir(&server).unwrap().count(), 6);
        assert!(server.join("9").exists() && !server.join("0").exists());
        tidy(&folder.path().join("none"), 1).unwrap();
    }

    #[test]
    fn only_what_is_seen() {
        let part = Bounds {
            min: Point::new(0.51, 0.3),
            max: Point::new(0.6, 0.4),
        };
        let tiles = Tile::seen(part, 256. * 8.);
        assert!(tiles.iter().all(|tile| tile.zoom == 3 && tile.x == 4));
        assert_eq!(tiles.len(), 2);
        assert!(tiles.iter().all(|tile| tile.bounds().touches(&part)));
        let far = Bounds {
            min: Point::new(2., 0.),
            max: Point::new(3., 1.),
        };
        assert!(Tile::seen(far, 256.).is_empty());
        assert_eq!(Tile::seen(part, 1.)[0].zoom, 0);
        assert_eq!(tiles[0].parent().unwrap().zoom, 2);
    }

    #[test]
    fn knows_addresses() {
        assert!(check_address("https://tile.openstreetmap.org/{z}/{x}/{y}.png").is_ok());
        for wrong in [
            "",
            "ftp://a/{z}/{x}/{y}",
            "https://a/{z}/{x}",
            "https:///{z}{x}{y}",
        ] {
            assert!(check_address(wrong).is_err(), "{wrong}");
        }
    }
}
