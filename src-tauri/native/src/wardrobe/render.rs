//! A small software renderer for the player preview: the player's skin as Minecraft's player model,
//! with Orbit Client's cosmetics on it, drawn with a depth buffer at 2× and scaled down for smooth
//! edges (only the faces turned toward you, row by row). Model space is Minecraft's: pixels, y down, the player facing -z, neck at the origin.

use std::sync::OnceLock;

use image::RgbaImage;

use super::data::{self, Data, Voxels};

type V3 = [f32; 3];

fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn norm(a: V3) -> V3 {
    let l = dot(a, a).sqrt().max(1e-6);
    [a[0] / l, a[1] / l, a[2] / l]
}

/// A rotation (3×3, rows) and a translation.
#[derive(Clone, Copy)]
pub struct Mat {
    r: [[f32; 3]; 3],
    t: V3,
}

impl Mat {
    pub const ID: Mat = Mat { r: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]], t: [0.; 3] };

    pub fn translate(t: V3) -> Mat {
        Mat { t, ..Mat::ID }
    }
    fn rx(a: f32) -> Mat {
        let (s, c) = a.sin_cos();
        Mat { r: [[1., 0., 0.], [0., c, -s], [0., s, c]], t: [0.; 3] }
    }
    fn ry(a: f32) -> Mat {
        let (s, c) = a.sin_cos();
        Mat { r: [[c, 0., s], [0., 1., 0.], [-s, 0., c]], t: [0.; 3] }
    }
    fn rz(a: f32) -> Mat {
        let (s, c) = a.sin_cos();
        Mat { r: [[c, -s, 0.], [s, c, 0.], [0., 0., 1.]], t: [0.; 3] }
    }
    /// Minecraft's ModelPart turn: about z, then y, then x (x applied first).
    pub fn zyx(x: f32, y: f32, z: f32) -> Mat {
        Mat::rz(z).mul(&Mat::ry(y)).mul(&Mat::rx(x))
    }
    pub fn mul(&self, o: &Mat) -> Mat {
        let mut r = [[0f32; 3]; 3];
        for (i, row) in r.iter_mut().enumerate() {
            for (j, v) in row.iter_mut().enumerate() {
                *v = (0..3).map(|k| self.r[i][k] * o.r[k][j]).sum();
            }
        }
        Mat { r, t: add(self.dir(o.t), self.t) }
    }
    pub fn dir(&self, v: V3) -> V3 {
        [dot(self.r[0], v), dot(self.r[1], v), dot(self.r[2], v)]
    }
    pub fn point(&self, v: V3) -> V3 {
        add(self.dir(v), self.t)
    }
}

enum Kind {
    Color { rgb: [u8; 3], glow: bool },
    /// `tex` indexes Scene::textures; uv per corner in texture pixels, clamped to `rect`.
    Tex { tex: usize, uv: [[f32; 2]; 4], rect: [f32; 4], opaque: bool },
}

struct Quad {
    p: [V3; 4],
    n: V3,
    kind: Kind,
}

/// What to draw: quads in model pixels, and the textures they use.
#[derive(Default)]
pub struct Scene<'a> {
    quads: Vec<Quad>,
    textures: Vec<&'a RgbaImage>,
}

pub struct Camera {
    pub yaw: f32,
    pub pitch: f32,
    /// Output pixels per model pixel.
    pub scale: f32,
    /// Where the model's origin lands, in output pixels.
    pub cx: f32,
    pub cy: f32,
}

// ---------- the player ----------

/// Which arms: slim skins have 3-pixel arms.
pub fn is_slim(skin: &RgbaImage) -> bool {
    skin.height() >= 64 && (20..32).all(|y| skin.get_pixel(54, y)[3] == 0 && skin.get_pixel(55, y)[3] == 0)
}

