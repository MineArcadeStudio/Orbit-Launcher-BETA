//! Pixel-art landscapes for instance tiles: each instance gets its own little world, drawn from its id.

use image::{Rgba, RgbaImage};

struct Rng(u32);
impl Rng {
    fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_add(0x6d2b79f5);
        let mut t = self.0;
        t = (t ^ (t >> 15)).wrapping_mul(1 | t);
        t = (t.wrapping_add((t ^ (t >> 7)).wrapping_mul(61 | t))) ^ t;
        ((t ^ (t >> 14)) as f64 / 4294967296.0) as f32
    }
}

fn hash(text: &str) -> u32 {
    text.bytes().fold(7u32, |h, c| h.wrapping_mul(31).wrapping_add(c as u32))
}

#[derive(Clone, Copy)]
struct Theme {
    sky: (u32, u32),
    sun: Option<u32>,
    top: u32,
    dirt: u32,
    stone: u32,
    trees: u8, // 0 none, 1 oak, 2 pine
    water: Option<u32>,
    snow: bool,
    stars: bool,
    island: bool,
    h: f32,
}

const MEADOW: Theme = Theme { sky: (0x6fb6ff, 0xbfe3ff), sun: Some(0xfff3b0), top: 0x5fae3a, dirt: 0x866043, stone: 0x7d7d7d, trees: 1, water: Some(0x3f76e4), snow: false, stars: false, island: false, h: 0.55 };
const SNOW: Theme = Theme { sky: (0x9fb8d6, 0xe3edf7), sun: None, top: 0xf4f8fb, dirt: 0x866043, stone: 0x7d7d7d, trees: 2, water: None, snow: true, stars: false, island: false, h: 0.5 };
const NIGHT: Theme = Theme { sky: (0x160f2e, 0x3b2a6b), sun: None, top: 0x3d6b4a, dirt: 0x4a3a2e, stone: 0x4a4a55, trees: 0, water: None, snow: false, stars: true, island: false, h: 0.62 };
const SKY: Theme = Theme { sky: (0x79c0ff, 0xdff1ff), sun: Some(0xfff6c4), top: 0x5fae3a, dirt: 0x866043, stone: 0x7d7d7d, trees: 1, water: None, snow: false, stars: false, island: true, h: 0.5 };
const DESERT: Theme = Theme { sky: (0xf2b36b, 0xfde2b0), sun: Some(0xfff1c9), top: 0xe3cf8f, dirt: 0xd5bd7a, stone: 0xb59a5d, trees: 0, water: None, snow: false, stars: false, island: false, h: 0.6 };
const NETHER: Theme = Theme { sky: (0x2a0b0b, 0x5c1a12), sun: None, top: 0x7a2a24, dirt: 0x5e1f1b, stone: 0x3b1412, trees: 0, water: Some(0xf07a1c), snow: false, stars: false, island: false, h: 0.58 };

fn theme_for(id: &str, name: &str, tags: &[String]) -> Theme {
    let n = name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| n.contains(w));
    if tags.iter().any(|t| t == "orbit-client") {
        NIGHT
    } else if has(&["christmas", "xmas", "snow", "winter", "frost", "ice"]) {
        SNOW
    } else if has(&["skyblock", "sky", "island", "void"]) {
        SKY
    } else if has(&["nether", "hell", "fire"]) {
        NETHER
    } else if has(&["desert", "sand", "dune"]) {
        DESERT
    } else {
        [MEADOW, MEADOW, SNOW, DESERT, SKY][(hash(id) % 5) as usize]
    }
}

fn rgb(hex: u32, f: f32) -> Rgba<u8> {
    let c = |v: u32| ((v & 255) as f32 * f).clamp(0.0, 255.0) as u8;
    Rgba([c(hex >> 16), c(hex >> 8), c(hex), 255])
}

fn rect(img: &mut RgbaImage, x: f32, y: f32, w: f32, h: f32, color: Rgba<u8>) {
    let (iw, ih) = (img.width() as i32, img.height() as i32);
    for py in (y as i32).max(0)..((y + h) as i32).min(ih) {
        for px in (x as i32).max(0)..((x + w) as i32).min(iw) {
            let a = color[3] as f32 / 255.0;
            let p = img.get_pixel_mut(px as u32, py as u32);
            for c in 0..3 {
                p[c] = (p[c] as f32 * (1.0 - a) + color[c] as f32 * a) as u8;
            }
        }
    }
}

