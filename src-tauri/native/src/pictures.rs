//! Real pictures for instances: the newest in-game screenshot for the card, and the instance's own
//! icon (the modpack's, or one the player picked). Nothing is made up: without either, the
//! interface shows a plain tile with a letter.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use slint::Image;

use crate::ctx::{self, App, Pixels};

/// Orbit Client's own icon, for when it isn't installed yet.
const ORBIT_ICON: &[u8] = include_bytes!("../../icons/128x128.png");
const COVER: (u32, u32) = (600, 360);
const ICON: u32 = 192;
/// How long to wait before asking the web again for an icon that didn't load.
const RETRY: Duration = Duration::from_secs(60);

/// Where an instance's pictures come from. `stamp` changes when one of them does.
#[derive(Clone, Default)]
pub struct Source {
    pub icon: Option<String>,
    pub shots: PathBuf,
    pub orbit: bool,
    pub stamp: String,
}

#[derive(Clone, Default)]
pub struct Pictures {
    pub cover: Option<Image>,
    pub icon: Option<Image>,
}

struct Entry {
    stamp: String,
    retry: Option<Instant>,
    pictures: Pictures,
}

thread_local! {
    static CACHE: RefCell<HashMap<String, Entry>> = RefCell::default();
    static CHANGES: Cell<u64> = const { Cell::new(0) };
}

fn file_stamp(path: &Path) -> String {
    let Ok(meta) = std::fs::metadata(path) else { return "-".into() };
    let when = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis()).unwrap_or(0);
    format!("{when}.{}", meta.len())
}

fn is_url(icon: &str) -> bool {
    icon.starts_with("https://") || icon.starts_with("http://")
}

impl Source {
    pub fn new(icon: Option<String>, game_dir: &Path, orbit: bool) -> Source {
        let shots = orbit_launcher_lib::core::screenshots::dir(game_dir);
        let icon_stamp = icon.as_deref().map(|i| if is_url(i) { i.to_string() } else { format!("{i}{}", file_stamp(Path::new(i))) }).unwrap_or_default();
        let stamp = format!("{icon_stamp}|{}|{}", shots.display(), file_stamp(&shots));
        Source { icon, shots, orbit, stamp }
    }

    /// What the plain tile says: an emoji or short text set as the icon, or the name's first letter.
    pub fn letter(&self, name: &str) -> String {
        match &self.icon {
            Some(i) if i.chars().count() <= 3 && !i.trim().is_empty() => i.trim().to_string(),
            _ => name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect()).unwrap_or_else(|| "?".into()),
        }
    }
}

/// Goes up each time a picture arrives or changes.
pub fn changes() -> u64 {
    CHANGES.with(Cell::get)
}

pub fn get(id: &str) -> Pictures {
    CACHE.with(|c| c.borrow().get(id).map(|e| e.pictures.clone()).unwrap_or_default())
}

/// Loads an instance's pictures off the UI thread if they aren't in memory or have changed.
/// The old ones stay up until the new ones are ready.
pub fn want(app: &Arc<App>, id: &str, source: &Source, done: impl FnOnce(&crate::AppWindow) + 'static) {
    let needed = CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        match cache.get_mut(id) {
            Some(e) if e.stamp == source.stamp && !e.retry.is_some_and(|t| t.elapsed() > RETRY) => false,
            Some(e) => {
                e.stamp = source.stamp.clone();
                e.retry = None;
                true
            }
            None => {
                cache.insert(id.to_string(), Entry { stamp: source.stamp.clone(), retry: None, pictures: Pictures::default() });
                true
            }
        }
    });
    if !needed {
        return;
    }
    let (http, cache_dir, source, id) = (app.state.http.clone(), app.state.paths.icon_cache_dir(), source.clone(), id.to_string());
    let stamp = source.stamp.clone();
    app.spawn(
        async move {
            let from_web = source.icon.as_deref().is_some_and(is_url);
            let mut icon = match source.icon.as_deref() {
                Some(url) if is_url(url) => web_icon(&http, &cache_dir, url).await,
                Some(path) => read(PathBuf::from(path)).await,
                None => None,
            };
            let failed = from_web && icon.is_none();
            if icon.is_none() && source.orbit {
                icon = Some(ORBIT_ICON.to_vec());
            }
            let shots = source.shots.clone();
            let (cover, icon) = tokio::task::spawn_blocking(move || (newest_shot(&shots), icon.and_then(|b| square(&b)))).await.unwrap_or_default();
            (cover, icon, failed)
        },
        move |ui, (cover, icon, failed)| {
            CACHE.with(|c| {
                if let Some(e) = c.borrow_mut().get_mut(&id).filter(|e| e.stamp == stamp) {
                    e.pictures = Pictures { cover: cover.map(Image::from_rgba8), icon: icon.map(Image::from_rgba8) };
                    e.retry = failed.then(Instant::now);
                }
            });
            CHANGES.with(|n| n.set(n.get() + 1));
            done(ui);
        },
    );
}

