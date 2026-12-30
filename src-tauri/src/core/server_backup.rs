//! Backups of a hosted server's world: `<server>/orbit-backups/<world>-<stamp>.zip`, with the Nether and the End when they
//! have folders of their own (Paper). Restoring never deletes first: the world in the way is backed up before it goes.
//! A backup goes back to its own world; which one the server plays stays the same.

use std::path::{Path, PathBuf};

use crate::core::backups::{self, Backup};
use crate::core::path_security::is_safe_filename;
use crate::core::server_worlds::folders as worlds;
use crate::error::{LauncherError, Result};

const DIR: &str = "orbit-backups";

pub fn folder(server: &Path) -> PathBuf {
    server.join(DIR)
}

pub fn list(server: &Path) -> Vec<Backup> {
    let mut all: Vec<Backup> = std::fs::read_dir(folder(server))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_file() && backups::has_zip_extension(&e.path()))
        .map(|e| about(&e.path()))
        .collect();
    all.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| b.name.cmp(&a.name)));
    all
}

fn about(zip: &Path) -> Backup {
    let name = zip.file_name().unwrap_or_default().to_string_lossy().into_owned();
    Backup {
        world: backups::world_of(&name),
        size: std::fs::metadata(zip).map_or(0, |m| m.len()),
        created: backups::modified(zip),
        path: zip.to_string_lossy().into_owned(),
        name,
    }
}

