//! The files of a hosted server, for the launcher's file explorer and editor. Paths are relative to the server's folder,
//! with forward slashes ("plugins/Essentials/config.yml", "" for the folder itself), and never lead out of it.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::core::path_security::{canonical_path_is_within, is_safe_archive_path, is_safe_filename};
use crate::error::{LauncherError, Result};

/// Orbit's own notes about the server: its page changes them, and a slip here would lose the server.
const OURS: [&str; 3] = ["orbit-server.json", "orbit-told.json", crate::core::server_worlds::FILE];
/// Bigger ones are slow to edit, and never settings.
const EDIT_MOST: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub folder: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// How a text file was written, so saving it changes nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf8Bom,
    /// Older Minecraft writes server.properties this way.
    Latin1,
}

/// Tells whether a file changed since it was read.
pub type Stamp = (u64, Option<SystemTime>);

#[derive(Debug, Clone)]
pub struct Text {
    pub text: String,
    pub encoding: Encoding,
    pub stamp: Stamp,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Saved {
    Yes(Stamp),
    /// Something else wrote the file since it was opened; nothing was saved.
    Changed,
}

fn no_such() -> LauncherError {
    LauncherError::msg("That isn't there any more.")
}

/// Where a relative path is. Fails for one that leads out of the server's folder, through a link too.
pub fn resolve(root: &Path, rel: &str) -> Result<PathBuf> {
    if rel.is_empty() {
        return Ok(root.to_path_buf());
    }
    if !is_safe_archive_path(rel) || (!rel.contains('/') && OURS.iter().any(|o| rel.eq_ignore_ascii_case(o))) {
        return Err(LauncherError::msg("That file can't be opened here."));
    }
    let path = root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
    // the nearest folder that exists says where it really is
    let there = path.ancestors().find(|p| p.exists()).unwrap_or(root);
    if !canonical_path_is_within(root, there) {
        return Err(LauncherError::msg("That leads out of the server's folder."));
    }
    Ok(path)
}

pub fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() { name.to_string() } else { format!("{folder}/{name}") }
}

/// The folder a path is in.
pub fn parent(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |(p, _)| p)
}

/// What's in a folder: folders first, then by name.
pub fn list(root: &Path, rel: &str) -> Result<Vec<Entry>> {
    let dir = resolve(root, rel)?;
    let mut all: Vec<Entry> = std::fs::read_dir(dir)
        .map_err(|_| no_such())?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            // a link counts as what it points to; one that leads out is refused when opened
            let meta = std::fs::metadata(e.path()).ok()?;
            Some(Entry { folder: meta.is_dir(), size: meta.len(), modified: meta.modified().ok(), name })
        })
        .filter(|e| !rel.is_empty() || !OURS.contains(&e.name.as_str()))
        .collect();
    all.sort_by(|a, b| b.folder.cmp(&a.folder).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(all)
}

/// Its text again if it changed since `seen`.
pub fn news(root: &Path, rel: &str, seen: Stamp) -> Result<Option<Text>> {
    if stamp(&resolve(root, rel)?)? == seen {
        return Ok(None);
    }
    read(root, rel).map(Some)
}

fn stamp(path: &Path) -> Result<Stamp> {
    let meta = std::fs::metadata(path).map_err(|_| no_such())?;
    Ok((meta.len(), meta.modified().ok()))
}

/// A text file's text. Says so when it isn't one.
pub fn read(root: &Path, rel: &str) -> Result<Text> {
    let path = resolve(root, rel)?;
    let stamp = stamp(&path)?;
    if path.is_dir() {
        return Err(LauncherError::msg("That's a folder."));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&path)?.take(EDIT_MOST + 1).read_to_end(&mut bytes)?;
    if bytes.contains(&0) {
        return Err(LauncherError::msg("This isn't a text file."));
    }
    if bytes.len() as u64 > EDIT_MOST {
        return Err(LauncherError::msg("This file is too big to edit here."));
    }
    let (encoding, text) = match bytes.strip_prefix(b"\xEF\xBB\xBF") {
        Some(rest) if std::str::from_utf8(rest).is_ok() => (Encoding::Utf8Bom, String::from_utf8_lossy(rest).into_owned()),
        _ => match String::from_utf8(bytes) {
            Ok(text) => (Encoding::Utf8, text),
            Err(e) => (Encoding::Latin1, e.into_bytes().into_iter().map(char::from).collect()),
        },
    };
    Ok(Text { text, encoding, stamp })
}

