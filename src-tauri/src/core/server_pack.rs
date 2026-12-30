//! A server from one of the player's instances: which of its mods belong on a server, and the settings that go with them.

use std::io::Read;
use std::path::{Path, PathBuf};

use crate::core::minecraft::loader;
use crate::error::{LauncherError, Result};

/// What a pack keeps beside its mods that a server reads too.
const FOLDERS: &[&str] = &["config", "defaultconfigs", "kubejs", "scripts", "global_packs", "openloader", "patchouli_books", "tacz"];

/// Mods that don't say so, but only make sense for players: this one opens a window that asks them to download files.
const FOR_PLAYERS: &[&str] = &["missingmodschecker"];

/// The mods in an instance that are switched on.
pub fn jars(game_dir: &Path) -> Vec<PathBuf> {
    let mut jars: Vec<PathBuf> = std::fs::read_dir(game_dir.join("mods"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("jar")))
        .collect();
    jars.sort();
    jars
}

fn entry(zip: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Option<String> {
    let mut text = String::new();
    zip.by_name(name).ok()?.take(1 << 20).read_to_string(&mut text).ok()?;
    Some(text)
}

/// What a mod says about itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct About {
    pub id: String,
    pub name: String,
    /// It's for players only. A server would refuse to start with it, or crash.
    pub client_only: bool,
    /// The ids it answers to besides its own.
    pub provides: Vec<String>,
    /// The mods it can't run without on a server.
    pub needs: Vec<String>,
}

pub fn about(jar: &Path) -> About {
    let Ok(file) = std::fs::File::open(jar) else { return About::default() };
    let Ok(mut zip) = zip::ZipArchive::new(file) else { return About::default() };
    if let Some(text) = entry(&mut zip, "fabric.mod.json") {
        return fabric_about(&text);
    }
    ["META-INF/neoforge.mods.toml", "META-INF/mods.toml"].iter().find_map(|n| entry(&mut zip, n)).map(|t| forge_about(&t)).unwrap_or_default()
}

fn fabric_about(text: &str) -> About {
    // some mods have raw line breaks in their description, which strict JSON doesn't allow
    let text: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    let get = |k: &str| v[k].as_str().unwrap_or("").to_string();
    About {
        id: get("id"),
        name: get("name"),
        client_only: v["environment"] == "client" || FOR_PLAYERS.iter().any(|id| v["id"] == *id),
        provides: v["provides"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(str::to_string)).collect(),
        needs: v["depends"].as_object().into_iter().flat_map(|d| d.keys().cloned()).collect(),
    }
}

fn forge_about(text: &str) -> About {
    // the mod's own block comes first; later ones are what it depends on
    let get_in = |text: &str, key: &str| {
        text.lines()
            .filter_map(|l| l.trim().strip_prefix(key)?.trim_start().strip_prefix('='))
            .find_map(|v| { let v = v.trim(); let q = v.chars().next().filter(|c| matches!(c, '"' | '\''))?; v[1..].split(q).next().map(str::to_string) })
            .unwrap_or_default()
    };
    let needs = text.split("[[dependencies.").skip(1).filter_map(|block| {
        let plain: String = block.lines().map(|l| l.split('#').next().unwrap_or("")).collect::<String>().split_whitespace().collect::<String>().to_lowercase();
        let must = plain.contains("mandatory=true") || plain.contains("type=\"required\"");
        (must && !plain.contains("side=\"client\"")).then(|| get_in(block, "modId"))
    });
    About { id: get_in(text, "modId"), name: get_in(text, "displayName"), client_only: forge_client_only(text), provides: vec![], needs: needs.collect() }
}

/// Settles mods that need each other. `out[i]` says mod `i` was going to be left out.
/// What a server mod needs comes along even if it's listed as players only, unless the mod itself says so:
/// then the one that needs it can't run on a server either.
pub fn settle(mods: &[About], out: &mut [bool]) {
    let is = |m: &About, id: &str| m.id == id || m.provides.iter().any(|p| p == id);
    // these never come (back) in, so this always ends
    let mut never: Vec<bool> = mods.iter().map(|m| m.client_only).collect();
    loop {
        let mut changed = false;
        for i in 0..mods.len() {
            if out[i] {
                continue;
            }
            for need in &mods[i].needs {
                let has = |out: &[bool], want: bool| mods.iter().enumerate().any(|(j, m)| out[j] == want && is(m, need));
                if has(out, false) || !has(out, true) {
                    continue;
                }
                changed = true;
                match (0..mods.len()).find(|&j| is(&mods[j], need) && !never[j]) {
                    Some(j) => out[j] = false,
                    None => {
                        (out[i], never[i]) = (true, true);
                        break;
                    }
                }
            }
        }
        if !changed {
            return;
        }
    }
}

