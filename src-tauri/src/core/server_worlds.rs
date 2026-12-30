//! The worlds a hosted server keeps. They all lie in its folder; `level-name` says which one it plays, so a swap moves
//! nothing. Each has its own part of server.properties: the played one's is in that file, the others' wait in
//! `orbit-worlds.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use fastnbt::Value;
use serde::{Deserialize, Serialize};

use crate::core::backups::{self, extract};
use crate::core::hosting::{at_least, escaped, level_name, one_of, server_settings, with_properties, without, Kind, Server, DIFFICULTIES, GAMEMODES};
use crate::core::paths::{read_json, write_json};
use crate::core::path_security::is_safe_filename;
use crate::error::{LauncherError, Result};

pub const FILE: &str = "orbit-worlds.json";
/// Paper before Minecraft 26 keeps the Nether and the End in folders of their own; the others inside the world.
const PARTS: [(&str, &str); 3] = [("", ""), ("_nether", "DIM-1"), ("_the_end", "DIM1")];

/// What belongs to a world and not to the server.
const KEYS: [&str; 27] = [
    "motd",
    "max-players",
    "gamemode",
    "force-gamemode",
    "difficulty",
    "hardcore",
    "view-distance",
    "simulation-distance",
    "allow-flight",
    "pvp",
    "spawn-protection",
    "enable-command-block",
    "spawn-monsters",
    "spawn-animals",
    "spawn-npcs",
    "allow-nether",
    "max-world-size",
    "resource-pack",
    "resource-pack-id",
    "resource-pack-prompt",
    "resource-pack-sha1",
    "require-resource-pack",
    "level-seed",
    "level-type",
    "generator-settings",
    "generate-structures",
    "initial-enabled-packs",
];
/// Of those, what another world shouldn't start with: how one is generated, and its resource pack.
const OWN: usize = 17;

pub const TYPES: [&str; 4] = ["Normal", "Flat", "Large biomes", "Amplified"];

pub type Settings = BTreeMap<String, String>;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Stored {
    name: String,
    /// Empty: nobody set this world up, so it takes what the server has when it's its turn.
    settings: Settings,
    /// It had its folder once. Without one now, it was deleted.
    made: bool,
    added: Option<DateTime<Utc>>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    worlds: BTreeMap<String, Stored>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct World {
    pub folder: String,
    pub name: String,
    /// The one the server plays.
    pub active: bool,
    /// False until the server has started with it once.
    pub made: bool,
    pub size: u64,
    /// RFC 3339.
    pub played: Option<String>,
    pub gamemode: String,
    pub difficulty: String,
}

fn read(dir: &Path) -> Result<Kept> {
    Ok(read_json(&dir.join(FILE))?.unwrap_or_default())
}

fn write(dir: &Path, kept: &Kept) -> Result<()> {
    write_json(&dir.join(FILE), kept)
}

fn is_world(dir: &Path, folder: &str) -> bool {
    is_safe_filename(folder) && dir.join(folder).join("level.dat").is_file()
}

/// Its folders that are there, the main one first.
pub fn folders(dir: &Path, world: &str) -> Vec<String> {
    PARTS.iter().map(|(end, _)| format!("{world}{end}")).filter(|f| dir.join(f).is_dir()).collect()
}

/// The played one's settings, as they are in server.properties.
fn played_settings(dir: &Path, server: &Server) -> Result<Settings> {
    let all = server_settings(dir, server)?;
    Ok(KEYS.iter().filter_map(|k| Some((k.to_string(), all(k)?))).collect())
}

fn no_such() -> LauncherError {
    LauncherError::msg("That world isn't there any more.")
}

pub fn list(dir: &Path, server: &Server) -> Result<Vec<World>> {
    let mut kept = read(dir)?;
    let now = level_name(dir);
    let there: Vec<String> = std::fs::read_dir(dir)?.flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|f| is_world(dir, f)).collect();
    // the Nether of a world isn't a world of its own
    let part = |f: &String| PARTS[1..].iter().any(|(end, _)| f.strip_suffix(end).is_some_and(|main| main == now || there.iter().any(|t| t == main)));
    for folder in there.iter().filter(|f| !part(f)).chain([&now]) {
        kept.worlds.entry(folder.clone()).or_default();
    }
    let played = played_settings(dir, server)?;
    let mut all: Vec<_> = kept
        .worlds
        .into_iter()
        .filter_map(|(folder, w)| {
            let (active, made) = (folder == now, is_world(dir, &folder));
            if !active && !made && w.made {
                return None;
            }
            let settings = if active || w.settings.is_empty() { &played } else { &w.settings };
            let get = |key: &str| settings.get(key).cloned();
            let (gamemode, difficulty) = (one_of(get("gamemode"), GAMEMODES, 0), one_of(get("difficulty"), DIFFICULTIES, 1));
            let size = folders(dir, &folder).iter().map(|f| backups::directory_size(&dir.join(f))).sum();
            Some((w.added, World { name: shown(&folder, &w), played: backups::modified(&dir.join(&folder).join("level.dat")), folder, active, made, size, gamemode, difficulty }))
        })
        .collect();
    // the order they came in, whichever is played: rows stay where they are
    all.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase())));
    Ok(all.into_iter().map(|(_, w)| w).collect())
}

