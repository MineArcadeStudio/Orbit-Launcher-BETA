//! The player in the middle of the Play page: your skin, animated, wearing your Orbit Client
//! cosmetics, and the wardrobe to change them. What you own comes from the cosmetics server
//! (`GET /shop/claims`); what you wear goes back to it (`PUT /loadout`) and into Orbit Client's
//! own settings in your instances, so the game starts in the same outfit.

pub mod data;
pub mod render;

use render::{Camera, Mat, Scene};

/// Debug builds: `ORBIT_NATIVE_WARDROBE_SHOT=<dir>` draws test pictures there and quits.
#[cfg(debug_assertions)]
pub fn debug_shots() {
    let Ok(dir) = std::env::var("ORBIT_NATIVE_WARDROBE_SHOT") else { return };
    let dir = std::path::PathBuf::from(dir);
    let _ = std::fs::create_dir_all(&dir);
    let d = data::data();
    let skin = match std::env::var("ORBIT_NATIVE_WARDROBE_SKIN") {
        Ok(p) => render::modern_skin(&image::open(p).expect("skin").to_rgba8()),
        Err(_) => render::mannequin(),
    };
    let slim = render::is_slim(&skin);
    let wear: Vec<String> = std::env::var("ORBIT_NATIVE_WARDROBE_WEAR").unwrap_or_default().split(',').filter(|s| !s.is_empty()).map(String::from).collect();
    for (k, yaw) in [0.0f32, 35.0, 160.0].iter().enumerate() {
        let mut s = Scene::default();
        let head = render::player(&mut s, &skin, slim, &render::Pose { time: 1.0, head_yaw: 0.0, head_pitch: 0.0 });
        let mut cape_img = None;
        for id in &wear {
            let Some(i) = d.cosmetics.iter().position(|c| &c.id == id) else { continue };
            let c = &d.cosmetics[i];
            if c.slot == 0 {
                cape_img = d.capes.get(&format!("{id}_0")).map(|b| image::load_from_memory(b).unwrap().to_rgba8());
            } else {
                render::cosmetic(&mut s, d, i, c.default_color, 1.0, &head);
            }
        }
        let cape_ref = cape_img.as_ref();
        if let Some(t) = cape_ref {
            render::cape(&mut s, t, 1.0);
        }
        let (w, h) = (420u32, 600u32);
        let cam = Camera { yaw: yaw.to_radians(), pitch: 0.12, scale: h as f32 / 52.0, cx: w as f32 / 2.0, cy: h as f32 * 0.38 };
        let px = render::draw(&s, &cam, w, h, Some((w as f32 / 2.0, cam.cy + 24.5 * cam.scale, 70.0, 12.0)));
        let img = image::RgbaImage::from_raw(w, h, px).unwrap();
        let _ = img.save(dir.join(format!("player-{k}.png")));
    }
    // every cosmetic's icon on one sheet
    let n = d.cosmetics.len() as u32;
    let cols = 16u32;
    let size = 96u32;
    let mut sheet = image::RgbaImage::from_pixel(cols * size, n.div_ceil(cols) * size, image::Rgba([30, 32, 40, 255]));
    for (i, _) in d.cosmetics.iter().enumerate() {
        if let Some(icon) = icon(i, size) {
            image::imageops::overlay(&mut sheet, &icon, ((i as u32 % cols) * size) as i64, ((i as u32 / cols) * size) as i64);
        }
    }
    let _ = sheet.save(dir.join("icons.png"));
    std::process::exit(0);
}