pub fn scene(id: &str, name: &str, tags: &[String], w: u32, h: u32) -> RgbaImage {
    let s = theme_for(id, name, tags);
    let mut img = RgbaImage::new(w, h);
    let mut r = Rng(hash(id));
    let (wf, hf) = (w as f32, h as f32);
    let b = (wf / 40.0).round().max(4.0);
    for y in 0..h {
        let t = y as f32 / hf;
        let mix = |a: u32, c: u32, sh: u32| (((a >> sh) & 255) as f32 * (1.0 - t) + ((c >> sh) & 255) as f32 * t) as u8;
        let px = Rgba([mix(s.sky.0, s.sky.1, 16), mix(s.sky.0, s.sky.1, 8), mix(s.sky.0, s.sky.1, 0), 255]);
        for x in 0..w {
            img.put_pixel(x, y, px);
        }
    }
    if s.stars {
        for _ in 0..(w / 6) {
            let a = (0.3 + r.next() * 0.7) * 255.0;
            let (x, y) = ((r.next() * wf / 2.0).floor() * 2.0, (r.next() * hf * 0.3).floor() * 2.0);
            rect(&mut img, x, y, 2.0, 2.0, Rgba([255, 255, 255, a as u8]));
        }
        rect(&mut img, wf * 0.7, hf * 0.1, b * 2.0, b * 2.0, rgb(0xe9e6ff, 1.0));
    }
    if let Some(sun) = s.sun {
        rect(&mut img, wf * (0.6 + r.next() * 0.25), hf * 0.12, b * 2.5, b * 2.5, rgb(sun, 1.0));
    }
    if !s.stars && s.top != NETHER.top {
        for _ in 0..3 {
            let (cx, cy) = (r.next() * wf, hf * (0.08 + r.next() * 0.18));
            for k in 0..4 {
                let x = ((cx + k as f32 * b * 1.2) / b).floor() * b;
                let y = ((cy + (k % 2) as f32 * b * 0.5) / b).floor() * b;
                rect(&mut img, x, y, b * 2.0, b, Rgba([255, 255, 255, 217]));
            }
        }
    }
    let cols = (wf / b).ceil() as i32;
    let rows = (hf / b).ceil() as i32;
    let (a1, a2) = (r.next() * 6.0, r.next() * 6.0);
    let height = |i: i32| (rows as f32 * s.h + ((i as f32) * 0.18 + a1).sin() * rows as f32 * 0.09 + ((i as f32) * 0.05 + a2).sin() * rows as f32 * 0.12).floor() as i32;
    let island_top = |i: i32| (rows as f32 * 0.48 + ((i as f32 - cols as f32 * 0.45).abs() / (cols as f32 * 0.3)).powi(2) * 3.0).floor() as i32;
    let block = |img: &mut RgbaImage, r: &mut Rng, i: i32, j: i32, c: u32| {
        let f = 0.88 + r.next() * 0.22;
        rect(img, i as f32 * b, j as f32 * b, b, b, rgb(c, f));
    };
    if s.island {
        for i in 0..cols {
            let d = (i as f32 - cols as f32 * 0.45).abs();
            if d > cols as f32 * 0.3 {
                continue;
            }
            let top = island_top(i);
            let depth = ((1.0 - (d / (cols as f32 * 0.3)).powf(1.5)) * rows as f32 * 0.32).floor() as i32;
            for j in top..top + depth {
                block(&mut img, &mut r, i, j, if j == top { s.top } else if j < top + 3 { s.dirt } else { s.stone });
            }
        }
    } else {
        for i in 0..cols {
            let t = height(i);
            for j in t..rows {
                block(&mut img, &mut r, i, j, if j == t { s.top } else if j < t + 3 { s.dirt } else { s.stone });
            }
            if s.snow {
                rect(&mut img, i as f32 * b, t as f32 * b, b, b * 0.4, Rgba([255, 255, 255, 255]));
            }
        }
        if let Some(fluid) = s.water {
            let level = (rows as f32 * 0.68).floor() as i32;
            for i in 0..cols {
                for j in level..height(i) {
                    let f = 0.9 + r.next() * 0.15;
                    rect(&mut img, i as f32 * b, j as f32 * b, b, b, rgb(fluid, f));
                }
            }
        }
    }
    let trees: Vec<i32> = if s.island {
        vec![(cols as f32 * 0.33) as i32, (cols as f32 * 0.55) as i32]
    } else {
        (0..cols / 9).map(|_| (r.next() * cols as f32) as i32).collect()
    };
    for i in trees {
        let t = if s.island { island_top(i) } else { height(i) };
        if !s.island && s.water.is_some() && t as f32 > rows as f32 * 0.68 {
            continue;
        }
        match s.trees {
            1 => {
                for k in 1..=4 {
                    block(&mut img, &mut r, i, t - k, 0x6b4f2a);
                }
                for dx in -2..=2 {
                    for dy in 5..=7 {
                        if !(dx == 2 || dx == -2) || dy != 7 {
                            block(&mut img, &mut r, i + dx, t - dy, 0x3f8a2c);
                        }
                    }
                }
            }
            2 => {
                for k in 1..=3 {
                    block(&mut img, &mut r, i, t - k, 0x5a3e22);
                }
                for l in 0..4 {
                    let wdt = 3 - (l as f32 * 0.8) as i32;
                    let y = (t as f32 - 4.0 - l as f32 * 1.5) as i32;
                    for dx in -wdt..=wdt {
                        block(&mut img, &mut r, i + dx, y, 0x2f5d3a);
                        rect(&mut img, (i + dx) as f32 * b, y as f32 * b, b, b * 0.35, Rgba([255, 255, 255, 255]));
                    }
                }
            }
            _ => {}
        }
    }
    if s.snow {
        for _ in 0..(w / 5) {
            let (x, y) = (r.next() * wf, r.next() * hf * 0.7);
            rect(&mut img, x, y, 2.0, 2.0, Rgba([255, 255, 255, 230]));
        }
    }
    img
}