fn shown(folder: &str, w: &Stored) -> String {
    if w.name.is_empty() { folder.to_string() } else { w.name.clone() }
}

/// What a world is called.
pub fn name_of(dir: &Path, folder: &str) -> String {
    read(dir).ok().and_then(|k| k.worlds.get(folder).map(|w| shown(folder, w))).unwrap_or_else(|| folder.to_string())
}

/// A stored world's settings.
pub fn settings(dir: &Path, server: &Server, folder: &str) -> Result<Settings> {
    match read(dir)?.worlds.remove(folder) {
        Some(w) if !w.settings.is_empty() => Ok(w.settings),
        _ => played_settings(dir, server),
    }
}

/// Changes one of a stored world's settings.
pub fn set(dir: &Path, server: &Server, folder: &str, key: &str, value: &str) -> Result<()> {
    let mut all = settings(dir, server, folder)?;
    all.insert(key.into(), value.into());
    let mut kept = read(dir)?;
    if !kept.worlds.contains_key(folder) && !is_world(dir, folder) {
        return Err(no_such());
    }
    kept.worlds.entry(folder.into()).or_default().settings = all;
    write(dir, &kept)
}

/// The server plays `to` from its next start. It must be stopped.
pub fn swap(dir: &Path, server: &Server, to: &str) -> Result<()> {
    let now = level_name(dir);
    if to == now {
        return Ok(());
    }
    let mut kept = read(dir)?;
    let next = kept.worlds.get(to).cloned().unwrap_or_default();
    if !is_world(dir, to) && (next.made || !kept.worlds.contains_key(to)) {
        return Err(no_such());
    }
    let old = kept.worlds.entry(now.clone()).or_default();
    old.settings = played_settings(dir, server)?;
    old.made = is_world(dir, &now);
    let new = kept.worlds.entry(to.into()).or_default();
    new.made |= is_world(dir, to);
    write(dir, &kept)?;

    let mut set: Vec<(&str, String)> = next.settings.iter().filter_map(|(k, v)| Some((*KEYS.iter().find(|known| *known == k)?, escaped(v)))).collect();
    // what this world never set goes back to Minecraft's own choice
    let gone: Vec<&str> = if set.is_empty() { vec![] } else { KEYS.into_iter().filter(|k| !next.settings.contains_key(*k)).collect() };
    set.push(("level-name", escaped(to)));
    let file = dir.join("server.properties");
    let text = match std::fs::read(&file) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    // written beside it first: half a file would lose the settings
    let part = dir.join("server.properties.orbit");
    std::fs::write(&part, with_properties(&without(&text, &gone), &set))?;
    std::fs::rename(part, file)?;
    Ok(())
}

