//! Linux: web views can't be laid into this window there, so files open from their folder instead.

use std::path::Path;

use crate::AppWindow;

#[allow(dead_code)]
pub enum Said {
    Ready,
    Open(u64),
    Dirty(u64, bool),
    Save { file: u64, version: u64, text: String },
}

#[allow(dead_code)]
pub struct Doc<'a> {
    pub id: u64,
    pub name: &'a str,
    pub text: &'a str,
    pub read_only: bool,
    pub at_end: bool,
}

pub fn open(_: &AppWindow, _: &Path, _: Doc, _: fn(&AppWindow, Said)) -> Result<(), String> {
    Err("Orbit's file editor isn't on Linux yet.".into())
}
pub fn save() {}
pub fn focus() {}
pub fn saved(_: u64, _: u64) {}
pub fn refresh(_: u64, _: &str) {}
pub fn close() {}
pub fn place(_: f32, _: f32, _: f32, _: f32) {}
pub fn clicked_beside() {}
#[cfg(debug_assertions)]
pub fn test_script(_: &str) {}