/// Saves a text file, the way it was written before. `seen`: its stamp when it was opened, or None to save regardless.
pub fn write(root: &Path, rel: &str, text: &str, encoding: Encoding, seen: Option<Stamp>) -> Result<Saved> {
    let path = resolve(root, rel)?;
    if rel.is_empty() || path.is_dir() {
        return Err(LauncherError::msg("That's a folder."));
    }
    // a deleted file counts as changed, too
    if seen.is_some_and(|seen| stamp(&path).ok() != Some(seen)) {
        return Ok(Saved::Changed);
    }
    let bytes = match encoding {
        Encoding::Utf8Bom => [b"\xEF\xBB\xBF", text.as_bytes()].concat(),
        // a character it has no room for: the whole file becomes UTF-8
        Encoding::Latin1 => text.chars().map(|c| u8::try_from(c).ok()).collect::<Option<Vec<u8>>>().unwrap_or_else(|| text.as_bytes().to_vec()),
        Encoding::Utf8 => text.as_bytes().to_vec(),
    };
    // beside it first, so a full disk or a crash never leaves half a file
    let mut part = path.clone().into_os_string();
    part.push(".orbit-part");
    let part = PathBuf::from(part);
    let swapped = std::fs::write(&part, &bytes).and_then(|_| std::fs::rename(&part, &path));
    if swapped.is_err() {
        let _ = std::fs::remove_file(&part);
        // the server may hold it open, which allows writing but not swapping
        std::fs::write(&path, &bytes).map_err(|e| LauncherError::msg(format!("Couldn't save it: {e}")))?;
    }
    Ok(Saved::Yes(stamp(&path)?))
}

/// One name, not a path, and one Windows takes too: a server's folder may move between PCs.
fn check_name(name: &str) -> Result<()> {
    let stem = name.split('.').next().unwrap_or("").to_lowercase();
    let kept = ["con", "prn", "aux", "nul"].contains(&stem.as_str()) || (stem.len() == 4 && (stem.starts_with("com") || stem.starts_with("lpt")) && stem.ends_with(|c: char| c.is_ascii_digit()));
    if !is_safe_filename(name) || name.contains(['<', '>', '"', '|', '?', '*']) || name.ends_with(['.', ' ']) || name.starts_with(' ') || kept || name.len() > 200 {
        return Err(LauncherError::msg("That name can't be used for a file."));
    }
    Ok(())
}

fn free(root: &Path, rel: &str, name: &str) -> Result<PathBuf> {
    let path = resolve(root, rel)?;
    if path.exists() {
        return Err(LauncherError::msg(format!("There's already something called {name} here.")));
    }
    Ok(path)
}

/// Makes an empty file or a folder. Returns its path.
pub fn make(root: &Path, folder: &str, name: &str, is_folder: bool) -> Result<String> {
    check_name(name)?;
    let rel = join(folder, name);
    let path = free(root, &rel, name)?;
    if is_folder {
        std::fs::create_dir(path)?;
    } else {
        std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    }
    Ok(rel)
}