/// An old 64×32 skin made into the 64×64 layout (left arm and leg mirrored from the right), as the game does.
pub fn modern_skin(skin: &RgbaImage) -> RgbaImage {
    if skin.height() >= 64 || skin.width() != 64 {
        return skin.clone();
    }
    let mut out = RgbaImage::new(64, 64);
    image::imageops::overlay(&mut out, skin, 0, 0);
    let mut copy = |x: u32, y: u32, dx: i32, dy: i32, w: u32, h: u32| {
        for j in 0..h {
            for i in 0..w {
                let p = *skin.get_pixel(x + i, y + j);
                out.put_pixel((x as i32 + dx) as u32 + (w - 1 - i), (y as i32 + dy) as u32 + j, p);
            }
        }
    };
    copy(4, 16, 16, 32, 4, 4);
    copy(8, 16, 16, 32, 4, 4);
    copy(0, 20, 24, 32, 4, 12);
    copy(4, 20, 16, 32, 4, 12);
    copy(8, 20, 8, 32, 4, 12);
    copy(12, 20, 16, 32, 4, 12);
    copy(44, 16, -8, 32, 4, 4);
    copy(48, 16, -8, 32, 4, 4);
    copy(40, 20, 0, 32, 4, 12);
    copy(44, 20, -8, 32, 4, 12);
    copy(48, 20, -16, 32, 4, 12);
    copy(52, 20, -8, 32, 4, 12);
    out
}

/// A plain stand-in skin (no account): soft greys, so the cosmetics still show on someone.
pub fn mannequin() -> RgbaImage {
    RgbaImage::from_fn(64, 64, |x, y| {
        let base: [u8; 3] = match (x, y) {
            (0..=31, 0..=15) => [0x74, 0x78, 0x88],
            (16..=39, 16..=31) => [0x5c, 0x60, 0x70],
            (40..=55, 16..=31) | (32..=47, 48..=63) => [0x68, 0x6c, 0x7c],
            (0..=15, 16..=31) | (16..=31, 48..=63) => [0x4c, 0x50, 0x5e],
            _ => return image::Rgba([0, 0, 0, 0]),
        };
        let n = ((x * 7 + y * 13) % 4) as u8;
        image::Rgba([base[0] - n, base[1] - n, base[2] - n, 255])
    })
}

/// One box of the player model: `from`/`size` in the part's pixels, `uv` its corner in the 64×64 skin.
#[allow(clippy::too_many_arguments)]
fn skin_box(s: &mut Scene, m: &Mat, tex: usize, scale: f32, from: V3, size: V3, grow: f32, uv: (f32, f32), opaque: bool) {
    let [w, h, d] = size;
    let (u, v) = uv;
    let [x0, y0, z0] = [from[0] - grow, from[1] - grow, from[2] - grow];
    let [x1, y1, z1] = [from[0] + w + grow, from[1] + h + grow, from[2] + d + grow];
    // (corners, normal, uv rect) per face, corners clockwise from the rect's top left
    let faces: [([V3; 4], V3, [f32; 4]); 6] = [
        ([[x0, y0, z0], [x1, y0, z0], [x1, y1, z0], [x0, y1, z0]], [0., 0., -1.], [u + d, v + d, u + d + w, v + d + h]),
        ([[x1, y0, z1], [x0, y0, z1], [x0, y1, z1], [x1, y1, z1]], [0., 0., 1.], [u + 2. * d + w, v + d, u + 2. * d + 2. * w, v + d + h]),
        ([[x0, y0, z1], [x0, y0, z0], [x0, y1, z0], [x0, y1, z1]], [-1., 0., 0.], [u, v + d, u + d, v + d + h]),
        ([[x1, y0, z0], [x1, y0, z1], [x1, y1, z1], [x1, y1, z0]], [1., 0., 0.], [u + d + w, v + d, u + 2. * d + w, v + d + h]),
        ([[x0, y0, z1], [x1, y0, z1], [x1, y0, z0], [x0, y0, z0]], [0., -1., 0.], [u + d, v, u + d + w, v + d]),
        ([[x0, y1, z0], [x1, y1, z0], [x1, y1, z1], [x0, y1, z1]], [0., 1., 0.], [u + d + w, v, u + 2. * d + w, v + d]),
    ];
    for (p, n, r) in faces {
        let r = [r[0] * scale, r[1] * scale, r[2] * scale, r[3] * scale];
        // an outer layer with nothing painted on this side draws nothing: skip it
        if !opaque && !painted(s.textures[tex], r) {
            continue;
        }
        s.quads.push(Quad {
            p: p.map(|c| m.point(c)),
            n: m.dir(n),
            kind: Kind::Tex { tex, uv: [[r[0], r[1]], [r[2], r[1]], [r[2], r[3]], [r[0], r[3]]], rect: r, opaque },
        });
    }
}