/// A cosmetic's picture: its model turned a little, filling `size`×`size`; a cape shows its back.
pub fn icon(index: usize, size: u32) -> Option<image::RgbaImage> {
    let d = data::data();
    let c = d.cosmetics.get(index)?;
    if c.slot == 0 {
        let tex = image::load_from_memory(d.capes.get(&format!("{}_0", c.id))?).ok()?.to_rgba8();
        let k = tex.width() / 22;
        let front = image::imageops::crop_imm(&tex, k, k, 10 * k, 16 * k).to_image();
        let h = size * 9 / 10;
        let w = h * 10 / 16;
        let front = image::imageops::resize(&front, w, h, image::imageops::FilterType::Nearest);
        let mut out = image::RgbaImage::new(size, size);
        image::imageops::overlay(&mut out, &front, ((size - w) / 2) as i64, ((size - h) / 2) as i64);
        return Some(out);
    }
    let mut s = Scene::default();
    render::cosmetic(&mut s, d, index, c.default_color, 0.0, &Mat::ID);
    // pets and backs read best a little from the side, wings from behind
    let yaw: f32 = match c.slot {
        3 | 4 => 160.0,
        _ => 30.0,
    };
    let (yaw, pitch) = (yaw.to_radians(), 0.35);
    let b = render::bounds(&s, yaw, pitch);
    if b[0] > b[2] {
        return None;
    }
    let fit = (size as f32 * 0.84) / (b[2] - b[0]).max(b[3] - b[1]).max(1.0);
    let cam = Camera { yaw, pitch, scale: fit, cx: size as f32 / 2.0 - (b[0] + b[2]) / 2.0 * fit, cy: size as f32 / 2.0 - (b[1] + b[3]) / 2.0 * fit };
    let px = render::draw(&s, &cam, size, size, None);
    // premultiplied to straight alpha for a plain image
    let mut img = image::RgbaImage::from_raw(size, size, px)?;
    for p in img.pixels_mut() {
        let a = p[3] as u32;
        if a > 0 && a < 255 {
            for ch in 0..3 {
                p[ch] = ((p[ch] as u32 * 255) / a).min(255) as u8;
            }
        }
    }
    Some(img)
}

