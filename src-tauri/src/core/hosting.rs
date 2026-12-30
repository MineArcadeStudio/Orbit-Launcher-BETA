//! Minecraft servers on this PC, for your friends: made, started and stopped here. They listen on 127.0.0.1 only, so the
//! one way in from outside is the tunnel (`core::tunnel`), and only the owner and the members are on the whitelist.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{oneshot, watch};

use crate::core::download::{download_many, get_json, DownloadSpec, ProgressSink};
use crate::core::backups::Backup;
use crate::core::instance::LoaderKind;
use crate::core::java;
use crate::core::minecraft::{loader, manifest};
use crate::core::{server_backup, server_worlds};
use crate::core::paths::{read_json, write_json, AppPaths};
use crate::error::{LauncherError, Result};

pub const DOMAIN: &str = "servers.minearcade.org";
const FILE: &str = "orbit-server.json";
const LOG_LINES: usize = 600;
/// Saving a big world takes a while; after this it's ended the hard way.
const STOP_WAIT: Duration = Duration::from_secs(180);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Vanilla,
    Paper,
    Fabric,
    Forge,
    NeoForge,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Vanilla => "Vanilla",
            Kind::Paper => "Paper",
            Kind::Fabric => "Fabric",
            Kind::Forge => "Forge",
            Kind::NeoForge => "NeoForge",
        }
    }

    /// What an instance's server runs on.
    pub fn of(loader: LoaderKind) -> Option<Self> {
        match loader {
            LoaderKind::Vanilla => Some(Kind::Vanilla),
            LoaderKind::Fabric => Some(Kind::Fabric),
            LoaderKind::Forge => Some(Kind::Forge),
            LoaderKind::NeoForge => Some(Kind::NeoForge),
            LoaderKind::Quilt => None,
        }
    }

    fn loader(self) -> LoaderKind {
        match self {
            Kind::Vanilla | Kind::Paper => LoaderKind::Vanilla,
            Kind::Fabric => LoaderKind::Fabric,
            Kind::Forge => LoaderKind::Forge,
            Kind::NeoForge => LoaderKind::NeoForge,
        }
    }
}

/// One hosted server: `<data>/servers/<name>/orbit-server.json`, beside the server's own files.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    pub name: String,
    pub kind: Kind,
    pub game_version: String,
    #[serde(default)]
    pub loader_version: String,
    pub memory_mb: u32,
    pub port: u16,
    pub java_major: u32,
    /// What Java is told to run, after the memory.
    #[serde(default = "server_jar")]
    pub start: Vec<String>,
    /// The instance its mods came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<FromInstance>,
    /// Who made it: the account that owns the address.
    pub owner: Person,
    pub created: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Person {
    pub uuid: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FromInstance {
    pub id: String,
    pub name: String,
}

/// An instance to make a server from.
pub struct Pack {
    pub from: FromInstance,
    pub loader_version: Option<String>,
    pub game_dir: PathBuf,
    /// Its mods that work on a server.
    pub mods: Vec<PathBuf>,
}

fn server_jar() -> Vec<String> {
    vec!["-jar".into(), "server.jar".into(), "nogui".into()]
}

pub struct NewServer {
    pub name: String,
    pub kind: Kind,
    pub game_version: String,
    pub memory_mb: u32,
    pub owner: Person,
    /// The player ticked that they agree to Minecraft's EULA. Never set for them.
    pub eula: bool,
    pub pack: Option<Pack>,
}

/// What a server's software came down to.
struct Software {
    loader_version: String,
    java: u32,
    start: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Stopped,
    Starting,
    Running,
    Stopping,
}

/// The same rule as the hosting server's: 3 to 24 letters, numbers and single dashes.
pub fn valid_name(name: &str) -> bool {
    (3..=24).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        // folder names Windows keeps for itself
        && !["con", "prn", "aux", "nul"].contains(&name)
        && !(name.len() == 4 && (name.starts_with("com") || name.starts_with("lpt")))
}

/// 1.18.2 and newer. Servers before it have Log4Shell: a chat message could run code on the owner's PC.
pub fn can_host(version: &str) -> bool {
    let mut parts = version.split('.').map(|p| p.parse::<u32>().ok());
    let Some(Some(major)) = parts.next() else { return false };
    let Some(Some(minor)) = parts.next() else { return false };
    let patch = match parts.next() {
        None => 0,
        Some(Some(p)) => p,
        Some(None) => return false,
    };
    major >= 26 || (major == 1 && (minor, patch) >= (18, 2))
}

pub fn servers_dir(paths: &AppPaths) -> PathBuf {
    paths.root.join("servers")
}

pub fn server_dir(paths: &AppPaths, name: &str) -> Result<PathBuf> {
    if !valid_name(name) {
        return Err(LauncherError::msg("Use 3 to 24 small letters, numbers and single dashes."));
    }
    Ok(servers_dir(paths).join(name))
}

pub fn load(paths: &AppPaths, name: &str) -> Result<Server> {
    read_json::<Server>(&server_dir(paths, name)?.join(FILE))?
        .filter(|s| s.name == name)
        .ok_or_else(|| LauncherError::NotFound(format!("the server {name}")))
}

/// Every server on this PC, oldest first. One that can't be read is left out, not deleted.
pub fn list(paths: &AppPaths) -> Vec<Server> {
    let mut all: Vec<Server> = std::fs::read_dir(servers_dir(paths))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| load(paths, e.file_name().to_str()?).ok())
        .collect();
    all.sort_by_key(|s| s.created);
    all
}

pub fn save(paths: &AppPaths, server: &Server) -> Result<()> {
    write_json(&server_dir(paths, &server.name)?.join(FILE), server)
}

// ---------------------------------------------------------------------------
// Making one
// ---------------------------------------------------------------------------

/// The newest build Paper calls stable, else its newest: `(url, sha256, size, name)`.
fn paper_file(builds: &Value) -> Option<(String, String, u64)> {
    let builds = builds.as_array()?;
    let build = builds.iter().find(|b| b["channel"] == "STABLE").or(builds.first())?;
    let file = &build["downloads"]["server:default"];
    let (url, sha) = (file["url"].as_str()?, file["checksums"]["sha256"].as_str()?);
    (url.starts_with("https://") && sha.len() == 64).then(|| (url.to_string(), sha.to_lowercase(), file["size"].as_u64().unwrap_or(0)))
}

async fn fetch(http: &reqwest::Client, spec: DownloadSpec, sink: ProgressSink) -> Result<()> {
    download_many(http.clone(), vec![spec], 1, "server", sink).await.map(|_| ())
}