// ---------------------------------------------------------------------------------------------
// Planets: Orbit's look for instances. Each instance is a small world (gas giant with a ring,
// ice, lava, ocean or crystal), lit from the top left with a coloured atmosphere at the rim.

pub const PLANET_KINDS: [&str; 5] = ["gas", "ice", "lava", "ocean", "crystal"];

/// The kind an instance gets when it hasn't picked one.
pub fn planet_kind_for(id: &str) -> &'static str {
    PLANET_KINDS[(hash(id) % PLANET_KINDS.len() as u32) as usize]
}

fn noise2(seed: u32, x: f32, y: f32) -> f32 {
    let lattice = |ix: i32, iy: i32| -> f32 {
        let mut h = seed ^ (ix as u32).wrapping_mul(0x27d4eb2d) ^ (iy as u32).wrapping_mul(0x165667b1);
        h = (h ^ (h >> 15)).wrapping_mul(0x85ebca6b);
        h ^= h >> 13;
        (h & 0xffff) as f32 / 65535.0
    };
    let (x0, y0) = (x.floor() as i32, y.floor() as i32);
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let s = |t: f32| t * t * (3.0 - 2.0 * t);
    let a = lattice(x0, y0) + (lattice(x0 + 1, y0) - lattice(x0, y0)) * s(fx);
    let b = lattice(x0, y0 + 1) + (lattice(x0 + 1, y0 + 1) - lattice(x0, y0 + 1)) * s(fx);
    a + (b - a) * s(fy)
}

fn fbm(seed: u32, x: f32, y: f32) -> f32 {
    let (mut sum, mut amp, mut freq) = (0.0, 0.5, 1.0);
    for o in 0..4 {
        sum += noise2(seed.wrapping_add(o * 1013), x * freq, y * freq) * amp;
        amp *= 0.5;
        freq *= 2.1;
    }
    sum
}

fn mix(a: u32, b: u32, t: f32) -> [f32; 3] {
    let c = |v: u32, s: u32| ((v >> s) & 0xff) as f32;
    let t = t.clamp(0.0, 1.0);
    [c(a, 16) + (c(b, 16) - c(a, 16)) * t, c(a, 8) + (c(b, 8) - c(a, 8)) * t, c(a, 0) + (c(b, 0) - c(a, 0)) * t]
}

