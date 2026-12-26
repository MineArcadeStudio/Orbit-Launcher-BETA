//! The first start's intro (ui/intro.slint): blue energy, Orbit's two stars, and a swoop into the launcher.
//! Shown once per PC (`"intro": true` in native-news.json), never with Reduce motion on.
//! The energy is a run of small grey JPEGs, 30 a second, coloured here and scaled up by the window.

use std::cell::{Cell, RefCell};
use std::sync::mpsc::{sync_channel, Receiver};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Global, Image, SharedPixelBuffer, Timer, TimerMode};

use crate::ctx::{App, Pixels};
use crate::{AppWindow, Intro, Shell, Theme};

/// Each frame: its length (u32, little endian), then the JPEG.
static FRAMES: &[u8] = include_bytes!("../assets/intro.bin");
const FPS: f32 = 30.0;
/// When the energy starts to clear, and when it's all over. As in intro.slint.
const GO: f32 = 2.25;
const END: f32 = 3.1;
/// The longest one step may be, so a slow moment while the launcher loads pauses the intro instead of cutting it.
const STEP: f32 = 0.05;

type Then = Box<dyn FnOnce(&AppWindow)>;
thread_local! {
    static T: Cell<f32> = const { Cell::new(0.0) };
    static TIMER: RefCell<Option<Timer>> = const { RefCell::new(None) };
    static THEN: RefCell<Vec<Then>> = const { RefCell::new(Vec::new()) };
}

fn frames() -> impl Iterator<Item = &'static [u8]> {
    let mut rest = FRAMES;
    std::iter::from_fn(move || {
        let (len, tail) = rest.split_first_chunk::<4>()?;
        let (frame, tail) = tail.split_at_checked(u32::from_le_bytes(*len) as usize)?;
        rest = tail;
        Some(frame)
    })
}

/// Brightness to colour: deep blue, sky blue, then nearly white. Premultiplied, so the dark is see-through.
fn palette() -> [[u8; 4]; 256] {
    const AT: [f32; 5] = [0.0, 0.25, 0.6, 0.85, 1.0];
    const TO: [[f32; 3]; 5] = [[0.0, 0.0, 0.0], [8.0, 62.0, 130.0], [70.0, 165.0, 235.0], [175.0, 228.0, 255.0], [240.0, 250.0, 255.0]];
    std::array::from_fn(|v| {
        let l = (v as f32 / 255.0).powi(2);
        let i = AT.iter().rposition(|a| *a <= l).unwrap_or(0).min(3);
        let f = (l - AT[i]) / (AT[i + 1] - AT[i]);
        let c: [u8; 3] = std::array::from_fn(|k| (TO[i][k] + (TO[i + 1][k] - TO[i][k]) * f).round() as u8);
        [c[0], c[1], c[2], c[0].max(c[1]).max(c[2])]
    })
}

fn decode(jpeg: &[u8], palette: &[[u8; 4]; 256]) -> Option<Pixels> {
    let grey = image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg).ok()?.into_luma8();
    let mut out = SharedPixelBuffer::new(grey.width(), grey.height());
    for (to, from) in out.make_mut_bytes().chunks_exact_mut(4).zip(grey.as_raw()) {
        to.copy_from_slice(&palette[*from as usize]);
    }
    Some(out)
}

/// One frame as a still picture.
pub fn still(at: usize) -> Image {
    frames().nth(at).and_then(|f| decode(f, &palette())).map(Image::from_rgba8_premultiplied).unwrap_or_default()
}

/// Decodes on its own thread, a few frames ahead.
fn decoder() -> Receiver<Option<Pixels>> {
    let (tx, rx) = sync_channel(6);
    std::thread::spawn(move || {
        let palette = palette();
        for frame in frames() {
            if tx.send(decode(frame, &palette)).is_err() {
                return; // over
            }
        }
    });
    rx
}

/// Runs this once the intro is over, or after the splash when there is none.
pub fn then(ui: &AppWindow, f: impl FnOnce(&AppWindow) + 'static) {
    if Intro::get(ui).get_active() {
        return THEN.with(|t| t.borrow_mut().push(Box::new(f)));
    }
    let weak = ui.as_weak();
    Timer::single_shot(Duration::from_millis(900), move || {
        if let Some(ui) = weak.upgrade() {
            f(&ui);
        }
    });
}

/// Before anything that waits for it (`then`), after the settings are read.
pub fn init(app: &App, ui: &AppWindow) {
    if crate::news::prefs(app).get("intro").and_then(|v| v.as_bool()) == Some(true) || Theme::get(ui).get_reduce_motion() {
        return;
    }
    crate::news::save_prefs(app, |p| {
        p.insert("intro".into(), true.into());
    });
    let g = Intro::get(ui);
    g.set_active(true);
    g.on_skip(|| T.with(|t| t.set(t.get().max(GO))));

    let energy = decoder();
    let weak = ui.as_weak();
    let (mut last, mut shown) = (None::<Instant>, 0usize);
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(8), move || {
        let Some(ui) = weak.upgrade() else { return };
        // The pages are made behind it first.
        if !Shell::get(&ui).get_ready() {
            return;
        }
        let step = last.replace(Instant::now()).map_or(0.0, |l| l.elapsed().as_secs_f32()).min(STEP);
        let t = T.with(|c| {
            c.set(c.get() + step);
            c.get()
        });
        let g = Intro::get(&ui);
        g.set_t(t);
        let mut frame = None;
        while shown <= (t * FPS) as usize {
            let Ok(next) = energy.try_recv() else { break };
            shown += 1;
            frame = next.or(frame);
        }
        if let Some(frame) = frame {
            g.set_energy(Image::from_rgba8_premultiplied(frame));
        }
        if t >= END && g.get_active() {
            g.set_active(false);
            g.set_energy(Image::default());
            log::info!("intro: played");
            // Not from inside its own callback.
            Timer::single_shot(Duration::ZERO, move || {
                TIMER.with(|t| t.borrow_mut().take());
                for f in THEN.with(|t| std::mem::take(&mut *t.borrow_mut())) {
                    f(&ui);
                }
            });
        }
    });
    TIMER.with(|t| *t.borrow_mut() = Some(timer));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_frame_opens() {
        let palette = palette();
        let sizes: Vec<_> = frames().map(|f| decode(f, &palette).map(|p| (p.width(), p.height()))).collect();
        assert_eq!(sizes.len(), (END * FPS).round() as usize);
        assert!(sizes.iter().all(|s| *s == Some((960, 600))));
        assert_eq!(palette[0], [0, 0, 0, 0]);
        assert_eq!(palette[255], [240, 250, 255, 255]);
    }
}