async fn read(path: PathBuf) -> Option<Vec<u8>> {
    tokio::fs::read(path).await.ok()
}

/// A modpack's icon from Modrinth, kept on disk so it also shows offline.
async fn web_icon(http: &reqwest::Client, dir: &Path, url: &str) -> Option<Vec<u8>> {
    let name: String = url.chars().rev().filter(|c| c.is_ascii_alphanumeric()).take(80).collect::<Vec<_>>().into_iter().rev().collect();
    let file = dir.join(format!("instance-{name}"));
    if let Some(bytes) = read(file.clone()).await.filter(|b| image::load_from_memory(b).is_ok()) {
        return Some(bytes);
    }
    let bytes = http.get(url).send().await.ok()?.error_for_status().ok()?.bytes().await.ok()?.to_vec();
    image::load_from_memory(&bytes).ok()?;
    let _ = tokio::fs::create_dir_all(dir).await;
    let _ = tokio::fs::write(file, &bytes).await;
    Some(bytes)
}

fn newest_shot(dir: &Path) -> Option<Pixels> {
    let newest = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| ["png", "jpg", "jpeg"].iter().any(|k| x.eq_ignore_ascii_case(k))))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .max()?
        .1;
    let img = image::load_from_memory(&std::fs::read(newest).ok()?).ok()?;
    Some(ctx::pixels(&fill(&img.to_rgba8(), COVER.0, COVER.1)))
}

fn square(bytes: &[u8]) -> Option<Pixels> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let side = img.width().min(img.height()).min(ICON);
    Some(ctx::pixels(&fill(&img, side, side)))
}

/// Cuts the middle out of a picture in the shape of `w` x `h`, and shrinks it to that if it's bigger.
fn fill(img: &image::RgbaImage, w: u32, h: u32) -> image::RgbaImage {
    let (iw, ih) = (img.width().max(1) as u64, img.height().max(1) as u64);
    let (cw, ch) = if iw * h as u64 > ih * w as u64 { ((ih * w as u64 / h.max(1) as u64).max(1), ih) } else { (iw, (iw * h as u64 / w.max(1) as u64).max(1)) };
    let cut = image::imageops::crop_imm(img, ((iw - cw) / 2) as u32, ((ih - ch) / 2) as u32, cw as u32, ch as u32).to_image();
    if cw as u32 <= w { cut } else { image::imageops::thumbnail(&cut, w, h) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_the_shape() {
        for (w, h) in [(1920, 1080), (1080, 1920), (601, 361), (3440, 1440)] {
            assert_eq!(fill(&image::RgbaImage::new(w, h), 600, 360).dimensions(), (600, 360), "{w}x{h}");
        }
        // small pictures are cut, never blown up
        assert_eq!(fill(&image::RgbaImage::new(50, 30), 600, 360).dimensions(), (50, 30));
        assert_eq!(fill(&image::RgbaImage::new(1, 1), 600, 360).dimensions(), (1, 1));
    }

    #[test]
    fn letters() {
        let with = |icon: Option<&str>| Source { icon: icon.map(String::from), ..Default::default() };
        assert_eq!(with(None).letter("frostysMODPACK"), "F");
        assert_eq!(with(None).letter("[1.8] pvp"), "1");
        assert_eq!(with(None).letter("!!"), "?");
        assert_eq!(with(Some("🦊")).letter("Fox"), "🦊");
        assert_eq!(with(Some("C:\\x\\icon.png")).letter("Fox"), "F");
    }
}
