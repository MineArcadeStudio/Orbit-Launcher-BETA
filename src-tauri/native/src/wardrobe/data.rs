//! Orbit Client's cosmetics as data (`assets/cosmetics.ocm`, made by Orbit Client's
//! `gradlew exportCosmetics -Pmodels=<file>`): every voxel model once, and for each cosmetic the models
//! it draws and where, frame by frame (30 a second, looping), recorded from the mod's own renderers.
//! Capes are their texture frames. Deflated, big-endian.

use std::collections::HashMap;
use std::io::Read;
use std::sync::OnceLock;

/// Frames a second the animations were recorded at.
pub const FPS: f64 = 30.0;

/// Where cosmetics go, in Orbit Client's order (`CosmeticSlot`).
pub const SLOTS: [(&str, &str); 7] =
    [("CAPE", "Capes"), ("HAT", "Hats"), ("FACE", "Face"), ("BACK", "Back"), ("WINGS", "Wings"), ("AURA", "Auras"), ("PET", "Pets")];

pub struct Paint {
    pub argb: u32,
    /// Takes the worn color, darkened by `shade`.
    pub tinted: bool,
    pub shade: f32,
    /// Drawn at full brightness.
    pub glow: bool,
}

/// One voxel model, in model pixels: voxel (x, y, z) spans `origin + (x, y, z) * size` to one `size` more.
pub struct Voxels {
    pub n: [usize; 3],
    pub size: f32,
    pub origin: [f32; 3],
    pub palette: Vec<Paint>,
    /// Palette index + 1 per voxel (0 empty), y-major, then z, then x.
    pub grid: Vec<u8>,
}

impl Voxels {
    pub fn at(&self, x: i32, y: i32, z: i32) -> u8 {
        let [nx, ny, nz] = self.n;
        if x < 0 || y < 0 || z < 0 || x as usize >= nx || y as usize >= ny || z as usize >= nz {
            return 0;
        }
        self.grid[(y as usize * nz + z as usize) * nx + x as usize]
    }
}

/// One model drawn in one frame: `m` (3×4, column-major, blocks) places the model's pixels / 16.
pub struct Draw {
    pub model: usize,
    /// Moves with the head (else with the body).
    pub head: bool,
    pub tint: u32,
    pub m: [f32; 12],
}

pub struct Cosmetic {
    pub id: String,
    pub name: String,
    pub slot: usize,
    pub default_color: u32,
    pub colorable: bool,
    /// Limited edition from the advent calendar (its December day), else 0.
    pub advent_day: u8,
    pub cape_frames: u8,
    pub frames: Vec<Vec<Draw>>,
}

pub struct Data {
    pub models: Vec<Voxels>,
    pub cosmetics: Vec<Cosmetic>,
    /// Cape texture frames ("<id>_<n>") as PNG: the cape's 22×17 corner of the 64×32 layout, at 4×.
    pub capes: HashMap<String, Vec<u8>>,
}

static RAW: &[u8] = include_bytes!("../../assets/cosmetics.ocm");

/// The cosmetics, read once.
pub fn data() -> &'static Data {
    static DATA: OnceLock<Data> = OnceLock::new();
    DATA.get_or_init(|| read(RAW).unwrap_or_else(|e| {
        log::warn!("cosmetics data: {e}");
        Data { models: Vec::new(), cosmetics: Vec::new(), capes: HashMap::new() }
    }))
}

struct R<'a> {
    b: &'a [u8],
    at: usize,
}

impl R<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], String> {
        let s = self.b.get(self.at..self.at + n).ok_or("cut short")?;
        self.at += n;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn f32(&mut self) -> Result<f32, String> {
        Ok(f32::from_bits(self.u32()?))
    }
    fn str(&mut self) -> Result<String, String> {
        let n = self.u16()? as usize;
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
}

fn read(raw: &[u8]) -> Result<Data, String> {
    let mut bytes = Vec::new();
    flate2::read::ZlibDecoder::new(raw).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    let mut r = R { b: &bytes, at: 0 };
    if r.take(4)? != b"OCM1" {
        return Err("not a cosmetics file".into());
    }
    let mut models = Vec::new();
    for _ in 0..r.u16()? {
        let n = [r.u16()? as usize, r.u16()? as usize, r.u16()? as usize];
        let size = r.f32()?;
        let origin = [r.f32()?, r.f32()?, r.f32()?];
        let mut palette = Vec::new();
        for _ in 0..r.u8()? {
            palette.push(Paint { argb: r.u32()?, tinted: r.u8()? != 0, shade: r.f32()?, glow: r.u8()? != 0 });
        }
        let grid = r.take(n[0] * n[1] * n[2])?.to_vec();
        models.push(Voxels { n, size, origin, palette, grid });
    }
    let mut cosmetics = Vec::new();
    for _ in 0..r.u16()? {
        let id = r.str()?;
        let name = r.str()?;
        let slot = r.u8()? as usize;
        let default_color = r.u32()?;
        let colorable = r.u8()? != 0;
        let advent_day = r.u8()?;
        let cape_frames = r.u8()?;
        let mut frames = Vec::new();
        for _ in 0..r.u16()? {
            let mut draws = Vec::new();
            for _ in 0..r.u16()? {
                let model = r.u16()? as usize;
                let head = r.u8()? != 0;
                let tint = r.u32()?;
                let mut m = [0f32; 12];
                for v in &mut m {
                    *v = r.f32()?;
                }
                draws.push(Draw { model, head, tint, m });
            }
            frames.push(draws);
        }
        cosmetics.push(Cosmetic { id, name, slot, default_color, colorable, advent_day, cape_frames, frames });
    }
    let mut capes = HashMap::new();
    for _ in 0..r.u16()? {
        let name = r.str()?;
        let n = r.u32()? as usize;
        capes.insert(name, r.take(n)?.to_vec());
    }
    Ok(Data { models, cosmetics, capes })
}