pub fn valid_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 40 || name.chars().any(char::is_control) {
        return Err(LauncherError::msg("Give the world a name of up to 40 letters."));
    }
    Ok(name.into())
}

pub fn rename(dir: &Path, folder: &str, name: &str) -> Result<()> {
    let name = valid_name(name)?;
    let mut kept = read(dir)?;
    if !kept.worlds.contains_key(folder) && !is_world(dir, folder) && level_name(dir) != folder {
        return Err(no_such());
    }
    kept.worlds.entry(folder.into()).or_default().name = name;
    write(dir, &kept)
}

/// A folder for a new world: "Sky Block!" goes in "world-sky-block".
fn free_folder(dir: &Path, kept: &Kept, name: &str) -> String {
    let mut tidy = String::from("world");
    for c in name.to_lowercase().chars().take(30) {
        match c {
            'a'..='z' | '0'..='9' => {
                if tidy == "world" {
                    tidy.push('-');
                }
                tidy.push(c);
            }
            _ if !tidy.ends_with('-') && tidy != "world" => tidy.push('-'),
            _ => {}
        }
    }
    let tidy = tidy.trim_end_matches('-').to_string();
    let taken = |f: &str| kept.worlds.contains_key(f) || PARTS.iter().any(|(end, _)| dir.join(format!("{f}{end}")).exists());
    (1..).map(|n| if n == 1 { tidy.clone() } else { format!("{tidy}-{n}") }).find(|f| !taken(f)).unwrap_or(tidy)
}

/// What a world that's new here starts with.
fn first_settings(dir: &Path, server: &Server) -> Result<Settings> {
    let mut all = played_settings(dir, server)?;
    KEYS[OWN..].iter().for_each(|k| _ = all.remove(*k));
    all.remove("hardcore");
    Ok(all)
}

pub struct NewWorld {
    pub name: String,
    pub seed: String,
    /// One of [`TYPES`].
    pub kind: usize,
    pub gamemode: String,
    pub difficulty: String,
}

/// Sets a world up. The server makes it when it first plays it.
pub fn add(dir: &Path, server: &Server, new: NewWorld) -> Result<String> {
    let name = valid_name(&new.name)?;
    let seed = new.seed.trim();
    if seed.chars().count() > 100 || seed.chars().any(char::is_control) {
        return Err(LauncherError::msg("That seed is too long."));
    }
    let kinds = if at_least(&server.game_version, (1, 19, 0)) {
        ["minecraft:normal", "minecraft:flat", "minecraft:large_biomes", "minecraft:amplified"]
    } else {
        ["default", "flat", "largeBiomes", "amplified"]
    };
    let mut all = first_settings(dir, server)?;
    let own = [("level-seed", seed), ("level-type", kinds[new.kind.min(3)]), ("gamemode", &new.gamemode), ("difficulty", &new.difficulty)];
    all.extend(own.iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| (k.to_string(), v.to_string())));
    let mut kept = read(dir)?;
    let folder = free_folder(dir, &kept, &name);
    kept.worlds.insert(folder.clone(), Stored { name, settings: all, made: false, added: Some(Utc::now()) });
    write(dir, &kept)?;
    Ok(folder)
}

/// What a level.dat says about its world.
#[derive(Debug, Default, PartialEq, Eq)]
struct Level {
    name: String,
    version: String,
    settings: Settings,
}