async fn sha256_file(path: &Path) -> Result<String> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut hash = Sha256::new();
        std::io::copy(&mut std::fs::File::open(path)?, &mut hash)?;
        Ok(crate::core::download::to_hex(&hash.finalize()))
    })
    .await
    .map_err(|e| LauncherError::msg(e.to_string()))?
}

/// Puts the server's software in `dir`. `wanted`: the loader version an instance has.
async fn fetch_software(http: &reqwest::Client, paths: &AppPaths, dir: &Path, kind: Kind, version: &str, wanted: Option<&str>, sink: ProgressSink) -> Result<Software> {
    let versions = manifest::fetch_manifest(http, paths, false).await?;
    let summary = match manifest::find_version(&versions, version) {
        Ok(v) => v.clone(),
        // newer than the list kept on disk
        Err(_) => manifest::find_version(&manifest::fetch_manifest(http, paths, true).await?, version)?.clone(),
    };
    let details = manifest::fetch_version_json(http, paths, &summary).await?;
    let java = details.java_version.as_ref().map_or(17, |j| java::required_major(&j.component, j.major_version));
    let jar = dir.join("server.jar");
    let label = format!("Minecraft server {version}");
    let done = |loader_version: String, start: Vec<String>| Ok(Software { loader_version, java, start });
    let loader_version = match (kind.loader(), wanted) {
        (LoaderKind::Vanilla, _) => String::new(),
        (_, Some(v)) => v.to_string(),
        (k, None) => {
            let builds = loader::list_loader_versions(http, k, version).await?;
            let newest = builds.iter().find(|l| l.stable).or(builds.first());
            newest.ok_or_else(|| LauncherError::msg(format!("{} isn't available for Minecraft {version} yet.", kind.label())))?.version.clone()
        }
    };
    match kind {
        Kind::Vanilla => {
            let file = details.downloads.get("server").ok_or_else(|| LauncherError::msg(format!("Minecraft {version} has no server.")))?;
            let spec = DownloadSpec::new(&file.url, &jar).with_sha1(&file.sha1).with_size(file.size).with_label(label);
            fetch(http, spec, sink).await?;
            done(loader_version, server_jar())
        }
        Kind::Paper => {
            let builds: Value = get_json(http, &format!("https://fill.papermc.io/v3/projects/paper/versions/{version}/builds"))
                .await
                .map_err(|_| LauncherError::msg(format!("Paper isn't available for Minecraft {version} yet.")))?;
            let (url, sha, size) = paper_file(&builds).ok_or_else(|| LauncherError::msg(format!("Paper isn't available for Minecraft {version} yet.")))?;
            fetch(http, DownloadSpec::new(url, &jar).with_size(size).with_label(format!("Paper {version}")), sink).await?;
            if sha256_file(&jar).await? != sha {
                let _ = std::fs::remove_file(&jar);
                return Err(LauncherError::msg("Paper's download was damaged. Try again."));
            }
            done(loader_version, server_jar())
        }
        Kind::Forge | Kind::NeoForge => {
            loader::validate_version("Forge version", &loader_version)?;
            let java = java_for(http, paths, java, sink.clone()).await?;
            loader::install_server(http, paths, kind.loader(), version, &loader_version, Path::new(&java.path), dir, &sink).await?;
            let start = crate::core::server_pack::forge_start(dir)?;
            done(loader_version, start)
        }
        Kind::Fabric => {
            loader::validate_version("Fabric version", &loader_version)?;
            let installers: Vec<Value> = get_json(http, "https://meta.fabricmc.net/v2/versions/installer").await?;
            let installer = installers.iter().find(|i| i["stable"] == true).and_then(|i| i["version"].as_str()).ok_or_else(|| LauncherError::msg("Fabric's site didn't answer as expected."))?;
            loader::validate_version("Fabric installer", installer)?;
            let url = format!("https://meta.fabricmc.net/v2/versions/loader/{version}/{loader_version}/{installer}/server/jar");
            fetch(http, DownloadSpec::new(url, &jar).with_label(format!("Fabric {version}")), sink).await?;
            done(loader_version, server_jar())
        }
    }
}

/// Everything that would stop [`create`], before anything is asked of anyone.
pub fn check(paths: &AppPaths, new: &NewServer) -> Result<PathBuf> {
    let dir = server_dir(paths, &new.name)?;
    if !new.eula {
        return Err(LauncherError::msg("You need to agree to Minecraft's EULA to host a server."));
    }
    loader::validate_version("Minecraft version", &new.game_version)?;
    if !can_host(&new.game_version) {
        return Err(LauncherError::msg("Servers need Minecraft 1.18.2 or newer: older ones have a security hole that lets players run code on your PC."));
    }
    if dir.exists() {
        return Err(LauncherError::msg("There's already a server with that name on this PC."));
    }
    Ok(dir)
}

/// Makes a server's folder with everything it needs. Nothing is left behind when it fails.
pub async fn create(http: &reqwest::Client, paths: &AppPaths, new: NewServer, sink: ProgressSink) -> Result<Server> {
    let dir = check(paths, &new)?;
    let port = free_port(&list(paths))?;
    let making = servers_dir(paths).join(format!(".{}.making", new.name));
    if making.exists() {
        std::fs::remove_dir_all(&making)?;
    }
    std::fs::create_dir_all(&making)?;
    let made = async {
        let wanted = new.pack.as_ref().and_then(|p| p.loader_version.as_deref());
        let software = fetch_software(http, paths, &making, new.kind, &new.game_version, wanted, sink).await?;
        let instance = match new.pack {
            Some(pack) => {
                let to = making.clone();
                tokio::task::spawn_blocking(move || crate::core::server_pack::copy(&pack.game_dir, &pack.mods, &to).map(|_| pack.from))
                    .await
                    .map_err(|e| LauncherError::msg(e.to_string()))?
                    .map(Some)?
            }
            None => None,
        };
        let server = Server {
            name: new.name,
            kind: new.kind,
            game_version: new.game_version,
            loader_version: software.loader_version,
            memory_mb: new.memory_mb.clamp(1024, 32 * 1024),
            port,
            java_major: software.java,
            start: software.start,
            instance,
            owner: new.owner,
            created: chrono::Utc::now(),
        };
        std::fs::write(making.join("eula.txt"), "# Agreed to in Orbit Launcher: https://aka.ms/MinecraftEULA\neula=true\n")?;
        write_json(&making.join("ops.json"), &json!([{ "uuid": dashed(&server.owner.uuid), "name": server.owner.name, "level": 4, "bypassesPlayerLimit": true }]))?;
        write_json(&making.join(FILE), &server)?;
        std::fs::rename(&making, &dir)?;
        Ok(server)
    }
    .await;
    if made.is_err() {
        let _ = std::fs::remove_dir_all(&making);
    }
    made
}