/// Whether any pixel of `rect` (x0, y0, x1, y1) in `img` would be drawn on an outer layer.
fn painted(img: &RgbaImage, rect: [f32; 4]) -> bool {
    let (x0, y0) = (rect[0].max(0.0) as u32, rect[1].max(0.0) as u32);
    let (x1, y1) = ((rect[2] as u32).min(img.width()), (rect[3] as u32).min(img.height()));
    (y0..y1).any(|y| (x0..x1).any(|x| img.get_pixel(x, y)[3] >= 128))
}

/// How the player stands this moment.
pub struct Pose {
    /// Seconds, for the idle sway of the arms.
    pub time: f64,
    /// Head turn (radians) and nod.
    pub head_yaw: f32,
    pub head_pitch: f32,
}

/// The player model wearing `skin` (64×64 layout) in `pose`.
pub fn player<'a>(s: &mut Scene<'a>, skin: &'a RgbaImage, slim: bool, pose: &Pose) -> Mat {
    let tex = s.textures.len();
    s.textures.push(skin);
    let k = skin.width() as f32 / 64.0;
    let head = Mat::zyx(pose.head_pitch, pose.head_yaw, 0.0);
    skin_box(s, &head, tex, k, [-4., -8., -4.], [8., 8., 8.], 0.0, (0., 0.), true);
    skin_box(s, &head, tex, k, [-4., -8., -4.], [8., 8., 8.], 0.5, (32., 0.), false);
    let body = Mat::ID;
    skin_box(s, &body, tex, k, [-4., 0., -2.], [8., 12., 4.], 0.0, (16., 16.), true);
    skin_box(s, &body, tex, k, [-4., 0., -2.], [8., 12., 4.], 0.25, (16., 32.), false);
    // Minecraft's idle arm sway (AnimationUtils.bobArms), in game ticks.
    let age = (pose.time * 20.0) as f32;
    let sway_z = (age * 0.09).cos() * 0.05 + 0.05;
    let sway_x = (age * 0.067).sin() * 0.05;
    let aw = if slim { 3. } else { 4. };
    let right = Mat::translate([-5., if slim { 2.5 } else { 2. }, 0.]).mul(&Mat::zyx(sway_x, 0., sway_z));
    let left = Mat::translate([5., if slim { 2.5 } else { 2. }, 0.]).mul(&Mat::zyx(-sway_x, 0., -sway_z));
    skin_box(s, &right, tex, k, [-aw + 1., -2., -2.], [aw, 12., 4.], 0.0, (40., 16.), true);
    skin_box(s, &right, tex, k, [-aw + 1., -2., -2.], [aw, 12., 4.], 0.25, (40., 32.), false);
    skin_box(s, &left, tex, k, [-1., -2., -2.], [aw, 12., 4.], 0.0, (32., 48.), true);
    skin_box(s, &left, tex, k, [-1., -2., -2.], [aw, 12., 4.], 0.25, (48., 48.), false);
    let rleg = Mat::translate([-1.9, 12., 0.]);
    let lleg = Mat::translate([1.9, 12., 0.]);
    skin_box(s, &rleg, tex, k, [-2., 0., -2.], [4., 12., 4.], 0.0, (0., 16.), true);
    skin_box(s, &rleg, tex, k, [-2., 0., -2.], [4., 12., 4.], 0.25, (0., 32.), false);
    skin_box(s, &lleg, tex, k, [-2., 0., -2.], [4., 12., 4.], 0.0, (16., 48.), true);
    skin_box(s, &lleg, tex, k, [-2., 0., -2.], [4., 12., 4.], 0.25, (0., 48.), false);
    head
}