fn level(file: &Path) -> Result<Level> {
    use std::io::Read;
    let bad = || LauncherError::msg("That world's level.dat can't be read, so it wasn't brought in.");
    let mut raw = vec![];
    // a real one is a few KB, a modded one a few MB
    flate2::read::GzDecoder::new(std::fs::File::open(file)?).take(64 << 20).read_to_end(&mut raw).map_err(|_| bad())?;
    let Ok(Value::Compound(root)) = fastnbt::from_bytes::<Value>(&raw) else { return Err(bad()) };
    let Some(Value::Compound(data)) = root.get("Data") else { return Err(bad()) };
    let text = |v: Option<&Value>| if let Some(Value::String(s)) = v { s.clone() } else { String::new() };
    let within = |key: &str, inner: &str| if let Some(Value::Compound(c)) = data.get(key) { c.get(inner).cloned() } else { None };
    let number = |v: Option<&Value>| v.and_then(Value::as_i64);
    let word = |all: [&str; 4], v: Option<&Value>| match v {
        Some(Value::String(s)) => all.contains(&s.as_str()).then(|| s.clone()),
        v => number(v).and_then(|n| all.get(usize::try_from(n).ok()?)).map(|s| s.to_string()),
    };
    // since Minecraft 26 the difficulty has a place of its own
    let difficulty = word(DIFFICULTIES, within("difficulty_settings", "difficulty").as_ref().or(data.get("Difficulty")));
    let hardcore = number(within("difficulty_settings", "hardcore").as_ref().or(data.get("hardcore"))).map(|n| (n != 0).to_string());
    let gamemode = word(GAMEMODES, data.get("GameType"));
    let settings = [("difficulty", difficulty), ("hardcore", hardcore), ("gamemode", gamemode)];
    Ok(Level {
        name: text(data.get("LevelName")),
        version: text(within("Version", "Name").as_ref()),
        settings: settings.into_iter().filter_map(|(k, v)| Some((k.to_string(), v?))).collect(),
    })
}

/// Of a release; None for snapshots.
fn release(version: &str) -> Option<(u32, u32, u32)> {
    let mut parts = version.split('.').map(|p| p.parse::<u32>());
    let v = (parts.next()?.ok()?, parts.next()?.ok()?, parts.next().unwrap_or(Ok(0)).ok()?);
    parts.next().is_none().then_some(v)
}

/// The world in a folder: the folder itself, or one a few levels in (zips often have a folder around it).
fn find(folder: &Path) -> Option<PathBuf> {
    walkdir::WalkDir::new(folder)
        .max_depth(4)
        .sort_by_file_name()
        .into_iter()
        .flatten()
        .filter(|e| e.file_name() == "level.dat" && e.file_type().is_file())
        .filter_map(|e| Some((e.depth(), e.path().parent()?.to_path_buf())))
        // a server's world_nether has one too
        .filter(|(_, p)| !PARTS[1..].iter().any(|(end, _)| p.to_string_lossy().ends_with(end)))
        .min_by_key(|(depth, _)| *depth)
        .map(|(_, p)| p)
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    for e in walkdir::WalkDir::new(from) {
        let e = e.map_err(|e| LauncherError::msg(format!("Couldn't read the world: {e}")))?;
        let rel = e.path().strip_prefix(from).unwrap_or(e.path());
        // uid.dat: Paper won't load two worlds with the same one
        if rel == Path::new("session.lock") || rel == Path::new("uid.dat") {
            continue;
        }
        let to = if rel.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rel) };
        if e.file_type().is_dir() {
            std::fs::create_dir_all(to)?;
        } else if e.file_type().is_file() {
            std::fs::copy(e.path(), to)?;
        }
    }
    Ok(())
}