/// Whether a Modrinth project found by a mod's id is that mod: "ReplayMod" for "Replay Mod",
/// "Freecam" for "Freecam (Modrinth Edition)", but not another mod that happens to have the id.
pub fn same_mod(title: &str, name: &str) -> bool {
    let plain = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
    let (title, name) = (plain(title), plain(name.split(['(', '[']).next().unwrap_or("")));
    title.len() > 2 && title == name
}

/// The mod that kept a server from starting, from its console.
pub fn blame(lines: &[String]) -> Option<String> {
    lines.iter().find_map(|l| {
        // Forge: "Failure message: Replay Mod (replaymod) has failed to load correctly"
        if let Some((before, _)) = l.split_once(" has failed to load correctly") {
            let named = before.rsplit(": ").next()?.trim();
            return named.rsplit_once(" (").map(|(name, _)| name.to_string());
        }
        // Fabric: "- Mod 'Forge Config Screens' (forgeconfigscreens) 8.0.2 requires any version of modmenu, which is missing!"
        if let Some((_, after)) = l.split_once("- Mod '").filter(|(_, a)| a.contains(" requires ") && a.contains("which is missing")) {
            return after.split("' (").next().map(str::to_string);
        }
        // or "Could not execute entrypoint stage 'main' due to errors, provided by 'somemod' at …"
        let (_, after) = l.split_once("due to errors, provided by '")?;
        after.split('\'').next().map(str::to_string)
    })
    .filter(|n| !n.is_empty() && n.len() < 80)
}

fn forge_client_only(text: &str) -> bool {
    text.lines().any(|l| {
        let l: String = l.split('#').next().unwrap_or("").chars().filter(|c| !c.is_whitespace()).collect();
        l.eq_ignore_ascii_case("clientSideOnly=true")
    })
}

fn copy_folder(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let kind = e.file_type()?;
        // links could lead anywhere on this PC
        if kind.is_dir() {
            copy_folder(&e.path(), &to.join(e.file_name()))?;
        } else if kind.is_file() {
            std::fs::copy(e.path(), to.join(e.file_name()))?;
        }
    }
    Ok(())
}

/// Copies these mods and the pack's settings into a server's folder.
pub fn copy(game_dir: &Path, mods: &[PathBuf], server_dir: &Path) -> Result<()> {
    let to = server_dir.join("mods");
    std::fs::create_dir_all(&to)?;
    for jar in mods {
        let name = jar.file_name().ok_or_else(|| LauncherError::msg("A mod has no name."))?;
        std::fs::copy(jar, to.join(name))?;
    }
    for folder in FOLDERS {
        let from = game_dir.join(folder);
        if from.is_dir() {
            copy_folder(&from, &server_dir.join(folder))?;
        }
    }
    Ok(())
}