/// A cape texture frame (22×17 of the 64×32 layout, at any scale) hanging off the back.
pub fn cape<'a>(s: &mut Scene<'a>, tex: &'a RgbaImage, time: f64) {
    let i = s.textures.len();
    s.textures.push(tex);
    let k = tex.width() as f32 / 22.0;
    let swing = 6.0f32.to_radians() + ((time * 1.3).sin() as f32) * 0.03;
    let m = Mat::translate([0., 0., 2.]).mul(&Mat::rx(swing)).mul(&Mat::ry(std::f32::consts::PI));
    skin_box(s, &m, i, k, [-5., 0., -1.], [10., 16., 1.], 0.0, (0., 0.), true);
}

// ---------- cosmetics ----------

/// A voxel model's visible faces in its own pixels: (corners, direction, palette index).
type Mesh = Vec<([V3; 4], usize, usize)>;

const DIRS: [[i32; 3]; 6] = [[-1, 0, 0], [1, 0, 0], [0, -1, 0], [0, 1, 0], [0, 0, -1], [0, 0, 1]];

fn mesh(v: &Voxels) -> Mesh {
    let mut out = Vec::new();
    let s = v.size;
    for y in 0..v.n[1] as i32 {
        for z in 0..v.n[2] as i32 {
            for x in 0..v.n[0] as i32 {
                let c = v.at(x, y, z);
                if c == 0 {
                    continue;
                }
                let [cx, cy, cz] = [v.origin[0] + x as f32 * s, v.origin[1] + y as f32 * s, v.origin[2] + z as f32 * s];
                for (d, dir) in DIRS.iter().enumerate() {
                    if v.at(x + dir[0], y + dir[1], z + dir[2]) != 0 {
                        continue;
                    }
                    let (a, b) = (cx, cx + s);
                    let (e, f) = (cy, cy + s);
                    let (g, h) = (cz, cz + s);
                    let p = match d {
                        0 => [[a, e, g], [a, e, h], [a, f, h], [a, f, g]],
                        1 => [[b, e, g], [b, e, h], [b, f, h], [b, f, g]],
                        2 => [[a, e, g], [b, e, g], [b, e, h], [a, e, h]],
                        3 => [[a, f, g], [b, f, g], [b, f, h], [a, f, h]],
                        4 => [[a, e, g], [b, e, g], [b, f, g], [a, f, g]],
                        _ => [[a, e, h], [b, e, h], [b, f, h], [a, f, h]],
                    };
                    out.push((p, d, c as usize - 1));
                }
            }
        }
    }
    out
}

fn meshes() -> &'static Vec<Mesh> {
    static M: OnceLock<Vec<Mesh>> = OnceLock::new();
    M.get_or_init(|| data::data().models.iter().map(mesh).collect())
}

fn shade(argb: u32, k: f32) -> [u8; 3] {
    let c = |s: u32| (((argb >> s) & 0xff) as f32 * k).round().min(255.0) as u8;
    [c(16), c(8), c(0)]
}