/// Copies a world in, from a folder or a zip. The original stays as it is. Its game mode and difficulty come with it.
pub fn bring_in(dir: &Path, server: &Server, name: &str, from: &Path) -> Result<String> {
    let staging = dir.join(".orbit-new-world");
    let _ = std::fs::remove_dir_all(&staging);
    let done = (|| {
        let source = if from.is_dir() {
            from.to_path_buf()
        } else {
            extract(from, &staging.join("zip"))?;
            staging.join("zip")
        };
        let world = find(&source).ok_or_else(|| LauncherError::msg("There's no Minecraft world in there. A world has a file called level.dat."))?;
        let about = level(&world.join("level.dat"))?;
        if let (Some(theirs), Some(ours)) = (release(&about.version), release(&server.game_version)) {
            if theirs > ours {
                return Err(LauncherError::msg(format!("That world was played in Minecraft {}. The server runs {}, and worlds can't go back to an older version.", about.version, server.game_version)));
            }
        }
        let name = valid_name(if name.trim().is_empty() { &about.name } else { name }).or_else(|_| valid_name(&from.file_stem().unwrap_or_default().to_string_lossy()))?;
        let mut kept = read(dir)?;
        let folder = free_folder(dir, &kept, &name);
        let beside = world.file_name().unwrap_or_default().to_string_lossy().into_owned();
        // Paper before 26 moves these out of the world by itself; the others only look inside it
        let split = server.kind == Kind::Paper;
        for (end, dim) in PARTS {
            let part = world.with_file_name(format!("{beside}{end}"));
            if end.is_empty() {
                copy(&world, &staging.join("new"))?;
            } else if part.join(dim).is_dir() {
                if split {
                    copy(&part, &staging.join(format!("new{end}")))?;
                } else if !staging.join("new").join(dim).exists() {
                    copy(&part.join(dim), &staging.join("new").join(dim))?;
                }
            }
        }
        for (end, _) in PARTS.iter().rev() {
            let part = staging.join(format!("new{end}"));
            if part.is_dir() {
                std::fs::rename(part, dir.join(format!("{folder}{end}")))?;
            }
        }
        let mut settings = first_settings(dir, server)?;
        settings.extend(about.settings);
        kept.worlds.insert(folder.clone(), Stored { name, settings, made: true, added: Some(Utc::now()) });
        write(dir, &kept)?;
        Ok(folder)
    })();
    let _ = std::fs::remove_dir_all(&staging);
    done
}

/// Before a stored world's folders are deleted: which those are. The one that's played stays.
pub fn to_delete(dir: &Path, folder: &str) -> Result<Vec<PathBuf>> {
    if folder == level_name(dir) {
        return Err(LauncherError::msg("The server plays this world. Swap to another one first."));
    }
    if !is_world(dir, folder) && !read(dir)?.worlds.contains_key(folder) {
        return Err(no_such());
    }
    Ok(if is_safe_filename(folder) { folders(dir, folder).iter().map(|f| dir.join(f)).collect() } else { vec![] })
}