/// Renames in place. Returns the new path.
pub fn rename(root: &Path, rel: &str, name: &str) -> Result<String> {
    check_name(name)?;
    let from = resolve(root, rel)?;
    if rel.is_empty() || !from.exists() {
        return Err(no_such());
    }
    let to_rel = join(parent(rel), name);
    // only its capitals change: Windows says that name is taken, by itself
    let to = if to_rel.to_lowercase() == rel.to_lowercase() { resolve(root, &to_rel)? } else { free(root, &to_rel, name)? };
    std::fs::rename(from, to).map_err(|e| match e.kind() {
        std::io::ErrorKind::PermissionDenied => LauncherError::msg("Another program is using it. If the server is running, stop it first."),
        _ => e.into(),
    })?;
    Ok(to_rel)
}

/// Copies files and folders from elsewhere on this PC in. What's already here stays as it is. Returns (copied, left out).
pub fn bring_in(root: &Path, folder: &str, from: &[PathBuf]) -> Result<(usize, Vec<String>)> {
    let dir = resolve(root, folder)?;
    let (mut done, mut left) = (0, vec![]);
    for source in from {
        let name = source.file_name().unwrap_or_default().to_string_lossy().into_owned();
        // a folder copied into itself would never end
        let inside = source.is_dir() && canonical_path_is_within(source, &dir);
        if inside || check_name(&name).is_err() || free(root, &join(folder, &name), &name).is_err() {
            left.push(name);
            continue;
        }
        for e in walkdir::WalkDir::new(source).into_iter().flatten() {
            let to = match e.path().strip_prefix(source) {
                Ok(rel) if !rel.as_os_str().is_empty() => dir.join(&name).join(rel),
                _ => dir.join(&name),
            };
            if e.file_type().is_dir() {
                std::fs::create_dir_all(&to)?;
            } else if e.file_type().is_file() {
                std::fs::copy(e.path(), &to)?;
            }
        }
        done += 1;
    }
    Ok((done, left))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("orbit-files-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("root/plugins/A")).unwrap();
        std::fs::write(dir.join("root/server.properties"), "motd=hi\n").unwrap();
        std::fs::write(dir.join("root/orbit-server.json"), "{}").unwrap();
        std::fs::write(dir.join("secret.txt"), "no").unwrap();
        dir
    }

    #[test]
    fn stays_in_the_servers_folder() {
        let dir = folder("inside");
        let root = dir.join("root");
        for bad in ["../secret.txt", "plugins/../../secret.txt", "/etc/passwd", "C:/Windows", "a\\..\\..\\b", "plugins//A", "x:stream", "orbit-server.json", "ORBIT-SERVER.JSON"] {
            assert!(resolve(&root, bad).is_err(), "{bad}");
            assert!(read(&root, bad).is_err() && write(&root, bad, "x", Encoding::Utf8, None).is_err(), "{bad}");
        }
        for bad in ["..", "a/b", "a\\b", "", "con", "NUL.txt", "com1", "a?", "a ", "a.", "a:b"] {
            assert!(make(&root, "", bad, false).is_err() && rename(&root, "plugins", bad).is_err(), "{bad}");
        }
        assert!(rename(&root, "", "x").is_err());
        assert_eq!(std::fs::read_to_string(dir.join("secret.txt")).unwrap(), "no");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&dir, root.join("out")).unwrap();
            assert!(read(&root, "out/secret.txt").is_err() && list(&root, "out").is_err());
        }
        // a junction needs no rights on Windows, unlike a link
        #[cfg(windows)]
        {
            let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(root.join("out")).arg(&dir).output().unwrap();
            assert!(made.status.success());
            assert!(read(&root, "out/secret.txt").is_err() && list(&root, "out").is_err() && make(&root, "out", "new", false).is_err());
            std::fs::remove_dir(root.join("out")).unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lists_makes_and_renames() {
        let dir = folder("list");
        let root = dir.join("root");
        assert_eq!(make(&root, "", "b.txt", false).unwrap(), "b.txt");
        assert_eq!(make(&root, "plugins/A", "new", true).unwrap(), "plugins/A/new");
        assert!(make(&root, "", "b.txt", true).is_err());
        let names: Vec<_> = list(&root, "").unwrap().into_iter().map(|e| (e.name, e.folder)).collect();
        assert_eq!(names, [("plugins".into(), true), ("b.txt".into(), false), ("server.properties".to_string(), false)]);
        assert!(rename(&root, "b.txt", "server.properties").is_err());
        assert_eq!(rename(&root, "b.txt", "B.txt").unwrap(), "B.txt");
        assert_eq!(rename(&root, "plugins/A/new", "old").unwrap(), "plugins/A/old");
        assert_eq!((parent("a/b/c"), parent("a"), join("", "a"), join("a", "b")), ("a/b", "", "a".into(), "a/b".to_string()));
        std::fs::create_dir_all(dir.join("Pack/deep")).unwrap();
        std::fs::write(dir.join("Pack/deep/x.yml"), "x").unwrap();
        let (n, left) = bring_in(&root, "plugins", &[dir.join("secret.txt"), dir.join("Pack"), root.join("plugins")]).unwrap();
        assert_eq!((n, left), (2, vec!["plugins".to_string()]));
        assert_eq!(std::fs::read_to_string(root.join("plugins/Pack/deep/x.yml")).unwrap(), "x");
        assert_eq!(bring_in(&root, "plugins", &[dir.join("secret.txt")]).unwrap(), (0, vec!["secret.txt".to_string()]));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saves_a_file_the_way_it_was() {
        let dir = folder("save");
        let root = dir.join("root");
        for (bytes, encoding, text, after) in [
            (&b"a\xC3\xA7\r\n"[..], Encoding::Utf8, "a\u{e7}\r\n", &b"a\xC3\xA7\r\n!"[..]),
            (b"\xEF\xBB\xBFa", Encoding::Utf8Bom, "a", b"\xEF\xBB\xBFa!"),
            (b"motd=\xA7a", Encoding::Latin1, "motd=\u{a7}a", b"motd=\xA7a!"),
        ] {
            std::fs::write(root.join("f.txt"), bytes).unwrap();
            let t = read(&root, "f.txt").unwrap();
            assert_eq!((t.encoding, t.text.as_str()), (encoding, text));
            assert!(matches!(write(&root, "f.txt", &format!("{text}!"), t.encoding, Some(t.stamp)).unwrap(), Saved::Yes(_)));
            assert_eq!(std::fs::read(root.join("f.txt")).unwrap(), after);
        }
        write(&root, "f.txt", "\u{2744}", Encoding::Latin1, None).unwrap();
        assert_eq!(std::fs::read(root.join("f.txt")).unwrap(), "\u{2744}".as_bytes());
        // the server wrote it meanwhile
        let t = read(&root, "f.txt").unwrap();
        std::fs::write(root.join("f.txt"), "theirs, longer").unwrap();
        assert_eq!(write(&root, "f.txt", "mine", t.encoding, Some(t.stamp)).unwrap(), Saved::Changed);
        assert_eq!(std::fs::read_to_string(root.join("f.txt")).unwrap(), "theirs, longer");
        std::fs::remove_file(root.join("f.txt")).unwrap();
        assert_eq!(write(&root, "f.txt", "mine", t.encoding, Some(t.stamp)).unwrap(), Saved::Changed);
        std::fs::write(root.join("x.jar"), b"PK\x03\x04\0\0").unwrap();
        assert!(read(&root, "x.jar").is_err() && read(&root, "plugins").is_err() && write(&root, "plugins", "", Encoding::Utf8, None).is_err());
        assert!(!list(&root, "").unwrap().iter().any(|e| e.name.ends_with(".orbit-part")));
        // what something else wrote comes back once
        std::fs::write(root.join("f.txt"), "a").unwrap();
        let t = read(&root, "f.txt").unwrap();
        assert!(news(&root, "f.txt", t.stamp).unwrap().is_none());
        std::fs::write(root.join("f.txt"), "written by the server").unwrap();
        let new = news(&root, "f.txt", t.stamp).unwrap().unwrap();
        assert!(new.text == "written by the server" && news(&root, "f.txt", new.stamp).unwrap().is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