/// Cosmetic `index` (not a cape) at `time` seconds, in `color`; `head` is the head's turn.
pub fn cosmetic(s: &mut Scene, d: &Data, index: usize, color: u32, time: f64, head: &Mat) {
    let c = &d.cosmetics[index];
    if c.frames.is_empty() {
        return;
    }
    let frame = &c.frames[((time * data::FPS) as usize) % c.frames.len()];
    let meshes = meshes();
    for draw in frame {
        let m = &draw.m;
        // The recorded pose, from blocks to pixels: p' = R p + 16 t (the model's points are already pixels / 16 there).
        let mut pose = Mat { r: [[m[0], m[3], m[6]], [m[1], m[4], m[7]], [m[2], m[5], m[8]]], t: [m[9] * 16., m[10] * 16., m[11] * 16.] };
        if draw.head {
            pose = head.mul(&pose);
        }
        // The worn color replaces the cosmetic's own default (other fixed tints stay as drawn).
        let tint = if draw.tint == c.default_color { color } else { draw.tint };
        let model = &d.models[draw.model];
        for (p, dir, paint) in &meshes[draw.model] {
            let pt = &model.palette[*paint];
            if (pt.argb >> 24) < 0x40 && !pt.tinted {
                continue;
            }
            let rgb = if pt.tinted { shade(tint, pt.shade) } else { shade(pt.argb, 1.0) };
            let n = DIRS[*dir];
            s.quads.push(Quad { p: p.map(|c| pose.point(c)), n: pose.dir([n[0] as f32, n[1] as f32, n[2] as f32]), kind: Kind::Color { rgb, glow: pt.glow } });
        }
    }
}

// ---------- drawing ----------

impl Camera {
    fn view(&self, p: V3) -> V3 {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        let x = p[0] * cy + p[2] * sy;
        let z = -p[0] * sy + p[2] * cy;
        let y = p[1] * cp - z * sp;
        let z = p[1] * sp + z * cp;
        [x, y, z]
    }
    fn project(&self, v: V3, ss: f32) -> V3 {
        // a gentle perspective: the camera stands 140 pixels in front
        let f = 140.0 / (140.0 + v[2]).max(20.0);
        [(self.cx + v[0] * f * self.scale) * ss, (self.cy + v[1] * f * self.scale) * ss, v[2]]
    }
}

/// The scene's extent on screen at scale 1 around (0, 0): min x, min y, max x, max y.
pub fn bounds(s: &Scene, yaw: f32, pitch: f32) -> [f32; 4] {
    let cam = Camera { yaw, pitch, scale: 1.0, cx: 0.0, cy: 0.0 };
    let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for q in &s.quads {
        for p in q.p {
            let v = cam.project(cam.view(p), 1.0);
            b = [b[0].min(v[0]), b[1].min(v[1]), b[2].max(v[0]), b[3].max(v[1])];
        }
    }
    b
}

/// The 2× buffers, kept between frames; `dirty` is the part drawn last time (cleared after use).
struct Buffers {
    w: usize,
    h: usize,
    color: Vec<u32>,
    depth: Vec<f32>,
}

thread_local! {
    static BUF: std::cell::RefCell<Buffers> = const { std::cell::RefCell::new(Buffers { w: 0, h: 0, color: Vec::new(), depth: Vec::new() }) };
}

/// Draws the scene: `w`×`h` premultiplied RGBA, with a soft shadow at `shadow` (output pixels, radius x and y) if given.
pub fn draw(s: &Scene, cam: &Camera, w: u32, h: u32, shadow: Option<(f32, f32, f32, f32)>) -> Vec<u8> {
    let mut out = vec![0u8; w as usize * h as usize * 4];
    draw_into(s, cam, w, h, shadow, &mut out);
    out
}

/// A triangle ready to fill: where it lands in the buffer, and its look.
struct Tri<'a> {
    t: [V3; 3],
    fill: Fill<'a>,
}

enum Fill<'a> {
    Color(u32),
    Tex { raw: &'a [u8], iw: u32, ih: u32, uv: [[f32; 2]; 3], rect: [f32; 4], opaque: bool, bright: f32 },
}

/// Drawn at twice the size and averaged down.
const SS: usize = 2;