/// Its folders are gone; so is what was kept about it.
pub fn forget(dir: &Path, folder: &str) -> Result<()> {
    let mut kept = read(dir)?;
    if kept.worlds.remove(folder).is_some() {
        write(dir, &kept)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::hosting::Person;

    fn server(kind: Kind, version: &str) -> Server {
        Server {
            name: "bobs".into(),
            kind,
            game_version: version.into(),
            loader_version: String::new(),
            memory_mb: 1024,
            port: 1,
            java_major: 21,
            start: vec![],
            instance: None,
            owner: Person { uuid: "b".repeat(32), name: "Bob".into() },
            created: Utc::now(),
        }
    }

    fn folder(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("orbit-worlds-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("server")).unwrap();
        dir
    }

    fn put(file: PathBuf, bytes: &[u8]) {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, bytes).unwrap();
    }

    fn level_dat(data: Value) -> Vec<u8> {
        use std::io::Write;
        let root = Value::Compound([("Data".to_string(), data)].into_iter().collect());
        let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
        gz.write_all(&fastnbt::to_bytes(&root).unwrap()).unwrap();
        gz.finish().unwrap()
    }

    fn compound(all: Vec<(&str, Value)>) -> Value {
        Value::Compound(all.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }

    fn string(s: &str) -> Value {
        Value::String(s.into())
    }

    fn properties(dir: &Path) -> String {
        std::fs::read_to_string(dir.join("server.properties")).unwrap()
    }

    #[test]
    fn swaps_there_and_back() {
        let dir = folder("swap").join("server");
        let s = server(Kind::Paper, "1.21.11");
        put(dir.join("server.properties"), b"#x\nmotd=Survival \\u00A7a!\nserver-port=1\nresource-pack=http\\://pack\ndifficulty=hard\nlevel-seed=7\nlevel-name=world\n");
        put(dir.join("world/level.dat"), b"x");
        put(dir.join("world_nether/level.dat"), b"x");
        put(dir.join("plugins/a.jar"), b"x");
        let new = NewWorld { name: "Sky Block!".into(), seed: " abc ".into(), kind: 1, gamemode: "creative".into(), difficulty: "peaceful".into() };
        let sky = add(&dir, &s, new).unwrap();
        assert_eq!(sky, "world-sky-block");
        let brief = |dir: &Path| list(dir, &s).unwrap().into_iter().map(|w| (w.name, w.active, w.made, w.gamemode, w.difficulty)).collect::<Vec<_>>();
        let row = |name: &str, active, made, g: &str, d: &str| (name.to_string(), active, made, g.to_string(), d.to_string());
        assert_eq!(brief(&dir), [row("world", true, true, "survival", "hard"), row("Sky Block!", false, false, "creative", "peaceful")]);

        // set up before it's its turn
        set(&dir, &s, &sky, "motd", "Sky").unwrap();
        set(&dir, &s, &sky, "max-players", "5").unwrap();
        assert!(set(&dir, &s, "plugins", "motd", "x").is_err());
        assert!(to_delete(&dir, "world").is_err() && to_delete(&dir, "plugins").is_err() && to_delete(&dir, &sky).unwrap().is_empty());

        swap(&dir, &s, &sky).unwrap();
        let text = properties(&dir);
        for line in ["#x", "motd=Sky", "server-port=1", "max-players=5", "level-seed=abc", "level-type=minecraft:flat", "gamemode=creative", "level-name=world-sky-block"] {
            assert!(text.lines().any(|l| l == line), "{line} in {text}");
        }
        assert!(!text.contains("resource-pack") && !dir.join("server.properties.orbit").exists());
        assert_eq!(brief(&dir), [row("world", false, true, "survival", "hard"), row("Sky Block!", true, false, "creative", "peaceful")]);
        put(dir.join(&sky).join("level.dat"), b"y");

        rename(&dir, "world", "The first").unwrap();
        swap(&dir, &s, "world").unwrap();
        let text = properties(&dir);
        for line in ["motd=Survival \\u00A7a!", "resource-pack=http://pack", "difficulty=hard", "level-seed=7", "level-name=world"] {
            assert!(text.lines().any(|l| l == line), "{line} in {text}");
        }
        assert!(!text.contains("max-players") && !text.contains("level-type"));
        assert_eq!(name_of(&dir, "world"), "The first");
        assert!(swap(&dir, &s, "none").is_err() && swap(&dir, &s, "plugins").is_err() && swap(&dir, &s, "../x").is_err() && properties(&dir) == text);

        // one that was played and deleted since isn't offered as a new one
        assert_eq!(to_delete(&dir, &sky).unwrap(), [dir.join(&sky)]);
        std::fs::remove_dir_all(dir.join(&sky)).unwrap();
        assert!(list(&dir, &s).unwrap().len() == 1 && swap(&dir, &s, &sky).is_err());
        forget(&dir, &sky).unwrap();
        assert!(!read(&dir).unwrap().worlds.contains_key(&sky));
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn brings_worlds_in() {
        let base = folder("bring");
        let dir = base.join("server");
        let s = server(Kind::Fabric, "1.21.11");
        put(dir.join("server.properties"), b"level-name=world\nhardcore=true\n");
        let version = |v: &str| compound(vec![("Name", string(v))]);
        let old = level_dat(compound(vec![("LevelName", string("Bob's base")), ("GameType", Value::Int(1)), ("Difficulty", Value::Byte(3)), ("hardcore", Value::Byte(0)), ("Version", version("1.20.1"))]));
        let home = base.join("saves/My save");
        put(home.join("level.dat"), &old);
        put(home.join("uid.dat"), b"u");
        put(home.join("session.lock"), b"");
        put(home.join("region/r.0.0.mca"), b"chunks");
        put(base.join("saves/My save_nether/DIM-1/region/r.mca"), b"nether");
        let a = bring_in(&dir, &s, "", &home).unwrap();
        assert_eq!(a, "world-bob-s-base");
        assert!(dir.join(&a).join("region/r.0.0.mca").exists() && !dir.join(&a).join("uid.dat").exists() && !dir.join(&a).join("session.lock").exists());
        // a Fabric server looks for the Nether inside the world
        assert!(dir.join(&a).join("DIM-1/region/r.mca").exists() && !dir.join(format!("{a}_nether")).exists());
        assert!(home.join("uid.dat").exists(), "the original stays");
        // the same again gets a place of its own
        assert_eq!(bring_in(&dir, &server(Kind::Paper, "1.21.11"), "", &home).unwrap(), "world-bob-s-base-2");
        assert!(dir.join("world-bob-s-base-2_nether/DIM-1/region/r.mca").exists());
        let all = list(&dir, &s).unwrap();
        assert_eq!(all.iter().map(|w| w.folder.as_str()).collect::<Vec<_>>(), ["world", "world-bob-s-base", "world-bob-s-base-2"]);
        assert_eq!((all[1].gamemode.as_str(), all[1].difficulty.as_str(), all[1].made), ("creative", "hard", true));
        assert_eq!(settings(&dir, &s, &a).unwrap().get("hardcore").map(String::as_str), Some("false"));

        // a zip with a folder around it, as Minecraft 26 writes worlds
        let new = |v: &str| level_dat(compound(vec![("LevelName", string("world")), ("GameType", Value::Int(0)), ("difficulty_settings", compound(vec![("difficulty", string("easy")), ("hardcore", Value::Byte(1))])), ("Version", version(v))]));
        put(base.join("map/level.dat"), &new("1.21.11"));
        backups::zip_folders(&[(base.join("map"), "My map/inner/".into())], &base.join("map.zip")).unwrap();
        let b = bring_in(&dir, &s, "Map", &base.join("map.zip")).unwrap();
        assert!(dir.join(&b).join("level.dat").exists());
        let kept = settings(&dir, &s, &b).unwrap();
        assert_eq!((kept["difficulty"].as_str(), kept["hardcore"].as_str(), kept["gamemode"].as_str()), ("easy", "true", "survival"));

        // what can't be played here leaves nothing behind
        put(base.join("newer/level.dat"), &new("26.4.1"));
        put(base.join("broken/level.dat"), b"no");
        put(base.join("none/a.txt"), b"no");
        put(base.join("not.zip"), b"no");
        let before = std::fs::read_dir(&dir).unwrap().count();
        for bad in ["newer", "broken", "none", "not.zip", "gone"] {
            assert!(bring_in(&dir, &s, "x", &base.join(bad)).is_err(), "{bad}");
        }
        assert!(bring_in(&dir, &s, "x", &base.join("newer")).unwrap_err().to_string().contains("26.4.1"));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), before);
        // a snapshot is let through: nobody can say which is newer
        put(base.join("snap/level.dat"), &new("26w14a"));
        assert!(bring_in(&dir, &s, "x", &base.join("snap")).is_ok());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn folders_for_names() {
        let base = folder("names");
        let dir = base.join("server");
        let kept = Kept::default();
        std::fs::create_dir_all(dir.join("world-a_nether")).unwrap();
        for (name, folder) in [("CON", "world-con"), ("../..", "world"), ("Über Welt", "world-ber-welt"), ("a", "world-a-2"), ("世界", "world"), ("x_nether", "world-x-nether")] {
            assert_eq!(free_folder(&dir, &kept, name), folder, "{name}");
        }
        assert!(valid_name(" ").is_err() && valid_name(&"x".repeat(41)).is_err() && valid_name("a\nb").is_err());
        std::fs::remove_dir_all(base).unwrap();
    }
}