/// A planet of `size` pixels square (the ring of a gas giant fits inside it).
pub fn planet(id: &str, kind: &str, size: u32) -> RgbaImage {
    let mut img = RgbaImage::new(size, size);
    let seed = hash(id);
    let ring = kind == "gas";
    let r = size as f32 * if ring { 0.30 } else { 0.42 };
    let c = size as f32 / 2.0;
    let (atmo, surface): (u32, Box<dyn Fn(f32, f32) -> [f32; 3]>) = match kind {
        "gas" => (0xb9a8ff, Box::new(move |u, v| {
            let band = (v * 7.0 + fbm(seed, u * 2.0, v * 6.0) * 2.4).sin() * 0.5 + 0.5;
            mix(0x6d5fc9, 0xe9ddff, band)
        })),
        "ice" => (0xa8e4ff, Box::new(move |u, v| {
            let n = fbm(seed, u * 3.0, v * 3.0);
            if n > 0.56 { mix(0xe8f7ff, 0xffffff, (n - 0.56) * 4.0) } else { mix(0x5aa6d6, 0xbfe6fb, n * 1.8) }
        })),
        "lava" => (0xff9a5a, Box::new(move |u, v| {
            let n = fbm(seed, u * 3.4, v * 3.4);
            if (n - 0.5).abs() < 0.035 { mix(0xff7a1c, 0xffd36b, 1.0 - (n - 0.5).abs() * 28.0) } else { mix(0x2a1210, 0x5a2a20, n) }
        })),
        "ocean" => (0x7fc8ff, Box::new(move |u, v| {
            let n = fbm(seed, u * 2.6, v * 2.6);
            if n > 0.55 { mix(0x4f9a4a, 0xc9b27a, (n - 0.55) * 3.0) } else { mix(0x14407a, 0x2f86c9, n * 1.6) }
        })),
        _ => (0xff9ad0, Box::new(move |u, v| {
            let n = fbm(seed, u * 4.0, v * 4.0);
            let facet = ((n * 9.0).floor() / 9.0).fract();
            mix(0x7a2a8f, 0xffb3e1, facet * 1.4)
        })),
    };
    let atmo_rgb = mix(atmo, atmo, 0.0);
    // ring behind / in front
    let draw_ring = |img: &mut RgbaImage, front: bool| {
        if !ring {
            return;
        }
        for py in 0..size {
            for px in 0..size {
                let (dx, dy) = (px as f32 + 0.5 - c, py as f32 + 0.5 - c);
                // tilted ellipse
                let (ca, sa) = ((-0.35f32).cos(), (-0.35f32).sin());
                let (rx, ry) = (dx * ca - dy * sa, dx * sa + dy * ca);
                let e = (rx / (r * 1.62)).powi(2) + (ry / (r * 0.42)).powi(2);
                let e2 = (rx / (r * 1.25)).powi(2) + (ry / (r * 0.30)).powi(2);
                if e <= 1.0 && e2 >= 1.0 {
                    let is_front = ry > 0.0;
                    if is_front != front {
                        continue;
                    }
                    if !front && dx * dx + dy * dy < r * r {
                        continue;
                    }
                    let shade = 0.55 + 0.35 * ((rx / r) * 3.0).sin().abs();
                    let p = img.get_pixel_mut(px, py);
                    let a = 210.0;
                    let blend = |dst: u8, src: f32| (dst as f32 * (1.0 - a / 255.0) + src * a / 255.0) as u8;
                    *p = Rgba([blend(p[0], 220.0 * shade), blend(p[1], 210.0 * shade), blend(p[2], 255.0 * shade), p[3].max(a as u8)]);
                }
            }
        }
    };
    draw_ring(&mut img, false);
    for py in 0..size {
        for px in 0..size {
            let (dx, dy) = ((px as f32 + 0.5 - c) / r, (py as f32 + 0.5 - c) / r);
            let d2 = dx * dx + dy * dy;
            if d2 > 1.0 {
                // soft atmosphere glow just outside the disc
                let d = d2.sqrt();
                if d < 1.12 {
                    let a = ((1.12 - d) / 0.12).powi(2) * 90.0;
                    img.put_pixel(px, py, Rgba([atmo_rgb[0] as u8, atmo_rgb[1] as u8, atmo_rgb[2] as u8, a as u8]));
                }
                continue;
            }
            let z = (1.0 - d2).sqrt();
            // sphere-mapped surface coordinates
            let u = dx / (z + 1.0) * 1.6 + 3.0;
            let v = dy / (z + 1.0) * 1.6 + 3.0;
            let base = surface(u, v);
            let light = (-0.55 * dx - 0.6 * dy + 0.58 * z).max(0.0);
            let lit = 0.18 + 0.95 * light;
            let rim = (1.0 - z).powf(2.2);
            let hi = ((-0.45 - dx).powi(2) + (-0.5 - dy).powi(2)).sqrt();
            let spec = ((0.45 - hi).max(0.0) / 0.45).powi(2) * 0.18;
            let mut out = [0u8; 3];
            for i in 0..3 {
                let v = base[i] * lit * (1.0 - rim * 0.6) + atmo_rgb[i] * rim * 0.85 + 255.0 * spec;
                out[i] = v.clamp(0.0, 255.0) as u8;
            }
            // anti-aliased edge
            let edge = ((1.0 - d2.sqrt()) * r).clamp(0.0, 1.0);
            img.put_pixel(px, py, Rgba([out[0], out[1], out[2], (edge * 255.0) as u8]));
        }
    }
    draw_ring(&mut img, true);
    img
}