/// As `draw`, into `out` (`w`×`h`×4 bytes, all zero). Big pictures are shared between a few threads, in rows.
pub fn draw_into(s: &Scene, cam: &Camera, w: u32, h: u32, shadow: Option<(f32, f32, f32, f32)>, out: &mut [u8]) {
    let (w, h) = (w as usize, h as usize);
    let (bw, bh) = (w * SS, h * SS);
    let light = norm([-0.35, -0.75, -0.55]);
    let mut tris: Vec<Tri> = Vec::with_capacity(s.quads.len());
    // the rows drawn, in buffer pixels
    let (mut top, mut bottom) = (f32::MAX, 0.0f32);
    for q in &s.quads {
        let v = q.p.map(|p| cam.view(p));
        let mut n = norm(cam.view(q.n));
        // only the faces turned toward the camera (which stands 140 pixels in front, at z = -140)
        let g = cross(sub(v[1], v[0]), sub(v[3], v[0]));
        let g = if dot(g, n) < 0.0 { [-g[0], -g[1], -g[2]] } else { g };
        let eye = [-v[0][0], -v[0][1], -140.0 - v[0][2]];
        if dot(g, g) > 1e-6 && dot(g, eye) <= 0.0 {
            continue;
        }
        // light the side that faces the camera
        if n[2] > 0.0 {
            n = [-n[0], -n[1], -n[2]];
        }
        let bright = (0.5 + 0.6 * dot(n, light).max(0.0)).min(1.0);
        let pr = v.map(|p| cam.project(p, SS as f32));
        for p in &pr {
            top = top.min(p[1]);
            bottom = bottom.max(p[1]);
        }
        for (a, b, c) in [(0, 1, 2), (0, 2, 3)] {
            let fill = match &q.kind {
                Kind::Color { rgb, glow } => {
                    let k = if *glow { 1.0 } else { bright };
                    Fill::Color(pack([rgb[0] as f32 * k, rgb[1] as f32 * k, rgb[2] as f32 * k]))
                }
                Kind::Tex { tex, uv, rect, opaque } => {
                    let img = s.textures[*tex];
                    Fill::Tex { raw: img.as_raw(), iw: img.width(), ih: img.height(), uv: [uv[a], uv[b], uv[c]], rect: *rect, opaque: *opaque, bright }
                }
            };
            tris.push(Tri { t: [pr[a], pr[b], pr[c]], fill });
        }
    }
    if top < bottom {
        let y0 = (top.max(0.0) as usize / SS).min(h);
        let y1 = ((bottom.ceil().max(0.0) as usize).div_ceil(SS)).min(h);
        if y0 < y1 {
            let rows = y1 - y0;
            let threads = if rows * w < 60_000 { 1 } else { std::thread::available_parallelism().map_or(1, |n| n.get() / 2).clamp(1, 4) };
            BUF.with(|b| {
                let mut b = b.borrow_mut();
                if b.w != bw || b.h != bh {
                    *b = Buffers { w: bw, h: bh, color: vec![0; bw * bh], depth: vec![f32::MAX; bw * bh] };
                }
                let Buffers { color, depth, .. } = &mut *b;
                let each = rows.div_ceil(threads);
                let bands = out[y0 * w * 4..y1 * w * 4]
                    .chunks_mut(each * w * 4)
                    .zip(color[y0 * SS * bw..y1 * SS * bw].chunks_mut(each * SS * bw))
                    .zip(depth[y0 * SS * bw..y1 * SS * bw].chunks_mut(each * SS * bw))
                    .enumerate();
                let tris = &tris;
                std::thread::scope(|scope| {
                    for (k, ((out, color), depth)) in bands {
                        let first = (y0 + k * each) * SS;
                        if k + 1 == rows.div_ceil(each) {
                            band(tris, color, depth, out, bw, first);
                        } else {
                            scope.spawn(move || band(tris, color, depth, out, bw, first));
                        }
                    }
                });
            });
        }
    }
    // the shadow, under what's drawn
    if let Some((sx, sy, rx, ry)) = shadow {
        let x0 = (sx - rx).floor().max(0.0) as usize;
        let x1 = ((sx + rx).ceil().max(0.0) as usize).min(w);
        let y0 = (sy - ry).floor().max(0.0) as usize;
        let y1 = ((sy + ry).ceil().max(0.0) as usize).min(h);
        for y in y0..y1 {
            let dy = (y as f32 - sy) / ry;
            for x in x0..x1 {
                let dx = (x as f32 - sx) / rx;
                let d = dx * dx + dy * dy;
                if d < 1.0 {
                    let sa = (1.0 - d).powf(1.6) * 0.38 * 255.0;
                    let a = &mut out[(y * w + x) * 4 + 3];
                    let keep = 255 - *a as u32;
                    *a = (*a as u32 + (sa * keep as f32 / 255.0) as u32).min(255) as u8;
                }
            }
        }
    }
}