/// Zips a world. If the server plays it, it must be stopped, or have saved and be holding still (`Hosting::back_up`).
pub fn create(server: &Path, level: &str) -> Result<Backup> {
    if !is_safe_filename(level) {
        return Err(LauncherError::msg("Only a world right in the server's folder can be backed up."));
    }
    let worlds = worlds(server, level);
    if worlds.first().is_none_or(|w| w != level) {
        return Err(LauncherError::msg("There's no world yet. It's made when the server first starts."));
    }
    std::fs::create_dir_all(folder(server))?;
    let target = backups::unique_path(&folder(server), level);
    let part = target.with_extension("zip.part");
    let folders: Vec<_> = worlds.iter().map(|w| (server.join(w), format!("{w}/"))).collect();
    if let Err(e) = backups::zip_folders(&folders, &part) {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    std::fs::rename(&part, &target)?;
    Ok(about(&target))
}

fn find(server: &Path, file: &str) -> Result<PathBuf> {
    let zip = folder(server).join(backups::checked_name(file)?);
    if !zip.is_file() || !backups::has_zip_extension(&zip) {
        return Err(LauncherError::msg("That backup isn't there any more."));
    }
    Ok(zip)
}

pub fn remove(server: &Path, file: &str) -> Result<()> {
    Ok(std::fs::remove_file(find(server, file)?)?)
}

/// Puts a backup back. The server must be stopped. Returns the backup made of the world it replaced.
pub fn restore(server: &Path, file: &str) -> Result<Option<String>> {
    let zip = find(server, file)?;
    let level = backups::world_of(file);
    // unpacked first, so a damaged zip fails before anything is touched
    let staging = server.join(".orbit-restoring");
    let aside = server.join(".orbit-replaced");
    let _ = std::fs::remove_dir_all(&staging);
    if aside.exists() {
        // a restore that was cut off left the old world here
        return Err(LauncherError::msg("An earlier restore was cut off. The world from before it is in the server's .orbit-replaced folder: move it out, then try again."));
    }
    let restored = (|| {
        backups::extract(&zip, &staging)?;
        let new = worlds(&staging, &level);
        let extra = std::fs::read_dir(&staging)?.count() != new.len();
        if extra || !is_safe_filename(&level) || !staging.join(&level).join("level.dat").is_file() {
            return Err(LauncherError::msg("This zip isn't a backup Orbit made."));
        }
        let old = worlds(server, &level);
        let safety = if server.join(&level).is_dir() { Some(create(server, &level)?.name) } else { None };
        std::fs::create_dir(&aside)?;
        let mut moved: Vec<(PathBuf, PathBuf)> = vec![];
        let steps = old.iter().map(|w| (server.join(w), aside.join(w))).chain(new.iter().map(|w| (staging.join(w), server.join(w))));
        for (from, to) in steps {
            if let Err(e) = std::fs::rename(&from, &to) {
                // back to how it was, last move first
                let undone = moved.iter().rev().all(|(from, to)| std::fs::rename(to, from).is_ok());
                if undone {
                    let _ = std::fs::remove_dir(&aside);
                }
                return Err(LauncherError::msg(format!("Couldn't put the backup back: {e}. Close anything that has the world's folder open.")));
            }
            moved.push((from, to));
        }
        if let Err(e) = std::fs::remove_dir_all(&aside) {
            log::warn!("hosting: couldn't remove {}: {e}", aside.display());
        }
        Ok(safety)
    })();
    let _ = std::fs::remove_dir_all(&staging);
    restored
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(server: &Path, file: &str, text: &str) {
        let path = server.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn text(server: &Path, file: &str) -> Option<String> {
        std::fs::read_to_string(server.join(file)).ok()
    }

    #[test]
    fn a_world_goes_and_comes_back() {
        let s = std::env::temp_dir().join(format!("orbit-server-backup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&s);
        std::fs::create_dir_all(&s).unwrap();
        assert!(create(&s, "world").is_err());
        put(&s, "world/level.dat", "one");
        put(&s, "world/session.lock", "x");
        put(&s, "world_the_end/DIM1/r.mca", "end one");
        put(&s, "plugins/a.jar", "kept");
        let first = create(&s, "world").unwrap();
        assert!(first.name.starts_with("world-") && first.size > 0 && list(&s).len() == 1);
        put(&s, "world/level.dat", "two");
        put(&s, "world/new.txt", "two");
        // made after the backup: it has to go with the world it belongs to
        put(&s, "world_nether/DIM-1/r.mca", "nether two");
        let safety = restore(&s, &first.name).unwrap().unwrap();
        assert_eq!((text(&s, "world/level.dat").as_deref(), text(&s, "world/new.txt"), text(&s, "world_the_end/DIM1/r.mca").as_deref()), (Some("one"), None, Some("end one")));
        assert!(!s.join("world_nether").exists() && !s.join("world/session.lock").exists() && s.join("plugins/a.jar").exists());
        assert!(!s.join(".orbit-restoring").exists() && !s.join(".orbit-replaced").exists());
        // and it can be undone
        restore(&s, &safety).unwrap();
        assert_eq!((text(&s, "world/new.txt").as_deref(), text(&s, "world_nether/DIM-1/r.mca").as_deref()), (Some("two"), Some("nether two")));

        // things that aren't backups change nothing
        put(&s, "orbit-backups/junk.zip", "not a zip");
        backups::zip_folders(&[(s.join("plugins"), "plugins/".into())], &s.join("orbit-backups/plugins.zip")).unwrap();
        for bad in ["junk.zip", "plugins.zip", "../world", "none.zip", ""] {
            assert!(restore(&s, bad).is_err() && s.join("world/new.txt").exists(), "{bad}");
        }
        assert!(remove(&s, "../plugins/a.jar").is_err() && s.join("plugins/a.jar").exists());

        // the server plays another world by now: that one isn't touched
        put(&s, "server.properties", "level-name=other\nmotd=x\n");
        put(&s, "other/level.dat", "other");
        let safety = restore(&s, &first.name).unwrap().unwrap();
        assert!(safety.starts_with("world-") && text(&s, "world/level.dat").as_deref() == Some("one") && text(&s, "world/new.txt").is_none());
        assert_eq!((text(&s, "other/level.dat").as_deref(), text(&s, "server.properties").as_deref()), (Some("other"), Some("level-name=other\nmotd=x\n")));
        // and one whose world was deleted comes back whole
        std::fs::remove_dir_all(s.join("world")).unwrap();
        assert_eq!((restore(&s, &first.name).unwrap(), text(&s, "world/level.dat").as_deref()), (None, Some("one")));
        assert!(!s.join(".orbit-replaced").exists());
        std::fs::remove_dir_all(s).unwrap();
    }
}