/// A port nothing on this PC uses, and no other server here either (it may be stopped right now).
fn free_port(others: &[Server]) -> Result<u16> {
    (25600..25700)
        .find(|p| others.iter().all(|s| s.port != *p) && is_free(*p))
        .ok_or_else(|| LauncherError::msg("No free port for a server on this PC."))
}

fn is_free(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
}

// ---------------------------------------------------------------------------
// Its settings
// ---------------------------------------------------------------------------

pub fn dashed(uuid: &str) -> String {
    let u: String = uuid.chars().filter(|c| *c != '-').collect::<String>().to_lowercase();
    if u.len() != 32 || !u.is_ascii() {
        return uuid.to_string();
    }
    format!("{}-{}-{}-{}-{}", &u[..8], &u[8..12], &u[12..16], &u[16..20], &u[20..])
}

/// `server.properties` with these values, everything else as the owner left it.
pub(crate) fn with_properties(text: &str, set: &[(&str, String)]) -> String {
    let mut left: BTreeMap<&str, &String> = set.iter().map(|(k, v)| (*k, v)).collect();
    let mut out = String::new();
    for line in text.lines() {
        let key = line.split(['=', ':']).next().unwrap_or("").trim();
        if !line.trim_start().starts_with(['#', '!']) && set.iter().any(|(k, _)| *k == key) {
            // a second line for the same setting would win over ours
            if let Some(value) = left.remove(key) {
                out.push_str(&format!("{key}={value}\n"));
            }
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    for (key, value) in left {
        out.push_str(&format!("{key}={value}\n"));
    }
    out
}

/// `server.properties` without these settings.
pub(crate) fn without(text: &str, keys: &[&str]) -> String {
    let gone = |l: &str| !l.trim_start().starts_with(['#', '!']) && keys.contains(&l.split(['=', ':']).next().unwrap_or("").trim());
    text.lines().filter(|l| !gone(l)).flat_map(|l| [l, "\n"]).collect()
}

/// What `java.util.Properties` reads back as `value`, in every Minecraft version: plain ASCII.
pub(crate) fn escaped(value: &str) -> String {
    let mut out = String::new();
    for (i, c) in value.chars().filter(|c| !c.is_control()).enumerate() {
        match c {
            '\\' => out.push_str("\\\\"),
            ' ' if i == 0 => out.push_str("\\ "),
            ' '..='~' => out.push(c),
            _ => c.encode_utf16(&mut [0; 2]).iter().for_each(|u| out.push_str(&format!("\\u{u:04X}"))),
        }
    }
    out
}

fn unescaped(value: &str) -> String {
    let (mut units, mut chars): (Vec<u16>, _) = (vec![], value.chars());
    while let Some(c) = chars.next() {
        let c = match c {
            '\\' => match chars.next() {
                Some('u') => {
                    units.extend(u16::from_str_radix(&chars.by_ref().take(4).collect::<String>(), 16).ok());
                    continue;
                }
                Some('n') => '\n',
                Some('t') => '\t',
                Some(c) => c,
                None => break,
            },
            c => c,
        };
        units.extend_from_slice(c.encode_utf16(&mut [0; 2]));
    }
    String::from_utf16_lossy(&units)
}

/// One setting from server.properties.
fn property(text: &str, key: &str) -> Option<String> {
    text.lines()
        .filter(|l| !l.trim_start().starts_with(['#', '!']))
        .filter_map(|l| l.split_once(['=', ':']))
        // the last one wins, as in Java
        .rfind(|(k, _)| k.trim() == key)
        .map(|(_, v)| unescaped(v.trim_start()))
}

fn settings_text(dir: &Path, server: &Server) -> Result<String> {
    match std::fs::read(dir.join("server.properties")) {
        Ok(b) => Ok(String::from_utf8_lossy(&b).into_owned()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(format!("motd={}\nmax-players=20\ndifficulty=normal\nview-distance=8\nsimulation-distance=6\n", server.name)),
        Err(e) => Err(e.into()),
    }
}

/// Looks up settings in a server's server.properties.
pub(crate) fn server_settings(dir: &Path, server: &Server) -> Result<impl Fn(&str) -> Option<String>> {
    let text = settings_text(dir, server)?;
    Ok(move |key: &str| property(&text, key))
}

/// One of four words, which an old file may have as a number.
pub(crate) fn one_of(value: Option<String>, all: [&str; 4], or: usize) -> String {
    let v = value.unwrap_or_default().trim().to_lowercase();
    all.iter().position(|a| *a == v).or(v.parse().ok().filter(|i| *i < 4)).map_or(all[or], |i| all[i]).to_string()
}

/// The settings the launcher shows by name. The rest are in the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rules {
    pub motd: String,
    pub max_players: u32,
    pub gamemode: String,
    pub difficulty: String,
    pub view_distance: u32,
    pub allow_flight: bool,
    /// None since Minecraft 1.21.9, where it's a game rule.
    pub pvp: Option<bool>,
}

pub const GAMEMODES: [&str; 4] = ["survival", "creative", "adventure", "spectator"];
pub const DIFFICULTIES: [&str; 4] = ["peaceful", "easy", "normal", "hard"];

pub fn at_least(version: &str, wanted: (u32, u32, u32)) -> bool {
    let mut parts = version.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    let mut next = || parts.next().unwrap_or(0);
    (next(), next(), next()) >= wanted
}

/// `world`: the folder of one that's stored, or "" for the one it plays.
pub fn rules(paths: &AppPaths, name: &str, world: &str) -> Result<Rules> {
    let server = load(paths, name)?;
    let dir = server_dir(paths, name)?;
    let found: Box<dyn Fn(&str) -> Option<String>> = if plays(&dir, world) {
        Box::new(server_settings(&dir, &server)?)
    } else {
        let all = server_worlds::settings(&dir, &server, world)?;
        Box::new(move |key| all.get(key).cloned())
    };
    let get = |key: &str| found(key).map(|v| v.trim().to_lowercase());
    let number = |key: &str, or: u32| get(key).and_then(|v| v.parse().ok()).unwrap_or(or);
    Ok(Rules {
        motd: found("motd").unwrap_or_else(|| "A Minecraft Server".into()),
        max_players: number("max-players", 20),
        gamemode: one_of(get("gamemode"), GAMEMODES, 0),
        difficulty: one_of(get("difficulty"), DIFFICULTIES, 1),
        view_distance: number("view-distance", 10),
        allow_flight: get("allow-flight").as_deref() == Some("true"),
        pvp: (!at_least(&server.game_version, (1, 21, 9))).then(|| get("pvp").as_deref() != Some("false")),
    })
}

fn plays(dir: &Path, world: &str) -> bool {
    world.is_empty() || world == level_name(dir)
}

/// Changes one of [`Rules`], under its name in server.properties. It counts from the next start.
pub fn set_rule(paths: &AppPaths, name: &str, world: &str, key: &str, value: &str) -> Result<()> {
    let number = |from: u32, to: u32| value.parse::<u32>().is_ok_and(|n| (from..=to).contains(&n));
    let fits = match key {
        "motd" => value.chars().count() <= 120,
        "max-players" => number(1, 1000),
        "view-distance" => number(3, 32),
        "gamemode" => GAMEMODES.contains(&value),
        "difficulty" => DIFFICULTIES.contains(&value),
        "allow-flight" | "pvp" => ["true", "false"].contains(&value),
        _ => false,
    };
    if !fits {
        return Err(LauncherError::msg("That setting can't be changed to that."));
    }
    let server = load(paths, name)?;
    let dir = server_dir(paths, name)?;
    if !plays(&dir, world) {
        return server_worlds::set(&dir, &server, world, key, value);
    }
    let text = with_properties(&settings_text(&dir, &server)?, &[(key, escaped(value))]);
    std::fs::write(dir.join("server.properties"), text)?;
    Ok(())
}

/// The folder its world is in ("world" unless the owner changed it).
pub fn level_name(dir: &Path) -> String {
    let text = std::fs::read(dir.join("server.properties")).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    property(&text, "level-name").filter(|l| !l.trim().is_empty()).unwrap_or_else(|| "world".into())
}

/// What keeps the server private, put back before every start whatever the file says.
fn write_settings(dir: &Path, server: &Server) -> Result<()> {
    let file = dir.join("server.properties");
    let old = settings_text(dir, server)?;
    let on = || "true".to_string();
    let off = || "false".to_string();
    let set = [
        ("server-ip", "127.0.0.1".to_string()),
        ("server-port", server.port.to_string()),
        ("online-mode", on()),
        ("white-list", on()),
        ("enforce-whitelist", on()),
        ("enable-rcon", off()),
        ("enable-query", off()),
        ("prevent-proxy-connections", off()),
    ];
    std::fs::write(file, with_properties(&old, &set))?;
    Ok(())
}

pub fn same_player(a: &str, b: &str) -> bool {
    dashed(a) == dashed(b)
}

/// Who was on the whitelist last, for when the hosting server can't be asked.
pub fn last_members(paths: &AppPaths, server: &Server) -> Vec<Person> {
    let read = || read_json::<Vec<Person>>(&server_dir(paths, &server.name).ok()?.join("whitelist.json")).ok()?;
    read().unwrap_or_default().into_iter().filter(|p| !same_player(&p.uuid, &server.owner.uuid)).collect()
}

/// The owner and the members, and nobody else.
pub fn write_whitelist(paths: &AppPaths, server: &Server, members: &[Person]) -> Result<()> {
    let mut seen = BTreeSet::new();
    let people: Vec<Value> = std::iter::once(&server.owner)
        .chain(members)
        .filter(|p| seen.insert(dashed(&p.uuid)))
        .map(|p| json!({ "uuid": dashed(&p.uuid), "name": p.name }))
        .collect();
    write_json(&server_dir(paths, &server.name)?.join("whitelist.json"), &people)
}

// ---------------------------------------------------------------------------
// Running
// ---------------------------------------------------------------------------

/// `(event, payload)`: `hosting://state` `{ name, state, why? }`, `hosting://log` `{ name, line }`, `hosting://players` `{ name, players }`,
/// `hosting://whitelist` `{ name, player, added }` when someone changed it with Minecraft's own command.
pub type Events = Arc<dyn Fn(&str, Value) + Send + Sync>;

struct Run {
    state: Mutex<State>,
    log: Mutex<VecDeque<String>>,
    players: Mutex<BTreeSet<String>>,
    stdin: tokio::sync::Mutex<Option<tokio::process::ChildStdin>>,
    kill: Mutex<Option<oneshot::Sender<()>>>,
    /// Told each time the server says the world is saved.
    saved: tokio::sync::Notify,
    /// True once the process has ended.
    ended: watch::Receiver<bool>,
}

#[derive(Default)]
pub struct Hosting {
    runs: Mutex<HashMap<String, Arc<Run>>>,
}

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// "[12:00:01] [Server thread/INFO]: Steve joined the game", with "System chat: " before the name since Minecraft 26:
/// who, and whether they came. Chat starts with "<", so nobody can say it for someone else.
fn came_or_went(line: &str) -> Option<(&str, bool)> {
    let said = line.split_once("]: ").map_or(line, |(_, s)| s).trim_end();
    let said = said.strip_prefix("System chat: ").unwrap_or(said);
    let (who, came) = match (said.strip_suffix(" joined the game"), said.strip_suffix(" left the game")) {
        (Some(w), _) => (w, true),
        (_, Some(w)) => (w, false),
        _ => return None,
    };
    is_player(who).then_some((who, came))
}

/// "Added Steve to the whitelist", said to the console or, for an operator in the game, "[Bob: Added Steve to the
/// whitelist]": who, and whether they were added. `/say` gives "[Bob] ...", so it can't pass for this.
fn whitelisted(line: &str) -> Option<(&str, bool)> {
    let said = line.split_once("]: ").map_or(line, |(_, s)| s).trim_end();
    let said = said.strip_prefix("System chat: ").unwrap_or(said);
    let said = match said.strip_prefix('[').and_then(|s| s.strip_suffix(']')).and_then(|s| s.split_once(": ")) {
        Some((by, s)) if is_player(by) => s,
        _ => said,
    };
    let added = said.strip_prefix("Added ").and_then(|s| s.strip_suffix(" to the whitelist")).map(|w| (w, true));
    let who = added.or_else(|| said.strip_prefix("Removed ").and_then(|s| s.strip_suffix(" from the whitelist")).map(|w| (w, false)));
    who.filter(|(w, _)| is_player(w))
}

fn is_player(name: &str) -> bool {
    (1..=16).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// "Done (12.3s)! For help, type "help"": players can join from here on.
fn is_ready(line: &str) -> bool {
    line.split_once("]: ").is_some_and(|(_, s)| s.starts_with("Done (") && s.contains("For help"))
}

/// "Saved the game", the answer to `save-all`.
fn is_saved(line: &str) -> bool {
    line.split_once("]: ").is_some_and(|(_, s)| s.strip_prefix("System chat: ").unwrap_or(s).trim_end() == "Saved the game")
}

impl Hosting {
    fn run(&self, name: &str) -> Option<Arc<Run>> {
        locked(&self.runs).get(name).cloned()
    }

    pub fn state(&self, name: &str) -> State {
        self.run(name).map_or(State::Stopped, |r| *locked(&r.state))
    }

    pub fn log(&self, name: &str) -> Vec<String> {
        self.run(name).map(|r| locked(&r.log).iter().cloned().collect()).unwrap_or_default()
    }

    pub fn players(&self, name: &str) -> Vec<String> {
        self.run(name).map(|r| locked(&r.players).iter().cloned().collect()).unwrap_or_default()
    }

    pub fn is_running(&self, name: &str) -> bool {
        self.state(name) != State::Stopped
    }

    /// Turns true when the server has ended; the tunnel closes with it.
    pub fn ended(&self, name: &str) -> Option<watch::Receiver<bool>> {
        self.run(name).map(|r| r.ended.clone())
    }

    pub async fn start(&self, http: &reqwest::Client, paths: &AppPaths, name: &str, members: &[Person], events: Events, sink: ProgressSink) -> Result<Server> {
        let mut server = load(paths, name)?;
        let dir = server_dir(paths, name)?;
        let (ended_tx, ended) = watch::channel(false);
        let (kill, killed) = oneshot::channel();
        let run = Arc::new(Run {
            state: Mutex::new(State::Starting),
            log: Default::default(),
            players: Default::default(),
            stdin: Default::default(),
            kill: Mutex::new(Some(kill)),
            saved: Default::default(),
            ended,
        });
        {
            let mut runs = locked(&self.runs);
            if runs.get(name).is_some_and(|r| *locked(&r.state) != State::Stopped) {
                return Err(LauncherError::msg("This server is already running."));
            }
            runs.insert(name.to_string(), run.clone());
        }
        events("hosting://state", json!({ "name": name, "state": State::Starting }));
        let started = async {
            let java = java_for(http, paths, server.java_major, sink).await?;
            // another program may have taken its port since; nobody but the tunnel knows it, so any will do
            if !is_free(server.port) {
                server.port = free_port(&list(paths))?;
                save(paths, &server)?;
            }
            write_settings(&dir, &server)?;
            write_whitelist(paths, &server, members)?;
            let mut command = tokio::process::Command::new(&java.path);
            command.arg("-Xms512M").arg(format!("-Xmx{}M", server.memory_mb));
            if java.major >= 11 {
                // see core::launch: CVE-2026-114938
                command.arg("-XX:-UseBASE64Intrinsics");
            }
            // headless: some mods open a window and wait for a click
            command.args(["-Dfile.encoding=UTF-8", "-Djava.awt.headless=true"]).args(&server.start).current_dir(&dir);
            command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
            crate::core::no_console(&mut command);
            let child = command.spawn().map_err(|e| LauncherError::msg(format!("The server couldn't start: {e}")))?;
            #[cfg(windows)]
            job::hold(&child);
            Ok::<_, LauncherError>(child)
        }
        .await;
        let mut child = match started {
            Ok(c) => c,
            Err(e) => {
                *locked(&run.state) = State::Stopped;
                let _ = ended_tx.send(true);
                events("hosting://state", json!({ "name": name, "state": State::Stopped, "why": e.to_string() }));
                return Err(e);
            }
        };
        *run.stdin.lock().await = child.stdin.take();
        let out = read_lines(child.stdout.take(), run.clone(), name.to_string(), events.clone());
        let err = read_lines(child.stderr.take(), run.clone(), name.to_string(), events.clone());
        let name = name.to_string();
        tokio::spawn(async move {
            let status = tokio::select! {
                s = child.wait() => s,
                Ok(()) = killed => {
                    let _ = child.start_kill();
                    child.wait().await
                }
            };
            let _ = tokio::join!(out, err);
            let asked = *locked(&run.state) == State::Stopping;
            let blamed = if *locked(&run.state) == State::Starting { crate::core::server_pack::blame(&locked(&run.log).iter().cloned().collect::<Vec<_>>()) } else { None };
            *locked(&run.state) = State::Stopped;
            locked(&run.players).clear();
            *run.stdin.lock().await = None;
            let _ = ended_tx.send(true);
            let why = (!asked).then(|| match status {
                _ if blamed.is_some() => format!("{} kept the server from starting. Take it out of the server's mods folder, then try again.", blamed.unwrap_or_default()),
                Ok(s) if s.success() => "The server stopped.".to_string(),
                _ => "The server stopped because of a problem. Its console shows what happened.".to_string(),
            });
            events("hosting://state", json!({ "name": name, "state": State::Stopped, "why": why }));
        });
        Ok(server)
    }

    /// Types a command into the server's console.
    pub async fn say(&self, name: &str, command: &str) -> Result<()> {
        let command = command.trim().trim_start_matches('/');
        if command.is_empty() || command.len() > 1000 || command.contains(['\n', '\r']) {
            return Err(LauncherError::msg("That isn't a command."));
        }
        let run = self.run(name).ok_or_else(|| LauncherError::msg("The server isn't running."))?;
        let mut stdin = run.stdin.lock().await;
        let pipe = stdin.as_mut().ok_or_else(|| LauncherError::msg("The server isn't running."))?;
        pipe.write_all(format!("{command}\n").as_bytes()).await?;
        pipe.flush().await?;
        Ok(())
    }

    /// Saves the world and ends the server. Returns once it's gone.
    pub async fn stop(&self, name: &str, events: &Events) {
        let Some(run) = self.run(name) else { return };
        {
            let mut state = locked(&run.state);
            if *state == State::Stopped {
                return;
            }
            *state = State::Stopping;
        }
        events("hosting://state", json!({ "name": name, "state": State::Stopping }));
        let _ = self.say(name, "stop").await;
        let mut ended = run.ended.clone();
        let gone = async { while !*ended.borrow() && ended.changed().await.is_ok() {} };
        if tokio::time::timeout(STOP_WAIT, gone).await.is_err() {
            log::warn!("hosting: {name} didn't stop in time, ending it");
            if let Some(kill) = locked(&run.kill).take() {
                let _ = kill.send(());
            }
            let mut ended = run.ended.clone();
            let _ = tokio::time::timeout(Duration::from_secs(5), async { while !*ended.borrow() && ended.changed().await.is_ok() {} }).await;
        }
    }

    /// Backs up its world into its `orbit-backups` folder. A running server saves first and holds still meanwhile; people can
    /// go on playing.
    pub async fn back_up(&self, paths: &AppPaths, name: &str) -> Result<Backup> {
        let dir = server_dir(paths, name)?;
        load(paths, name)?;
        let state = self.state(name);
        if !matches!(state, State::Stopped | State::Running) {
            return Err(LauncherError::msg("Wait until the server has started or stopped."));
        }
        let zip = || async {
            let dir = dir.clone();
            tokio::task::spawn_blocking(move || server_backup::create(&dir, &level_name(&dir))).await.map_err(|e| LauncherError::msg(e.to_string()))?
        };
        let made = match self.run(name).filter(|_| state == State::Running) {
            None => zip().await,
            Some(run) => {
                self.say(name, "save-off").await?;
                let made = async {
                    let saved = run.saved.notified();
                    tokio::pin!(saved);
                    saved.as_mut().enable();
                    self.say(name, "save-all flush").await?;
                    tokio::time::timeout(Duration::from_secs(120), saved).await.map_err(|_| LauncherError::msg("The server didn't say it saved the world, so nothing was backed up."))?;
                    zip().await
                }
                .await;
                // whatever happened, or the world would never be saved again
                if self.state(name) == State::Running {
                    self.say(name, "save-on").await?;
                }
                made
            }
        }?;
        // it wrote the world while it was being copied
        if self.state(name) != state {
            let _ = server_backup::remove(&dir, &made.name);
            return Err(LauncherError::msg("The server started or stopped during the backup, so it wasn't kept. Back it up again."));
        }
        Ok(made)
    }

    pub fn running(&self) -> Vec<String> {
        locked(&self.runs).iter().filter(|(_, r)| *locked(&r.state) != State::Stopped).map(|(n, _)| n.clone()).collect()
    }

    /// Before the launcher closes.
    pub async fn stop_all(&self, events: &Events) {
        futures::future::join_all(self.running().iter().map(|n| self.stop(n, events))).await;
    }

    /// Deletes a stopped server's folder, world and all. Ask first: it can't be undone.
    pub fn delete(&self, paths: &AppPaths, name: &str) -> Result<()> {
        let dir = server_dir(paths, name)?;
        load(paths, name)?;
        if self.state(name) != State::Stopped {
            return Err(LauncherError::msg("Stop the server first."));
        }
        std::fs::remove_dir_all(dir)?;
        locked(&self.runs).remove(name);
        Ok(())
    }
}

/// The very Java the version asks for: Paper refuses to start on ones newer than it knows.
async fn java_for(http: &reqwest::Client, paths: &AppPaths, major: u32, sink: ProgressSink) -> Result<java::JavaRuntime> {
    if let Some(found) = java::list(paths).await.into_iter().find(|j| j.major == major) {
        return Ok(found);
    }
    java::install(http, paths, major, sink).await
}

fn read_lines(from: Option<impl tokio::io::AsyncRead + Unpin + Send + 'static>, run: Arc<Run>, name: String, events: Events) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let Some(from) = from else { return };
        let mut from = BufReader::new(from);
        let mut raw = Vec::new();
        while matches!(from.read_until(b'\n', &mut raw).await, Ok(n) if n > 0) {
            let line: String = String::from_utf8_lossy(&raw).trim_end().chars().take(2000).collect();
            raw.clear();
            if is_ready(&line) {
                let mut state = locked(&run.state);
                if *state == State::Starting {
                    *state = State::Running;
                    drop(state);
                    events("hosting://state", json!({ "name": name, "state": State::Running }));
                }
            }
            if is_saved(&line) {
                run.saved.notify_waiters();
            }
            if let Some((who, added)) = whitelisted(&line) {
                events("hosting://whitelist", json!({ "name": name, "player": who, "added": added }));
            }
            if let Some((who, came)) = came_or_went(&line) {
                let now: Vec<String> = {
                    let mut players = locked(&run.players);
                    if came {
                        players.insert(who.to_string());
                    } else {
                        players.remove(who);
                    }
                    players.iter().cloned().collect()
                };
                events("hosting://players", json!({ "name": name, "players": now }));
            }
            {
                let mut log = locked(&run.log);
                if log.len() == LOG_LINES {
                    log.pop_front();
                }
                log.push_back(line.clone());
            }
            events("hosting://log", json!({ "name": name, "line": line }));
        }
    })
}

/// If the launcher itself crashes, Windows ends its servers with it. Left alone, one would go on with nobody able to reach
/// its console, holding the world and the port.
#[cfg(windows)]
mod job {
    use std::ffi::c_void;
    use std::sync::OnceLock;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(job: *mut c_void, class: i32, info: *const c_void, size: u32) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
    }

    /// JOBOBJECT_EXTENDED_LIMIT_INFORMATION (64-bit): 144 bytes, the limit flags at 16.
    #[repr(C, align(8))]
    struct Limits([u8; 144]);

    const EXTENDED_LIMITS: i32 = 9;
    const KILL_ON_JOB_CLOSE: u32 = 0x2000;

    pub fn hold(child: &tokio::process::Child) {
        static JOB: OnceLock<usize> = OnceLock::new();
        if cfg!(not(target_pointer_width = "64")) {
            return;
        }
        let job = *JOB.get_or_init(|| {
            let mut limits = Limits([0; 144]);
            limits.0[16..20].copy_from_slice(&KILL_ON_JOB_CLOSE.to_le_bytes());
            // Safety: plain Win32 calls with a buffer of the documented size. The handle stays open for good on purpose.
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() || SetInformationJobObject(job, EXTENDED_LIMITS, limits.0.as_ptr().cast(), 144) == 0 {
                    return 0;
                }
                job as usize
            }
        });
        let Some(process) = child.raw_handle().filter(|_| job != 0) else { return };
        // Safety: both handles are open: the child hasn't been waited on yet.
        if unsafe { AssignProcessToJobObject(job as *mut c_void, process.cast()) } == 0 {
            log::warn!("hosting: the server isn't tied to the launcher: {}", std::io::Error::last_os_error());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for good in ["bob", "steves-smp", "a1b2", &"a".repeat(24)] {
            assert!(valid_name(good), "{good}");
        }
        for bad in ["", "ab", "Bob", "a--b", "-ab", "ab-", "a.b", "a b", "../x", "con", "com1", "émile", &"a".repeat(25)] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn nothing_with_log4shell() {
        for good in ["1.18.2", "1.19", "1.21.11", "26.1", "26.4.1"] {
            assert!(can_host(good), "{good}");
        }
        for bad in ["1.18.1", "1.18", "1.16.5", "1.7.10", "1.12.2", "24w14a", "1.21-rc1", "1.20.5-pre1", "", "x"] {
            assert!(!can_host(bad), "{bad}");
        }
    }

    #[test]
    fn private_settings_always_win() {
        let old = "#Minecraft server properties\r\nonline-mode=false\r\nmotd=Hi = there\r\nserver-ip=\r\nonline-mode=false\r\n#white-list=x\r\nwhite-list : false\r\n";
        let new = with_properties(old, &[("online-mode", "true".into()), ("server-ip", "127.0.0.1".into()), ("white-list", "true".into()), ("enable-rcon", "false".into())]);
        assert_eq!(new, "#Minecraft server properties\nonline-mode=true\nmotd=Hi = there\nserver-ip=127.0.0.1\n#white-list=x\nwhite-list=true\nenable-rcon=false\n");
    }

    #[test]
    fn reads_the_console() {
        assert_eq!(came_or_went("[12:00:01] [Server thread/INFO]: Steve_1 joined the game"), Some(("Steve_1", true)));
        assert_eq!(came_or_went("[12:00:01 INFO]: Steve left the game"), Some(("Steve", false)));
        assert_eq!(came_or_went("[12:00:01] [Server thread/INFO]: System chat: Steve joined the game"), Some(("Steve", true)));
        assert_eq!(came_or_went("[12:00:01] [Server thread/INFO]: System chat: [Bob] Steve left the game"), None);
        assert_eq!(came_or_went("[12:00:01] [Server thread/INFO]: <Bob> Steve joined the game"), None);
        assert_eq!(came_or_went("[12:00:01] [Server thread/INFO]: [Bob] Steve joined the game"), None);
        for (said, who) in [
            ("System chat: Added Steve to the whitelist", Some(("Steve", true))),
            ("Removed Steve from the whitelist", Some(("Steve", false))),
            ("[Bob: Added Steve to the whitelist]", Some(("Steve", true))),
            ("System chat: [Bob: Removed Steve from the whitelist]", Some(("Steve", false))),
            ("<Bob> Added Steve to the whitelist", None),
            ("[Bob] Added Steve to the whitelist", None),
            ("[Not Secure] [Bob] x: Added Steve to the whitelist]", None),
            ("* Bob Added Steve to the whitelist", None),
            ("System chat: Reloaded the whitelist", None),
        ] {
            assert_eq!(whitelisted(&format!("[12:00:01] [Server thread/INFO]: {said}")), who, "{said}");
        }
        assert!(is_ready("[12:00:09] [Server thread/INFO]: Done (8.412s)! For help, type \"help\""));
        assert!(!is_ready("[12:00:09] [Server thread/INFO]: <Bob> Done (1s)! For help"));
    }

    #[test]
    fn game_settings() {
        let root = std::env::temp_dir().join(format!("orbit-rules-{}", std::process::id()));
        let paths = AppPaths::new(&root);
        let dir = root.join("servers/bobs");
        std::fs::create_dir_all(&dir).unwrap();
        let mut server: Server = serde_json::from_value(json!({ "name": "bobs", "kind": "paper", "gameVersion": "1.21.8", "memoryMb": 2048, "port": 25600, "javaMajor": 21,
            "owner": { "uuid": "b".repeat(32), "name": "Bob" }, "created": "2026-12-29T00:00:00Z" })).unwrap();
        save(&paths, &server).unwrap();
        let r = rules(&paths, "bobs", "").unwrap();
        assert_eq!((r.motd.as_str(), r.max_players, r.difficulty.as_str(), r.gamemode.as_str(), r.view_distance, r.pvp), ("bobs", 20, "normal", "survival", 8, Some(true)));
        for (motd, stored) in [("\u{a7}aHi = a\\b \u{1f600}", "motd=\\u00A7aHi = a\\\\b \\uD83D\\uDE00"), (" x", "motd=\\ x"), ("", "motd=")] {
            set_rule(&paths, "bobs", "", "motd", motd).unwrap();
            assert_eq!(rules(&paths, "bobs", "").unwrap().motd, motd);
            let text = std::fs::read_to_string(dir.join("server.properties")).unwrap();
            assert!(text.lines().any(|l| l == stored), "{stored} in {text}");
        }
        for (key, value) in [("max-players", "5"), ("gamemode", "creative"), ("difficulty", "hard"), ("view-distance", "12"), ("allow-flight", "true"), ("pvp", "false")] {
            set_rule(&paths, "bobs", "", key, value).unwrap();
        }
        let want = Rules { motd: String::new(), max_players: 5, gamemode: "creative".into(), difficulty: "hard".into(), view_distance: 12, allow_flight: true, pvp: Some(false) };
        assert_eq!(rules(&paths, "bobs", "").unwrap(), want);
        for (key, value) in [("max-players", "0"), ("max-players", "x"), ("gamemode", "god"), ("online-mode", "false"), ("server-ip", "0.0.0.0"), ("view-distance", "99"), ("pvp", "1")] {
            assert!(set_rule(&paths, "bobs", "", key, value).is_err(), "{key}={value}");
        }
        assert_eq!(rules(&paths, "bobs", "").unwrap(), want);
        server.game_version = "26.4.1".into();
        save(&paths, &server).unwrap();
        assert_eq!(rules(&paths, "bobs", "").unwrap().pvp, None);
        assert!(!at_least("1.21.8", (1, 21, 9)) && at_least("1.21.9", (1, 21, 9)) && at_least("26.1", (1, 21, 9)));
        std::fs::write(dir.join("server.properties"), "difficulty=3\ngamemode=1\nlevel-name=my\\ world\n").unwrap();
        let r = rules(&paths, "bobs", "").unwrap();
        assert_eq!((r.difficulty.as_str(), r.gamemode.as_str(), level_name(&dir).as_str()), ("hard", "creative", "my world"));
        assert!(is_saved("[12:00:01] [Server thread/INFO]: Saved the game") && is_saved("[12:00:01 INFO]: System chat: Saved the game") && !is_saved("[12:00:01 INFO]: <Bob> Saved the game"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn picks_a_stable_paper() {
        let file = |ch: &str, n: u32| json!({ "id": n, "channel": ch, "downloads": { "server:default": { "url": format!("https://x/{n}.jar"), "size": n, "checksums": { "sha256": "A".repeat(64) } } } });
        assert_eq!(paper_file(&json!([file("BETA", 9), file("STABLE", 8), file("STABLE", 7)])), Some(("https://x/8.jar".into(), "a".repeat(64), 8)));
        assert_eq!(paper_file(&json!([file("BETA", 9)])).unwrap().2, 9);
        assert_eq!(paper_file(&json!([])), None);
        assert_eq!(paper_file(&json!([{ "downloads": {} }])), None);
    }

    #[test]
    fn whitelist_has_the_owner_and_members_once() {
        let root = std::env::temp_dir().join(format!("orbit-hosting-{}", std::process::id()));
        let paths = AppPaths::new(&root);
        std::fs::create_dir_all(root.join("servers/bobs")).unwrap();
        let p = |n: &str, c: char| Person { uuid: c.to_string().repeat(32), name: n.into() };
        let server = Server { name: "bobs".into(), kind: Kind::Paper, game_version: "1.21.11".into(), loader_version: String::new(), memory_mb: 2048, port: 25600, java_major: 21, start: server_jar(), instance: None, owner: p("Bob", 'b'), created: chrono::Utc::now() };
        save(&paths, &server).unwrap();
        write_whitelist(&paths, &server, &[p("Amy", 'a'), p("Bob", 'b')]).unwrap();
        let list_: Value = read_json(&root.join("servers/bobs/whitelist.json")).unwrap().unwrap();
        assert_eq!(list_, json!([{ "uuid": "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb", "name": "Bob" }, { "uuid": "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa", "name": "Amy" }]));
        write_settings(&root.join("servers/bobs"), &server).unwrap();
        let text = std::fs::read_to_string(root.join("servers/bobs/server.properties")).unwrap();
        for line in ["server-ip=127.0.0.1", "online-mode=true", "white-list=true", "enforce-whitelist=true", "enable-rcon=false", "motd=bobs"] {
            assert!(text.lines().any(|l| l == line), "{line} in {text}");
        }
        assert_eq!(list(&paths).len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A real server from start to stop. Needs `ORBIT_TEST_DIR` (kept between runs), `ORBIT_TEST_SERVER` like
    /// `paper 1.21.11`, and `ORBIT_TEST_EULA=yes` from someone who agrees to Minecraft's EULA.
    #[tokio::test]
    #[ignore]
    async fn runs_a_real_server() {
        let paths = AppPaths::new(std::env::var("ORBIT_TEST_DIR").unwrap());
        paths.ensure().unwrap();
        let http = reqwest::Client::builder().user_agent(crate::USER_AGENT).build().unwrap();
        let what = std::env::var("ORBIT_TEST_SERVER").unwrap();
        let (kind, version) = what.split_once(' ').unwrap();
        let kind: Kind = serde_json::from_value(json!(kind)).unwrap();
        let name = what.replace([' ', '.'], "-");
        let owner = Person { uuid: "b".repeat(32), name: "Bob".into() };
        if load(&paths, &name).is_err() {
            let new = NewServer { name: name.clone(), kind, game_version: version.into(), memory_mb: 2048, owner, eula: std::env::var("ORBIT_TEST_EULA").as_deref() == Ok("yes"), pack: None };
            create(&http, &paths, new, crate::core::download::silent()).await.unwrap();
        }
        let hosting = Hosting::default();
        let events: Events = Arc::new(|event, v| println!("{event} {v}"));
        let at = std::time::Instant::now();
        let server = hosting.start(&http, &paths, &name, &[], events.clone(), crate::core::download::silent()).await.unwrap();
        while hosting.state(&name) == State::Starting && at.elapsed().as_secs() < 240 {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert_eq!(hosting.state(&name), State::Running);
        println!(">> {what} ready after {:.1} s on Java {}", at.elapsed().as_secs_f32(), server.java_major);
        hosting.say(&name, "whitelist list").await.unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(hosting.log(&name).iter().any(|l| l.contains("Bob")), "the owner is on the whitelist");
        assert!(std::net::TcpStream::connect(("127.0.0.1", server.port)).is_ok());
        let at = std::time::Instant::now();
        let backup = hosting.back_up(&paths, &name).await.unwrap();
        println!(">> {what} backed up while running in {:.1} s: {} bytes", at.elapsed().as_secs_f32(), backup.size);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(hosting.log(&name).iter().any(|l| l.contains("saving is now enabled")), "it saves again");
        let at = std::time::Instant::now();
        hosting.stop_all(&events).await;
        assert_eq!(hosting.state(&name), State::Stopped);
        println!(">> {what} stopped after {:.1} s", at.elapsed().as_secs_f32());
        assert!(hosting.log(&name).iter().any(|l| l.contains("Saving worlds") || l.contains("Saving chunks")));
        let dir = server_dir(&paths, &name).unwrap();
        std::fs::write(dir.join("world/not-in-the-backup.txt"), "").unwrap();
        assert!(server_backup::restore(&dir, &backup.name).unwrap().is_some());
        assert!(dir.join("world/level.dat").exists() && !dir.join("world/not-in-the-backup.txt").exists());

        // its first world, brought in again as a copy; then a new flat one; then back
        let copied = server_worlds::bring_in(&dir, &server, "Copy", &dir.join("world")).unwrap();
        let new = server_worlds::NewWorld { name: format!("Flat {}", std::process::id()), seed: "orbit".into(), kind: 1, gamemode: "creative".into(), difficulty: "peaceful".into() };
        let flat = server_worlds::add(&dir, &server, new).unwrap();
        for (world, mode) in [(copied.as_str(), "Survival"), (flat.as_str(), "Creative"), ("world", "Survival")] {
            let at = std::time::Instant::now();
            server_worlds::swap(&dir, &server, world).unwrap();
            hosting.start(&http, &paths, &name, &[], events.clone(), crate::core::download::silent()).await.unwrap();
            while hosting.state(&name) == State::Starting && at.elapsed().as_secs() < 240 {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            assert_eq!(hosting.state(&name), State::Running, "{world}");
            println!(">> {what} plays {world} after {:.1} s", at.elapsed().as_secs_f32());
            hosting.say(&name, "seed").await.unwrap();
            hosting.say(&name, "difficulty").await.unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
            println!("{}", hosting.log(&name).iter().filter(|l| ["Preparing level", "Seed", "difficulty", "ERROR", "game type"].iter().any(|w| l.contains(w))).cloned().collect::<Vec<_>>().join("\n"));
            assert_eq!(rules(&paths, &name, "").unwrap().gamemode, mode.to_lowercase());
            hosting.stop_all(&events).await;
            assert!(dir.join(world).join("level.dat").exists());
        }
        println!("{:?}", server_worlds::list(&dir, &server).unwrap());
    }
}