/// One band of rows: fills every triangle's part of it, averages it down into `out`, and leaves the
/// buffers clean for the next frame. `first` is the band's first buffer row.
fn band(tris: &[Tri], color: &mut [u32], depth: &mut [f32], out: &mut [u8], bw: usize, first: usize) {
    let bh = color.len() / bw;
    let w = bw / SS;
    // the area drawn, in the band's buffer pixels: x0, y0, x1, y1 (exclusive)
    let mut area = [bw, bh, 0, 0];
    for tri in tris {
        let drawn = match &tri.fill {
            Fill::Color(col) => raster(color, depth, bw, bh, first, tri.t, |_, _, _| Some(*col)),
            Fill::Tex { raw, iw, ih, uv: [ua, ub, uc], rect, opaque, bright } => {
                let (rx1, ry1) = (rect[2] - 0.01, rect[3] - 0.01);
                raster(color, depth, bw, bh, first, tri.t, |l0, l1, l2| {
                    let u = ua[0] * l0 + ub[0] * l1 + uc[0] * l2;
                    let vv = ua[1] * l0 + ub[1] * l1 + uc[1] * l2;
                    let px = (u.clamp(rect[0], rx1) as u32).min(iw - 1);
                    let py = (vv.clamp(rect[1], ry1) as u32).min(ih - 1);
                    let i = (py * iw + px) as usize * 4;
                    let p = &raw[i..i + 4];
                    if !opaque && p[3] < 128 {
                        return None;
                    }
                    Some(pack([p[0] as f32 * bright, p[1] as f32 * bright, p[2] as f32 * bright]))
                })
            }
        };
        if let Some(r) = drawn {
            area = [area[0].min(r[0]), area[1].min(r[1]), area[2].max(r[2]), area[3].max(r[3])];
        }
    }
    if area[0] >= area[2] {
        return;
    }
    // down to the picture's size, averaging each 2×2 (premultiplied), just where something was drawn
    let (ox0, oy0, ox1, oy1) = (area[0] / SS, area[1] / SS, area[2].div_ceil(SS).min(w), area[3].div_ceil(SS).min(bh / SS));
    for y in oy0..oy1 {
        for x in ox0..ox1 {
            let mut acc = [0u32; 4];
            for j in 0..SS {
                let row = (y * SS + j) * bw + x * SS;
                for c in &color[row..row + SS] {
                    let c = *c;
                    if c != 0 {
                        acc[0] += c & 0xff;
                        acc[1] += (c >> 8) & 0xff;
                        acc[2] += (c >> 16) & 0xff;
                        acc[3] += 255;
                    }
                }
            }
            let n = (SS * SS) as u32;
            out[(y * w + x) * 4..][..4].copy_from_slice(&[(acc[0] / n) as u8, (acc[1] / n) as u8, (acc[2] / n) as u8, (acc[3] / n) as u8]);
        }
    }
    for y in oy0 * SS..(oy1 * SS).min(bh) {
        let row = y * bw;
        color[row + ox0 * SS..row + (ox1 * SS).min(bw)].fill(0);
        depth[row + ox0 * SS..row + (ox1 * SS).min(bw)].fill(f32::MAX);
    }
}

fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn pack(c: [f32; 3]) -> u32 {
    // never 0 (0 is "nothing here"): opaque black is drawn as 1
    let v = (c[0].clamp(0.0, 255.0) as u32) | ((c[1].clamp(0.0, 255.0) as u32) << 8) | ((c[2].clamp(0.0, 255.0) as u32) << 16);
    v.max(1)
}

/// Fills the part of a triangle that falls in this band (`h` rows from buffer row `first`), row by row, with a
/// depth test; returns the rows and columns touched, counted from the band's top.
fn raster(color: &mut [u32], depth: &mut [f32], w: usize, h: usize, first: usize, t: [V3; 3], shade: impl Fn(f32, f32, f32) -> Option<u32>) -> Option<[usize; 4]> {
    let [a, b, c] = t;
    let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    if area.abs() < 1e-4 {
        return None;
    }
    let inv = 1.0 / area;
    let y0 = (a[1].min(b[1]).min(c[1]).floor().max(0.0) as usize).max(first);
    let y1 = (a[1].max(b[1]).max(c[1]).ceil().max(0.0) as usize).min(first + h);
    let bx0 = a[0].min(b[0]).min(c[0]).floor().max(0.0);
    let bx1 = a[0].max(b[0]).max(c[0]).ceil().min(w as f32);
    if bx0 >= bx1 || y0 >= y1 {
        return None;
    }
    // each weight is linear: w = ka * px + kb * py + kc
    let e = |p: V3, q: V3| {
        let (ka, kb) = (-(q[1] - p[1]) * inv, (q[0] - p[0]) * inv);
        (ka, kb, -(ka * p[0] + kb * p[1]))
    };
    let e0 = e(b, c);
    let e1 = e(c, a);
    let (mut sx0, mut sx1) = (usize::MAX, 0usize);
    for y in y0..y1 {
        let py = y as f32 + 0.5;
        // where on this row all three weights are >= 0
        let (mut lo, mut hi) = (bx0, bx1);
        let mut empty = false;
        let mut clip = |ka: f32, k: f32| {
            // ka * px + k >= -eps
            if ka.abs() < 1e-9 {
                if k < -1e-5 {
                    empty = true;
                }
            } else {
                let x = (-1e-5 - k) / ka;
                if ka > 0.0 {
                    lo = lo.max(x);
                } else {
                    hi = hi.min(x);
                }
            }
        };
        let (k0, k1) = (e0.1 * py + e0.2, e1.1 * py + e1.2);
        clip(e0.0, k0);
        clip(e1.0, k1);
        // w2 = 1 - w0 - w1
        clip(-e0.0 - e1.0, 1.0 - k0 - k1);
        if empty || lo > hi {
            continue;
        }
        let xs = ((lo - 0.5).ceil().max(0.0) as usize).saturating_sub(1);
        let xe = ((hi - 0.5).floor() as isize + 2).clamp(0, w as isize) as usize;
        let row = (y - first) * w;
        for x in xs..xe {
            let px = x as f32 + 0.5;
            let w0 = e0.0 * px + k0;
            let w1 = e1.0 * px + k1;
            let w2 = 1.0 - w0 - w1;
            if w0 < -1e-5 || w1 < -1e-5 || w2 < -1e-5 {
                continue;
            }
            let z = a[2] * w0 + b[2] * w1 + c[2] * w2;
            let i = row + x;
            if z >= depth[i] {
                continue;
            }
            if let Some(col) = shade(w0, w1, w2) {
                depth[i] = z;
                color[i] = col;
                sx0 = sx0.min(x);
                sx1 = sx1.max(x + 1);
            }
        }
    }
    (sx0 < sx1).then_some([sx0, y0 - first, sx1, y1 - first])
}