// ---------- the Play page ----------

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use image::RgbaImage;
use orbit_launcher_lib::commands::{instance as inst, social};
use serde_json::{json, Value};
use slint::{ComponentHandle, Global, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

use crate::ctx::{self, App, Pixels};
use crate::{AppWindow, CosmeticItem, Swatch, World};

/// Colors offered for cosmetics that take one (after the cosmetic's own).
const SWATCHES: [u32; 9] = [0xFFFFFFFF, 0xFFE5484D, 0xFFF29D38, 0xFFF2D14E, 0xFF4CC38A, 0xFF3FD0E0, 0xFF4F8DFF, 0xFF9D5BFF, 0xFFF77FBE];

/// One picture of the player to draw, handed to the drawing thread.
struct Job {
    skin: Arc<RgbaImage>,
    slim: bool,
    worn: [Option<(usize, u32)>; 7],
    pose: render::Pose,
    yaw: f32,
    pw: u32,
    ph: u32,
}

struct St {
    skin: Arc<RgbaImage>,
    slim: bool,
    signed_in: bool,
    owned: HashSet<String>,
    /// Per slot: (cosmetic index, color).
    worn: [Option<(usize, u32)>; 7],
    yaw: f32,
    /// How fast a flick keeps turning them, radians a second.
    vel: f32,
    dragging: bool,
    /// When the last drag movement came, and the last frame.
    spun_at: Instant,
    ticked: Instant,
    /// Where the pointer is in the window (logical pixels), and where the head looks now, gliding toward it.
    pointer: Option<(f32, f32)>,
    look: (f32, f32),
    /// The drawing thread, and whether it's still on the last picture.
    jobs: Option<std::sync::mpsc::Sender<Job>>,
    busy: bool,
    /// A frame asked for while busy; it's drawn as soon as the last one is done.
    missed: Option<[f32; 4]>,
    touched: Option<Instant>,
    start: Instant,
    icons: Vec<Option<Image>>,
    /// Bumped on every change; a save only goes out if nothing changed since.
    edits: u64,
    loaded_for: Option<String>,
    /// The cosmetics server answered for this account, so `owned` and `worn` are what it said.
    answered: bool,
    /// Bumped whenever the picture should change (outfit, skin, a drag); with the size, what was drawn last.
    ver: u64,
    drawn: Option<(u32, u32, u64)>,
}

thread_local! {
    static ST: RefCell<Option<St>> = const { RefCell::new(None) };
    static ITEMS: Rc<VecModel<CosmeticItem>> = Rc::new(VecModel::default());
    static SW: Rc<VecModel<Swatch>> = Rc::new(VecModel::default());
}

fn with<R>(f: impl FnOnce(&mut St) -> R) -> Option<R> {
    ST.with(|s| s.borrow_mut().as_mut().map(f))
}

fn color(argb: u32) -> slint::Color {
    slint::Color::from_argb_encoded(argb | 0xFF000000)
}

/// Fill the grid, swatches and lines for the slot shown.
fn show(ui: &AppWindow) {
    let w = crate::Wardrobe::get(ui);
    let slot = w.get_slot().clamp(0, 6) as usize;
    let d = data::data();
    let Some((items, swatches, worn_name, status)) = with(|st| {
        st.ver += 1;
        let worn = st.worn[slot];
        let mut list: Vec<(bool, CosmeticItem)> = d
            .cosmetics
            .iter()
            .enumerate()
            .filter(|(_, c)| c.slot == slot)
            .map(|(i, c)| {
                let owned = st.owned.contains(&c.id);
                (
                    owned,
                    CosmeticItem {
                        id: c.id.as_str().into(),
                        name: c.name.as_str().into(),
                        icon: st.icons.get(i).cloned().flatten().unwrap_or_default(),
                        owned,
                        worn: worn.is_some_and(|(wi, _)| wi == i),
                        limited: c.advent_day > 0,
                    },
                )
            })
            .collect();
        list.sort_by_key(|(owned, _)| !*owned);
        let swatches: Vec<Swatch> = match worn {
            Some((i, current)) if d.cosmetics[i].colorable => std::iter::once(d.cosmetics[i].default_color)
                .chain(SWATCHES.iter().copied().filter(|c| *c != d.cosmetics[i].default_color))
                .map(|c| Swatch { color: color(c), current: c == current })
                .collect(),
            _ => Vec::new(),
        };
        let worn_name = worn.map(|(i, _)| d.cosmetics[i].name.clone()).unwrap_or_default();
        let owned_here = list.iter().filter(|(o, _)| *o).count();
        let status = if !st.signed_in {
            "Sign in to wear cosmetics".to_string()
        } else if !worn_name.is_empty() {
            worn_name.clone()
        } else if owned_here == 0 {
            "None owned yet".to_string()
        } else {
            "".to_string()
        };
        (list.into_iter().map(|(_, c)| c).collect::<Vec<_>>(), swatches, worn_name, status)
    }) else {
        return;
    };
    ITEMS.with(|m| m.set_vec(items));
    SW.with(|m| m.set_vec(swatches));
    w.set_worn_name(worn_name.into());
    if !w.get_loading() {
        w.set_status(status.into());
    }
}

/// Draws the player away from the UI thread, so turning them never holds up the rest of the launcher.
fn start_drawing(weak: slint::Weak<AppWindow>) -> Option<std::sync::mpsc::Sender<Job>> {
    let (tx, rx) = std::sync::mpsc::channel::<Job>();
    let run = move || {
        let mut capes: HashMap<String, Option<RgbaImage>> = HashMap::new();
        while let Ok(job) = rx.recv() {
            let buf = draw_job(&job, &mut capes);
            let sent = weak.upgrade_in_event_loop(move |ui| {
                let missed = with(|st| {
                    st.busy = false;
                    st.missed.take()
                });
                crate::gpu::PLAYER_FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                crate::Wardrobe::get(&ui).set_frame(Image::from_rgba8_premultiplied(buf));
                if let Some([w, h, hx, hy]) = missed.flatten() {
                    frame(&ui, w, h, hx, hy);
                }
            });
            if sent.is_err() {
                break;
            }
        }
    };
    std::thread::Builder::new().name("player".into()).spawn(run).ok().map(|_| tx)
}

fn draw_job(job: &Job, capes: &mut HashMap<String, Option<RgbaImage>>) -> SharedPixelBuffer<Rgba8Pixel> {
    let d = data::data();
    let t = job.pose.time;
    let cape = job.worn[0].and_then(|(i, _)| {
        let c = &d.cosmetics[i];
        let key = format!("{}_{}", c.id, (t * 10.0) as usize % c.cape_frames.max(1) as usize);
        capes.entry(key.clone()).or_insert_with(|| d.capes.get(&key).and_then(|b| image::load_from_memory(b).ok()).map(|i| i.to_rgba8())).as_ref()
    });
    let mut s = Scene::default();
    let head = render::player(&mut s, &job.skin, job.slim, &job.pose);
    for (i, c) in job.worn.iter().skip(1).flatten() {
        render::cosmetic(&mut s, d, *i, *c, t, &head);
    }
    if let Some(cape) = cape {
        render::cape(&mut s, cape, t);
    }
    let (pw, ph) = (job.pw, job.ph);
    let k = ph as f32 / 50.0;
    let cam = Camera { yaw: job.yaw, pitch: 0.12, scale: k, cx: pw as f32 / 2.0, cy: ph as f32 * 0.4 };
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(pw, ph);
    render::draw_into(&s, &cam, pw, ph, Some((pw as f32 / 2.0, cam.cy + 24.6 * k, 9.0 * k, 1.8 * k)), buf.make_mut_bytes());
    buf
}

/// Ask for the next frame of the player, `w`×`h` logical pixels, whose head is at `hx`, `hy` in the window.
fn frame(ui: &AppWindow, w: f32, h: f32, hx: f32, hy: f32) {
    if ui.window().is_minimized() {
        return;
    }
    let busy = with(|st| {
        if st.busy {
            st.missed = Some([w, h, hx, hy]);
        }
        st.busy
    });
    if busy.unwrap_or(true) {
        return;
    }
    let scale = ui.window().scale_factor();
    let (pw, ph) = ((w * scale).round().clamp(8.0, 1400.0) as u32, (h * scale).round().clamp(8.0, 1800.0) as u32);
    // with another window in front (the game, say) the player holds still, redrawn only when something
    // changes or the pointer passes over the launcher
    if !focused(ui) && !crate::Wardrobe::get(ui).get_lively() && with(|st| st.drawn == Some((pw, ph, st.ver))).unwrap_or(true) {
        return;
    }
    let wd = crate::Wardrobe::get(ui);
    let (open, slot) = (wd.get_open(), wd.get_slot());
    let world = World::get(ui);
    let (half_w, half_h) = ((world.get_win_w() / 2.0).max(1.0), (world.get_win_h() / 2.0).max(1.0));
    let lively = with(|st| {
        st.drawn = Some((pw, ph, st.ver));
        let t = st.start.elapsed().as_secs_f64();
        // motion goes by the clock, so it's the same speed however often frames come
        let dt = st.ticked.elapsed().as_secs_f32().min(0.1);
        st.ticked = Instant::now();
        // Turned a little toward the room, breathing side to side; round the back to show off a cape, back or wings.
        let show_back = open && matches!(slot, 0 | 3 | 4);
        let base = if show_back { std::f32::consts::PI - 0.45 } else { -0.4 } + 0.2 * (t * 0.35).sin() as f32;
        let idle = st.touched.is_none_or(|at| at.elapsed().as_secs_f32() > 2.5);
        let mut turning = st.dragging;
        if !st.dragging {
            st.yaw += st.vel * dt;
            st.vel *= (-1.8 * dt).exp();
            turning = st.vel.abs() > 0.05;
            if idle {
                let mut diff = (base - st.yaw) % std::f32::consts::TAU;
                if diff > std::f32::consts::PI {
                    diff -= std::f32::consts::TAU;
                } else if diff < -std::f32::consts::PI {
                    diff += std::f32::consts::TAU;
                }
                st.yaw += diff * (1.0 - (-1.3 * dt).exp());
                turning |= diff.abs() > 0.1;
            }
        }
        // the head follows the pointer, wherever it is in the window, until they've turned well away from you
        let aim = st.pointer.map_or((0.0, 0.0), |(x, y)| (((x - hx) / half_w).clamp(-1.0, 1.0), ((y - hy) / half_h).clamp(-1.0, 1.0)));
        let ease = 1.0 - (-12.0 * dt).exp();
        st.look.0 += (aim.0 - st.look.0) * ease;
        st.look.1 += (aim.1 - st.look.1) * ease;
        let looking = (aim.0 - st.look.0).abs() + (aim.1 - st.look.1).abs() > 0.004;
        let facing = ((st.yaw.cos() + 0.35) / 0.85).clamp(0.0, 1.0);
        let pose = render::Pose { time: t, head_yaw: -st.look.0 * 0.6 * facing, head_pitch: st.look.1 * 0.35 * facing };
        let job = Job { skin: st.skin.clone(), slim: st.slim, worn: st.worn, pose, yaw: st.yaw, pw, ph };
        st.busy = st.jobs.as_ref().is_some_and(|j| j.send(job).is_ok());
        turning || looking
    })
    .unwrap_or(false);
    wd.set_lively(lively);
}

/// The pointer moved, anywhere in the window: the player looks at it and the world drifts against it.
fn pointer_moved(ui: &AppWindow, x: f32, y: f32) {
    if crate::Nav::get(ui).get_page() != "play" {
        return;
    }
    let world = World::get(ui);
    world.set_px((x / world.get_win_w().max(1.0) * 2.0 - 1.0).clamp(-1.0, 1.0));
    world.set_py((y / world.get_win_h().max(1.0) * 2.0 - 1.0).clamp(-1.0, 1.0));
    with(|st| st.pointer = Some((x, y)));
    crate::Wardrobe::get(ui).set_lively(true);
}

/// Whether the launcher is the window in front.
fn focused(ui: &AppWindow) -> bool {
    use slint::winit_030::WinitWindowAccessor;
    ui.window().with_winit_window(|w| w.has_focus()).unwrap_or(true)
}

/// The active account (uuid, skin url), if any.
async fn active(state: &orbit_launcher_lib::state::AppState) -> Option<(String, Option<String>)> {
    let store = state.accounts.read().await;
    let a = store.accounts.iter().find(|a| store.active.as_deref() == Some(a.uuid.as_str())).or(store.accounts.first())?;
    Some((a.uuid.clone(), a.skin_url.clone()))
}

fn dashed(uuid: &str) -> String {
    let u = uuid.replace('-', "").to_lowercase();
    if u.len() != 32 {
        return u;
    }
    format!("{}-{}-{}-{}-{}", &u[..8], &u[8..12], &u[12..16], &u[16..20], &u[20..])
}

struct Loaded {
    uuid: Option<String>,
    skin: Option<RgbaImage>,
    owned: Result<Vec<String>, String>,
    worn: Option<Value>,
}

/// What the account `uuid` owns, as the cosmetics server says now.
async fn owned_now(state: &orbit_launcher_lib::state::AppState, uuid: &str) -> Result<Vec<String>, String> {
    let v = social::cosmetic_claims_with(state).await.map_err(ctx::err)?;
    let answered = v.get("uuid").and_then(Value::as_str).map(|u| u.replace('-', "").to_lowercase());
    if answered.as_deref() != Some(uuid.replace('-', "").to_lowercase().as_str()) {
        return Err("The cosmetics server answered for another account.".to_string());
    }
    Ok(v.get("cosmetics").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default())
}

/// What Recheck says when it's done: the cosmetics that weren't yours before.
fn recheck_line(before: &HashSet<String>, now: &HashSet<String>) -> String {
    let new: Vec<&str> = data::data().cosmetics.iter().filter(|c| now.contains(&c.id) && !before.contains(&c.id)).map(|c| c.name.as_str()).collect();
    match new.as_slice() {
        [] => "Nothing new".to_string(),
        [one] => format!("New: {one}"),
        [one, two] => format!("New: {one} and {two}"),
        more => format!("{} new cosmetics", more.len()),
    }
}

/// Ask the cosmetics server again what you own, after claiming something on the website. What you
/// had stays as it was when it can't answer, and so does what you wear.
fn recheck(app: &Arc<App>) {
    let Some(ui) = app.weak.upgrade() else { return };
    let w = crate::Wardrobe::get(&ui);
    if w.get_checking() || w.get_loading() {
        return;
    }
    let Some((Some(uuid), answered)) = with(|st| (st.loaded_for.clone(), st.answered)) else { return };
    if !answered {
        // it never answered for this account, so there's an outfit to fetch too
        load(app);
        return;
    }
    w.set_checking(true);
    w.set_status("Checking…".into());
    let state = app.state.clone();
    let asked = uuid.clone();
    app.spawn(
        async move { owned_now(&state, &asked).await },
        move |ui, owned| {
            let w = crate::Wardrobe::get(ui);
            w.set_checking(false);
            // signed in as someone else meanwhile
            if with(|st| st.loaded_for.as_deref() == Some(uuid.as_str())) != Some(true) {
                return;
            }
            let line = match owned {
                Ok(owned) => {
                    let now: HashSet<String> = owned.into_iter().collect();
                    let d = data::data();
                    let line = with(|st| {
                        let line = recheck_line(&st.owned, &now);
                        for worn in st.worn.iter_mut() {
                            if worn.is_some_and(|(i, _)| !now.contains(&d.cosmetics[i].id)) {
                                *worn = None;
                            }
                        }
                        st.owned = now;
                        line
                    })
                    .unwrap_or_default();
                    w.set_owned_count(with(|st| st.owned.len() as i32).unwrap_or(0));
                    show(ui);
                    line
                }
                Err(e) => format!("Couldn't check: {e}"),
            };
            w.set_status(line.into());
        },
    );
}

/// Your skin, what you own and what you wear, for the account signed in now.
fn load(app: &Arc<App>) {
    let Some(ui) = app.weak.upgrade() else { return };
    crate::Wardrobe::get(&ui).set_loading(true);
    let state = app.state.clone();
    app.spawn(
        async move {
            let Some((uuid, skin_url)) = active(&state).await else {
                return Loaded { uuid: None, skin: None, owned: Ok(Vec::new()), worn: None };
            };
            let skin = match &skin_url {
                Some(url) => ctx::fetch_image(&state.http, url).await,
                None => None,
            };
            let skin = match skin {
                Some(s) => Some(s),
                None => ctx::fetch_image(&state.http, &format!("https://mc-heads.net/skin/{uuid}")).await,
            };
            let owned = owned_now(&state, &uuid).await;
            let account = orbit_launcher_lib::commands::auth::active_account(&state).await.ok();
            let worn = match account {
                Some(account) => state
                    .social
                    .request(&state.http, &account, reqwest::Method::GET, &format!("/loadouts?uuids={}", dashed(&uuid)), None)
                    .await
                    .ok()
                    .and_then(|v| v.get(dashed(&uuid)).or(v.get(uuid.as_str())).cloned()),
                None => None,
            };
            Loaded { uuid: Some(uuid), skin, owned, worn }
        },
        |ui, l| {
            let w = crate::Wardrobe::get(ui);
            w.set_loading(false);
            let d = data::data();
            let error = l.owned.as_ref().err().cloned();
            with(|st| {
                st.signed_in = l.uuid.is_some();
                st.loaded_for = l.uuid.clone();
                st.answered = l.owned.is_ok();
                match l.skin {
                    Some(skin) => {
                        let skin = render::modern_skin(&skin);
                        st.slim = render::is_slim(&skin);
                        st.skin = Arc::new(skin);
                    }
                    None => {
                        st.skin = Arc::new(render::mannequin());
                        st.slim = false;
                    }
                }
                st.owned = l.owned.unwrap_or_default().into_iter().collect();
                st.worn = [None; 7];
                if let Some(Value::Object(o)) = l.worn {
                    for (k, v) in o {
                        let Some(slot) = data::SLOTS.iter().position(|(n, _)| *n == k) else { continue };
                        let Some(id) = v.get("id").and_then(Value::as_str) else { continue };
                        let Some(i) = d.cosmetics.iter().position(|c| c.id == id && c.slot == slot) else { continue };
                        let color = v.get("color").and_then(Value::as_i64).map(|c| c as u32).unwrap_or(d.cosmetics[i].default_color);
                        if st.owned.contains(id) {
                            st.worn[slot] = Some((i, color));
                        }
                    }
                }
            });
            w.set_signed_in(l.uuid.is_some());
            w.set_owned_count(with(|st| st.owned.len() as i32).unwrap_or(0));
            show(ui);
            if let Some(e) = error.filter(|_| l.uuid.is_some()) {
                w.set_status(format!("Can't load your cosmetics: {e}").into());
            }
        },
    );
}

/// What's worn, as Orbit Client saves and uploads it.
fn loadout_json() -> Value {
    let d = data::data();
    let mut o = serde_json::Map::new();
    with(|st| {
        for (slot, worn) in st.worn.iter().enumerate() {
            if let Some((i, c)) = worn {
                o.insert(data::SLOTS[slot].0.into(), json!({ "id": d.cosmetics[*i].id, "color": *c as i32 }));
            }
        }
    });
    Value::Object(o)
}

/// Put `loadout` into Orbit Client's settings in each instance that has them (not while it runs),
/// for `uuid`: the current outfit if it belongs to this account, else in the saved outfits.
async fn write_instances(state: &orbit_launcher_lib::state::AppState, uuid: &str, loadout: &Value) {
    let running = state.running_games().await;
    let slots: Vec<&str> = data::SLOTS.iter().map(|(n, _)| *n).collect();
    for summary in inst::instance_list_with(state).await {
        if running.contains(&summary.id) {
            continue;
        }
        let Ok(instance) = inst::instance_get_with(state, summary.id.clone()).await else { continue };
        let path = orbit_launcher_lib::core::instance::game_dir(&state.paths, &instance).join("config").join("orbitclient").join("global.json");
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let Ok(Value::Object(mut root)) = serde_json::from_str::<Value>(&text) else { continue };
        let mut cos = match root.remove("cosmetics") {
            Some(Value::Object(c)) => c,
            _ => serde_json::Map::new(),
        };
        let owner = cos.get("account").and_then(Value::as_str).map(|s| s.replace('-', "").to_lowercase());
        let me = uuid.replace('-', "").to_lowercase();
        if owner.is_none() || owner.as_deref() == Some(me.as_str()) {
            cos.retain(|k, _| !slots.contains(&k.as_str()));
            if let Value::Object(l) = loadout {
                for (k, v) in l {
                    cos.insert(k.clone(), v.clone());
                }
            }
            cos.insert("account".into(), Value::String(dashed(uuid)));
        } else {
            let saved = cos.entry("accounts").or_insert_with(|| json!({}));
            if let Value::Object(saved) = saved {
                saved.retain(|k, _| k.replace('-', "").to_lowercase() != me);
                saved.insert(dashed(uuid), loadout.clone());
            }
        }
        root.insert("cosmetics".into(), Value::Object(cos));
        let tmp = path.with_extension("json.orbit-tmp");
        if let Ok(out) = serde_json::to_string_pretty(&Value::Object(root)) {
            if std::fs::write(&tmp, out).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }
}

/// Send what's worn a moment after the last change.
fn save_soon(app: &Arc<App>) {
    let Some(n) = with(|st| {
        st.edits += 1;
        st.edits
    }) else {
        return;
    };
    let app = app.clone();
    slint::Timer::single_shot(std::time::Duration::from_millis(1200), move || {
        if with(|st| st.edits) != Some(n) {
            return;
        }
        let Some(uuid) = with(|st| st.loaded_for.clone()).flatten() else { return };
        let loadout = loadout_json();
        if let Some(ui) = app.weak.upgrade() {
            crate::Wardrobe::get(&ui).set_status("Saving…".into());
        }
        let state = app.state.clone();
        app.spawn(
            async move {
                let sent = social::cosmetic_loadout_put_with(&state, &loadout).await.map_err(ctx::err);
                write_instances(&state, &uuid, &loadout).await;
                sent
            },
            |ui, sent| {
                let w = crate::Wardrobe::get(ui);
                match sent {
                    Ok(_) => w.set_status("Saved".into()),
                    Err(e) => w.set_status(format!("Couldn't save: {e}").into()),
                }
            },
        );
    });
}

pub fn init(app: &Arc<App>, ui: &AppWindow) {
    ST.with(|s| {
        *s.borrow_mut() = Some(St {
            skin: Arc::new(render::mannequin()),
            slim: false,
            signed_in: false,
            owned: HashSet::new(),
            worn: [None; 7],
            yaw: -0.4,
            vel: 0.0,
            dragging: false,
            spun_at: Instant::now(),
            ticked: Instant::now(),
            pointer: None,
            look: (0.0, 0.0),
            jobs: start_drawing(ui.as_weak()),
            busy: false,
            missed: None,
            touched: None,
            start: Instant::now(),
            icons: vec![None; data::data().cosmetics.len()],
            edits: 0,
            loaded_for: None,
            answered: false,
            ver: 0,
            drawn: None,
        })
    });
    let w = crate::Wardrobe::get(ui);
    w.set_items(ModelRc::from(ITEMS.with(|m| m.clone())));
    w.set_swatches(ModelRc::from(SW.with(|m| m.clone())));
    w.set_status("Loading…".into());

    let weak = ui.as_weak();
    w.on_tick(move |wd, ht, hx, hy| {
        if let Some(ui) = weak.upgrade() {
            frame(&ui, wd, ht, hx, hy);
        }
    });
    // Straight from the window, because a control under the pointer keeps its movements to itself.
    {
        use slint::winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor};
        let weak = ui.as_weak();
        // Test runs only: their pointer isn't the real one, so Windows says it left straight away.
        let keep_pointer = std::env::var_os("ORBIT_NATIVE_NO_DRAG").is_some();
        ui.window().on_winit_window_event(move |win, event| {
            if keep_pointer && matches!(event, WindowEvent::CursorLeft { .. }) {
                return EventResult::PreventDefault;
            }
            if matches!(event, WindowEvent::MouseInput { state, .. } if state.is_pressed()) {
                crate::editor::clicked_beside();
            }
            if let WindowEvent::Resized(size) = event {
                crate::fit_zoom(win, size.width, size.height);
            }
            if let (WindowEvent::CursorMoved { position, .. }, Some(ui)) = (event, weak.upgrade()) {
                let k = win.scale_factor().max(0.1);
                pointer_moved(&ui, position.x as f32 / k, position.y as f32 / k);
            }
            EventResult::Propagate
        });
    }
    let weak = ui.as_weak();
    w.on_spin(move |dx| {
        with(|st| {
            let turn = dx * 0.012;
            // the speed of the last few movements, for the flick when you let go
            let dt = st.spun_at.elapsed().as_secs_f32().clamp(0.002, 0.1);
            let now = (turn / dt).clamp(-12.0, 12.0);
            st.vel = if st.dragging { st.vel * 0.7 + now * 0.3 } else { 0.0 };
            st.spun_at = Instant::now();
            st.dragging = true;
            st.ver += 1;
            st.yaw += turn;
            st.touched = Some(Instant::now());
        });
        if let Some(ui) = weak.upgrade() {
            crate::Wardrobe::get(&ui).set_lively(true);
        }
    });
    w.on_spun(|| {
        with(|st| {
            // held still before letting go: no flick
            if !st.dragging || st.spun_at.elapsed().as_millis() > 80 {
                st.vel = 0.0;
            }
            st.dragging = false;
            st.touched = Some(Instant::now());
        });
    });
    let weak = ui.as_weak();
    w.on_set_slot(move |i| {
        if let Some(ui) = weak.upgrade() {
            crate::Wardrobe::get(&ui).set_slot(i);
            crate::Wardrobe::get(&ui).set_hover_name("".into());
            show(&ui);
        }
    });
    let weak = ui.as_weak();
    let app2 = app.clone();
    w.on_pick(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        let d = data::data();
        let Some(i) = d.cosmetics.iter().position(|c| c.id == id.as_str()) else { return };
        let ok = with(|st| {
            if !st.signed_in || !st.owned.contains(id.as_str()) {
                return false;
            }
            let slot = d.cosmetics[i].slot;
            st.worn[slot] = match st.worn[slot] {
                Some((wi, _)) if wi == i => None,
                _ => Some((i, d.cosmetics[i].default_color)),
            };
            true
        })
        .unwrap_or(false);
        if ok {
            show(&ui);
            save_soon(&app2);
        }
    });
    let weak = ui.as_weak();
    let app2 = app.clone();
    w.on_take_off(move || {
        let Some(ui) = weak.upgrade() else { return };
        let slot = crate::Wardrobe::get(&ui).get_slot().clamp(0, 6) as usize;
        with(|st| st.worn[slot] = None);
        show(&ui);
        save_soon(&app2);
    });
    let weak = ui.as_weak();
    let app2 = app.clone();
    w.on_set_color(move |k| {
        let Some(ui) = weak.upgrade() else { return };
        let slot = crate::Wardrobe::get(&ui).get_slot().clamp(0, 6) as usize;
        let d = data::data();
        with(|st| {
            if let Some((i, _)) = st.worn[slot] {
                let def = d.cosmetics[i].default_color;
                let list: Vec<u32> = std::iter::once(def).chain(SWATCHES.iter().copied().filter(|c| *c != def)).collect();
                if let Some(c) = list.get(k as usize) {
                    st.worn[slot] = Some((i, *c));
                }
            }
        });
        show(&ui);
        save_soon(&app2);
    });
    let app2 = app.clone();
    w.on_recheck(move || recheck(&app2));
    let app2 = app.clone();
    w.on_sign_in(move || crate::account::sign_in(&app2));

    // every cosmetic's picture, off the UI thread
    app.spawn(
        async {
            tokio::task::spawn_blocking(|| (0..data::data().cosmetics.len()).map(|i| icon(i, 104).map(|img| ctx::pixels(&img))).collect::<Vec<Option<Pixels>>>())
                .await
                .unwrap_or_default()
        },
        |ui, icons| {
            with(|st| {
                for (i, px) in icons.into_iter().enumerate() {
                    if let (Some(px), Some(slot)) = (px, st.icons.get_mut(i)) {
                        *slot = Some(Image::from_rgba8(px));
                    }
                }
            });
            show(ui);
        },
    );

    load(app);
    let app2 = app.clone();
    ctx::on_event(move |_, event, _| {
        if event == "account://changed" {
            load(&app2);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recheck_names_only_what_is_new() {
        let all = &data::data().cosmetics;
        let set = |r: std::ops::Range<usize>| all[r].iter().map(|c| c.id.clone()).collect::<HashSet<String>>();
        assert_eq!(recheck_line(&set(0..2), &set(0..2)), "Nothing new");
        assert_eq!(recheck_line(&set(0..2), &set(0..1)), "Nothing new");
        assert_eq!(recheck_line(&set(0..2), &set(0..3)), format!("New: {}", all[2].name));
        assert_eq!(recheck_line(&set(0..0), &set(0..2)), format!("New: {} and {}", all[0].name, all[1].name));
        assert_eq!(recheck_line(&set(0..1), &set(0..5)), "4 new cosmetics");
        // a cosmetic this version doesn't know can't be shown, so it isn't announced
        assert_eq!(recheck_line(&set(0..0), &HashSet::from(["from-the-future".to_string()])), "Nothing new");
    }
}