/// How to start what a Forge or NeoForge installer made: its file of arguments, or (newer Forge) its own jar.
pub fn forge_start(dir: &Path) -> Result<Vec<String>> {
    let args = if cfg!(windows) { "win_args.txt" } else { "unix_args.txt" };
    for maven in ["libraries/net/neoforged/neoforge", "libraries/net/minecraftforge/forge"] {
        for version in std::fs::read_dir(dir.join(maven)).into_iter().flatten().flatten() {
            if version.path().join(args).is_file() {
                let version = version.file_name().to_string_lossy().into_owned();
                loader::validate_version("Forge version", &version)?;
                return Ok(vec![format!("@{maven}/{version}/{args}"), "nogui".into()]);
            }
        }
    }
    let jar = std::fs::read_dir(dir)?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .find(|n| n.starts_with("forge-") && n.ends_with(".jar") && !n.contains("installer"))
        .ok_or_else(|| LauncherError::msg("The installer finished but left no server to start."))?;
    Ok(vec!["-jar".into(), jar, "nogui".into()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_player_only_mods() {
        let own = fabric_about("{\"id\":\"a\",\"name\":\"A Mod\",\"environment\":\"client\",\"description\":\"two\nlines\"}");
        assert_eq!(own, About { id: "a".into(), name: "A Mod".into(), client_only: true, ..About::default() });
        for other in [r#"{"environment":"*"}"#, r#"{"environment":"server","id":"b"}"#, "{}", "broken"] {
            assert!(!fabric_about(other).client_only, "{other}");
        }
        assert!(fabric_about(r#"{"id":"missingmodschecker"}"#).client_only);
        assert!(forge_client_only("modLoader=\"javafml\"\nclientSideOnly = true # shaders\n"));
        assert!(!forge_client_only("#clientSideOnly=true\nclientSideOnly=false"));
        let forge = forge_about("[[mods]]\n  modId = \"replaymod\" # id\n  displayName='Replay Mod'\n[[dependencies.replaymod]]\n  modId=\"forge\"\n  mandatory=true\n[[dependencies.replaymod]]\n  modId=\"jei\"\n  mandatory=false\n[[dependencies.replaymod]]\n  modId=\"hud\"\n  mandatory=true\n  side=\"CLIENT\"\n");
        assert_eq!(forge, About { id: "replaymod".into(), name: "Replay Mod".into(), needs: vec!["forge".into()], ..About::default() });
        assert!(same_mod("ReplayMod", "Replay Mod") && same_mod("Freecam", "Freecam (Modrinth Edition)"));
        assert!(!same_mod("Framework Lib", "Framework") && !same_mod("", ""));
    }

    #[test]
    fn keeps_mods_that_need_each_other_together() {
        let m = |id: &str, client_only: bool, needs: &[&str]| About { id: id.into(), client_only, needs: needs.iter().map(|n| n.to_string()).collect(), ..About::default() };
        let mods = [
            m("modmenu", true, &[]),
            m("configscreens", false, &["modmenu", "minecraft"]), // can't: needs a players' mod
            m("addon", false, &["configscreens"]),                 // so this can't either
            m("library", false, &[]),                              // listed as players only, but
            m("animals", false, &["library", "missing"]),          // this server mod needs it
            m("shaders", false, &["modmenu"]),
        ];
        let mut out = [true, false, false, true, false, true];
        settle(&mods, &mut out);
        assert_eq!(out, [true, true, true, false, false, true]);
        // a chain that ends at a players' mod: none come, and it ends. So do two that need each other.
        let mods = [m("menu", true, &[]), m("a", false, &["menu"]), m("b", false, &["a"]), m("c", false, &["b"]), m("x", false, &["y"]), m("y", false, &["x", "menu"])];
        let mut out = [true, true, true, false, false, true];
        settle(&mods, &mut out);
        assert_eq!(out, [true; 6]);
    }

    #[test]
    fn names_the_mod_that_stopped_it() {
        let said = |l: &str| blame(&["[main/INFO]: Loading".into(), l.into()]);
        assert_eq!(said("\tFailure message: Replay Mod (replaymod) has failed to load correctly").as_deref(), Some("Replay Mod"));
        assert_eq!(said("\tReplay Mod (replaymod) has failed to load correctly").as_deref(), Some("Replay Mod"));
        assert_eq!(said("RuntimeException: Could not execute entrypoint stage 'main' due to errors, provided by 'badmod' at 'x.Y'!").as_deref(), Some("badmod"));
        assert_eq!(said("\t - Mod 'Forge Config Screens' (forgeconfigscreens) 8.0.2 requires any version of modmenu, which is missing!").as_deref(), Some("Forge Config Screens"));
        assert_eq!(said("Done (3.2s)!"), None);
    }

    #[test]
    fn copies_mods_and_settings_only() {
        let root = std::env::temp_dir().join(format!("orbit-server-pack-{}", std::process::id()));
        let (game, server) = (root.join("game"), root.join("server"));
        for f in ["mods/a.jar", "mods/b.jar", "mods/off.jar.disabled", "config/a/a.toml", "saves/World/level.dat", "options.txt", "shaderpacks/s.zip"] {
            std::fs::create_dir_all(game.join(f).parent().unwrap()).unwrap();
            std::fs::write(game.join(f), f).unwrap();
        }
        let all = jars(&game);
        assert_eq!(all.len(), 2);
        copy(&game, &all[..1], &server).unwrap();
        assert!(server.join("mods/a.jar").exists() && server.join("config/a/a.toml").exists());
        for no in ["mods/b.jar", "mods/off.jar.disabled", "saves", "options.txt", "shaderpacks"] {
            assert!(!server.join(no).exists(), "{no}");
        }
        assert!(forge_start(&server).is_err());
        std::fs::write(server.join("forge-1.21.1-52.0.1-shim.jar"), "").unwrap();
        assert_eq!(forge_start(&server).unwrap(), ["-jar", "forge-1.21.1-52.0.1-shim.jar", "nogui"]);
        let args = if cfg!(windows) { "win_args.txt" } else { "unix_args.txt" };
        std::fs::create_dir_all(server.join("libraries/net/neoforged/neoforge/21.1.5")).unwrap();
        std::fs::write(server.join("libraries/net/neoforged/neoforge/21.1.5").join(args), "").unwrap();
        assert_eq!(forge_start(&server).unwrap()[0], format!("@libraries/net/neoforged/neoforge/21.1.5/{args}"));
        std::fs::remove_dir_all(root).unwrap();
    }
}
