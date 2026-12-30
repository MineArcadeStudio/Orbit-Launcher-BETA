//! Hosting a Minecraft server on this PC: the server itself is `core::hosting`, its address and members live on Orbit's
//! hosting server, and `core::tunnel` joins the two. Only the native launcher has this.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::Method;
use serde::Serialize;
use serde_json::{json, Value};

use crate::api::modrinth::ModrinthClient;
use crate::commands::auth::active_account;
use crate::core::auth::Account;
use crate::core::backups::Backup;
use crate::core::hosting::{self, Events, Kind, NewServer, Person, Server, State, DOMAIN};
use crate::core::paths::{read_json, write_json};
use crate::core::{scan, server_backup, server_pack, server_worlds};
use crate::core::tunnel::{self, Way};
use crate::error::{LauncherError, Result};
use crate::state::{AppState, Host};

const HOSTING_SERVER: &str = "https://hosting.minearcade.org";
const ORBIT_SITE: &str = "https://orbit.minearcade.org";

fn hosting_server() -> String {
    // Debug builds only: a local test server.
    #[cfg(debug_assertions)]
    if let Ok(server) = std::env::var("ORBIT_HOSTING_SERVER") {
        return server;
    }
    HOSTING_SERVER.to_string()
}

fn enc(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

async fn ask(state: &AppState, account: &Account, method: Method, path: &str) -> Result<Value> {
    state.social.request_at(&state.http, account, method, &hosting_server(), path).await
}

fn events(host: &Host) -> Events {
    let host = host.clone();
    Arc::new(move |event, payload| host.emit(event, payload))
}

/// `{ uuid: name }` from the hosting server.
fn people(members: &Value) -> Vec<Person> {
    members
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(uuid, name)| Some(Person { uuid: uuid.clone(), name: name.as_str()?.to_string() }))
        .collect()
}

fn text(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or("").to_string()
}

/// "Paper 1.21.11", or "Better MC, Forge 1.20.1" for one made from an instance. The version always comes last.
pub fn plays(server: &Server) -> String {
    let runs = format!("{} {}", server.kind.label(), server.game_version);
    // only what the hosting server takes, and room for the rest
    let pack: String = server.instance.iter().flat_map(|i| i.name.chars()).filter(|c| c.is_ascii_alphanumeric() || " .+'&:-".contains(*c)).take(36).collect();
    match pack.trim() {
        "" => runs,
        pack => format!("{pack}, {runs}"),
    }
}

/// One of your servers.
#[derive(Debug, Clone, Serialize)]
pub struct Mine {
    pub name: String,
    pub address: String,
    pub members: Vec<Person>,
    /// None: its address is yours, but it was made on another PC (or its folder is gone).
    pub here: Option<Server>,
    pub state: State,
    pub players: Vec<String>,
    /// False when another account on this PC made it.
    pub yours: bool,
}

/// A friend's server you're a member of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Joined {
    pub name: String,
    pub address: String,
    pub owner: Person,
    pub online: bool,
    pub plays: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Listing {
    pub own: Vec<Mine>,
    pub joined: Vec<Joined>,
    /// Why the hosting server couldn't be asked: `own` is then only what's on this PC.
    pub problem: Option<String>,
}

pub async fn hosting_list_with(state: &AppState) -> Listing {
    let account = active_account(state).await;
    let answer = match &account {
        Ok(account) => ask(state, account, Method::GET, "/servers").await,
        Err(_) => Err(LauncherError::msg("Sign in to host a server.")),
    };
    let (answer, problem) = match answer {
        Ok(a) => (a, None),
        Err(e) => (Value::Null, Some(e.to_string())),
    };
    let me = match &account {
        Ok(a) => Some(a.uuid.clone()),
        // the sign-in may just need the network; the servers here still belong to the active account
        Err(_) => state.accounts.read().await.active_account().map(|a| a.uuid.clone()),
    };
    merge(&answer, hosting::list(&state.paths), me.as_deref(), problem, |s| {
        (state.hosting.state(&s.name), state.hosting.players(&s.name), hosting::last_members(&state.paths, s))
    })
}

fn merge(answer: &Value, here: Vec<Server>, me: Option<&str>, problem: Option<String>, live: impl Fn(&Server) -> (State, Vec<String>, Vec<Person>)) -> Listing {
    let theirs: Vec<&Value> = answer["own"].as_array().into_iter().flatten().collect();
    let mut own: Vec<Mine> = here
        .into_iter()
        .map(|s| {
            let (state, players, last) = live(&s);
            let known = theirs.iter().find(|t| t["name"] == s.name.as_str());
            Mine {
                address: format!("{}.{DOMAIN}", s.name),
                members: known.map_or(last, |t| people(&t["members"])),
                yours: me.is_some_and(|me| hosting::same_player(me, &s.owner.uuid)),
                name: s.name.clone(),
                here: Some(s),
                state,
                players,
            }
        })
        .collect();
    for t in theirs {
        let name = text(t, "name");
        if hosting::valid_name(&name) && !own.iter().any(|o| o.name == name) {
            own.push(Mine { address: format!("{name}.{DOMAIN}"), members: people(&t["members"]), here: None, state: State::Stopped, players: vec![], yours: true, name });
        }
    }
    let joined = answer["joined"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| hosting::valid_name(&text(t, "name")))
        .map(|t| {
            let name = text(t, "name");
            Joined {
                address: format!("{name}.{DOMAIN}"),
                name,
                owner: Person { uuid: text(t, "owner"), name: text(t, "ownerName") },
                online: t["online"] == true,
                plays: text(t, "plays"),
            }
        })
        .collect();
    Listing { own, joined, problem }
}

pub struct CreateArgs {
    pub name: String,
    pub kind: Kind,
    pub game_version: String,
    pub memory_mb: u32,
    /// The player ticked that they agree to Minecraft's EULA.
    pub eula: bool,
    /// Make it from this instance: its version, loader, mods and settings.
    pub instance: Option<String>,
}

/// Mods only CurseForge's website hands out that the player hasn't fetched yet. Resource packs don't matter to a server.
fn incomplete(name: &str, missing: &[crate::core::instance::MissingFile]) -> Option<String> {
    let mods: Vec<&str> = missing.iter().filter(|f| f.project_type == "mod").map(|f| f.title.as_str()).collect();
    match mods.as_slice() {
        [] => None,
        [one] => Some(format!("{name} is missing {one}, which only CurseForge's website hands out.")),
        [one, rest @ ..] => Some(format!("{name} is missing {one} and {} more, which only CurseForge's website hands out.", rest.len())),
    }
}

/// What the player should know about a server made from an instance.
#[derive(Debug, Default)]
pub struct Notes {
    /// Mods left out because they only work for players.
    pub left: Vec<String>,
    pub missing: Option<String>,
}

/// The instance to copy from.
async fn pack(state: &AppState, id: &str, sink: crate::core::download::ProgressSink) -> Result<(hosting::Pack, Kind, String, Notes)> {
    let kind = Kind::of(state.instances.read().await.get(id)?.loader).ok_or_else(|| LauncherError::msg("Quilt instances can't be hosted yet."))?;
    // a pack that was never played may still lack files, and its server may not start without them
    let instance = crate::commands::modrinth::fetch_left_out(state, id, sink).await?;
    let missing = incomplete(&instance.name, &instance.missing_files);
    let game_dir = crate::core::instance::game_dir(&state.paths, &instance);
    let dir = game_dir.clone();
    // reading every mod takes a moment in a big pack
    let jars: Vec<(std::path::PathBuf, String, server_pack::About)> = tokio::task::spawn_blocking(move || {
        server_pack::jars(&dir).into_iter().map(|j| (scan::sha1_file(&j).unwrap_or_default(), server_pack::about(&j), j)).map(|(h, c, j)| (j, h, c)).collect()
    })
    .await
    .map_err(|e| LauncherError::msg(e.to_string()))?;
    let hashes: Vec<String> = jars.iter().filter(|(_, h, about)| !about.client_only && !h.is_empty()).map(|(_, h, _)| h.clone()).collect();
    let modrinth = ModrinthClient::new(state.http.clone(), state.modrinth_base().await);
    let versions = if hashes.is_empty() { Default::default() } else { modrinth.versions_from_hashes_batched(&hashes).await? };
    let ids: Vec<String> = versions.values().map(|v| v.project_id.clone()).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    let projects = modrinth.projects_batched(&ids).await;
    // a batch that failed is left out quietly; guessing would put players' mods on the server
    if projects.len() * 2 < ids.len() {
        return Err(LauncherError::msg("Modrinth can't say which mods work on a server right now. Try again in a minute."));
    }
    // files Modrinth doesn't have are often still there as a mod, under the mod's own id
    let unknown: Vec<String> = jars.iter().filter(|(_, h, a)| !a.client_only && !versions.contains_key(h)).map(|(_, _, a)| a.id.clone()).filter(|id| id.len() > 2).collect();
    let by_id: Vec<_> = modrinth.projects_batched(&unknown).await.into_iter().filter(|p| p.server_side.as_deref() == Some("unsupported")).collect();
    let players_only: Vec<String> = projects.into_iter().filter(|p| p.server_side.as_deref() == Some("unsupported")).map(|p| p.id).collect();
    let (mut mods, mut left) = (vec![], vec![]);
    let mut out: Vec<bool> = jars
        .iter()
        .map(|(_, hash, about)| match versions.get(hash) {
            _ if about.client_only => true,
            Some(v) => players_only.contains(&v.project_id),
            None => by_id.iter().any(|p| p.slug.eq_ignore_ascii_case(&about.id) && server_pack::same_mod(&p.title, &about.name)),
        })
        .collect();
    server_pack::settle(&jars.iter().map(|(_, _, a)| a.clone()).collect::<Vec<_>>(), &mut out);
    for ((jar, _, _), out) in jars.into_iter().zip(out) {
        if out {
            left.push(jar.file_name().unwrap_or_default().to_string_lossy().into_owned());
        } else {
            mods.push(jar);
        }
    }
    log::info!("hosting: {} mods from {id}, left out {}: {}", mods.len(), left.len(), left.join(", "));
    let from = hosting::FromInstance { id: instance.id.clone(), name: instance.name.clone() };
    Ok((hosting::Pack { from, loader_version: instance.loader_version.clone(), game_dir, mods }, kind, instance.game_version, Notes { left, missing }))
}

/// Takes the address, then makes the server. When the server can't be made the address is given back.
pub async fn hosting_create_with(host: &Host, state: &AppState, args: CreateArgs) -> Result<(Server, Notes)> {
    let account = active_account(state).await?;
    let (pack, kind, game_version, notes) = match &args.instance {
        Some(id) => pack(state, id, state.sink(host)).await.map(|(p, k, v, n)| (Some(p), k, v, n))?,
        None => (None, args.kind, args.game_version, Notes::default()),
    };
    let new = NewServer {
        name: args.name,
        kind,
        game_version,
        pack,
        memory_mb: args.memory_mb,
        owner: Person { uuid: account.uuid.clone(), name: account.username.clone() },
        eula: args.eula,
    };
    hosting::check(&state.paths, &new)?;
    let name = new.name.clone();
    ask(state, &account, Method::POST, &format!("/servers/create?name={}", enc(&name))).await?;
    match hosting::create(&state.http, &state.paths, new, state.sink(host)).await {
        Ok(server) => Ok((server, notes)),
        Err(error) => {
            if let Err(left) = ask(state, &account, Method::POST, &format!("/servers/delete?name={}", enc(&name))).await {
                log::warn!("hosting: {name}'s address couldn't be given back: {left}");
            }
            Err(error)
        }
    }
}

/// The active account, when it's the one that made this server.
async fn owner(state: &AppState, server: &Server) -> Result<Account> {
    let account = active_account(state).await?;
    if !hosting::same_player(&account.uuid, &server.owner.uuid) {
        return Err(LauncherError::msg(format!("{} made this server. Switch to that account first.", server.owner.name)));
    }
    Ok(account)
}

/// Friends are added as friends; the name lets the hosting server take anyone else, with or without Orbit.
fn add_path(server: &str, player: &Person) -> String {
    format!("/servers/members/add?name={}&player={}&guest={}", enc(server), enc(&hosting::dashed(&player.uuid)), enc(&player.name))
}

/// The hosting server doesn't know this address any more: takes it again, with the members it had. The world is
/// fine either way, so this never tells anyone to delete the server.
async fn claim_again(state: &AppState, account: &Account, server: &Server) -> Result<Vec<Person>> {
    let name = &server.name;
    ask(state, account, Method::POST, &format!("/servers/create?name={}", enc(name)))
        .await
        .map_err(|e| LauncherError::msg(format!("Couldn't get this server's address back. {e} Its world is safe in its folder.")))?;
    log::info!("hosting: took the address {name} again");
    let mut members = vec![];
    for person in hosting::last_members(&state.paths, server) {
        match ask(state, account, Method::POST, &add_path(name, &person)).await {
            Ok(_) => members.push(person),
            Err(error) => log::warn!("hosting: a member of {name} couldn't be added again: {error}"),
        }
    }
    Ok(members)
}

/// Starts the server and, once it's up, its tunnel. Comes back when the server's program is running; the events
/// `hosting://state` and `hosting://online` `{ name, online, why? }` say the rest.
pub async fn hosting_start_with(host: &Host, state: &Arc<AppState>, name: &str) -> Result<()> {
    let server = hosting::load(&state.paths, name)?;
    let account = owner(state, &server).await?;
    let members = match ask(state, &account, Method::GET, "/servers").await {
        Ok(a) => match a["own"].as_array().into_iter().flatten().find(|t| t["name"] == name) {
            Some(t) => people(&t["members"]),
            None => claim_again(state, &account, &server).await?,
        },
        // it runs without the tunnel until that's back
        Err(error) => {
            log::warn!("hosting: members of {name} as they were last: {error}");
            hosting::last_members(&state.paths, &server)
        }
    };
    let events = events(host);
    let server = state.hosting.start(&state.http, &state.paths, name, &members, events.clone(), state.sink(host)).await?;
    let Some(ended) = state.hosting.ended(name) else { return Ok(()) };
    let (state, name) = (state.clone(), name.to_string());
    tokio::spawn(tell_about_orbit(state.clone(), server.clone(), ended.clone()));
    tokio::spawn(async move {
        while state.hosting.state(&name) == State::Starting {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let path = format!("/servers/online?name={}&plays={}", enc(&name), enc(&plays(&server)));
        let way = || {
            let (state, server, path) = (state.clone(), server.clone(), path.clone());
            async move {
                let account = owner(&state, &server).await?;
                let v = ask(&state, &account, Method::POST, &path).await?;
                let port = v["port"].as_u64().and_then(|p| u16::try_from(p).ok()).unwrap_or(0);
                Ok(Way { host: text(&v, "host"), port, ticket: text(&v, "ticket") })
            }
        };
        let said = name.clone();
        tunnel::keep(server.port, ended, way, move |r| {
            events("hosting://online", json!({ "name": said, "online": r.is_ok(), "why": r.err() }));
        })
        .await;
    });
    Ok(())
}

pub async fn hosting_stop_with(host: &Host, state: &AppState, name: &str) {
    state.hosting.stop(name, &events(host)).await;
}

/// Before the launcher closes: every world is saved.
pub async fn hosting_stop_all_with(host: &Host, state: &AppState) {
    state.hosting.stop_all(&events(host)).await;
}

pub async fn hosting_restart_with(host: &Host, state: &Arc<AppState>, name: &str) -> Result<()> {
    hosting_stop_with(host, state, name).await;
    hosting_start_with(host, state, name).await
}

// ---------------------------------------------------------------------------
// Its world's backups
// ---------------------------------------------------------------------------

pub fn hosting_backups_with(state: &AppState, name: &str) -> Result<Vec<Backup>> {
    Ok(server_backup::list(&hosting::server_dir(&state.paths, name)?))
}

pub async fn hosting_back_up_with(state: &AppState, name: &str) -> Result<Backup> {
    state.hosting.back_up(&state.paths, name).await
}

/// Returns the backup made of the world it replaced.
pub async fn hosting_restore_with(state: &AppState, name: &str, file: &str) -> Result<Option<String>> {
    if state.hosting.is_running(name) {
        return Err(LauncherError::msg("Stop the server first."));
    }
    let dir = hosting::server_dir(&state.paths, name)?;
    let file = file.to_string();
    tokio::task::spawn_blocking(move || server_backup::restore(&dir, &file)).await.map_err(|e| LauncherError::msg(e.to_string()))?
}

pub fn hosting_backup_delete_with(state: &AppState, name: &str, file: &str) -> Result<()> {
    server_backup::remove(&hosting::server_dir(&state.paths, name)?, file)
}

// ---------------------------------------------------------------------------
// Its worlds
// ---------------------------------------------------------------------------

/// Plays another of its worlds. A running server is stopped for it and started again.
pub async fn hosting_swap_with(host: &Host, state: &Arc<AppState>, name: &str, world: &str) -> Result<()> {
    let (dir, server) = (hosting::server_dir(&state.paths, name)?, hosting::load(&state.paths, name)?);
    let running = state.hosting.is_running(name);
    if running {
        if !state.hosting.players(name).is_empty() {
            let _ = state.hosting.say(name, &format!("say Next world: {}. The server will be back in a minute.", server_worlds::name_of(&dir, world))).await;
            // time to read it
            tokio::time::sleep(Duration::from_secs(4)).await;
        }
        hosting_stop_with(host, state, name).await;
    }
    let swapped = server_worlds::swap(&dir, &server, world);
    if running {
        // with the old world if it didn't work
        let started = hosting_start_with(host, state, name).await;
        swapped.and(started)
    } else {
        swapped
    }
}

// ---------------------------------------------------------------------------
// People without Orbit
// ---------------------------------------------------------------------------

const TELL_EVERY: chrono::Duration = chrono::Duration::hours(5);
/// How often the players are looked at. A new one hears it once they've had a moment to arrive.
const TELL_LOOK: Duration = Duration::from_secs(20);

/// Who's on and hasn't been told in the last five hours. Names are kept in lower case.
fn due(on: &[String], told: &HashMap<String, DateTime<Utc>>, now: DateTime<Utc>) -> Vec<String> {
    on.iter().filter(|p| told.get(&p.to_lowercase()).is_none_or(|at| now - *at >= TELL_EVERY)).cloned().collect()
}

/// The console command for it. Only this player sees it.
fn tell(player: &str, version: &str) -> String {
    // 1.21.5 renamed the click's keys
    let new = hosting::at_least(version, (1, 21, 5));
    let click = if new { json!({ "action": "open_url", "url": ORBIT_SITE }) } else { json!({ "action": "open_url", "value": ORBIT_SITE }) };
    let mut link = json!({ "text": ORBIT_SITE.trim_start_matches("https://"), "color": "aqua", "underlined": true });
    link[if new { "click_event" } else { "clickEvent" }] = click;
    let text = json!(["", { "text": "This server is hosted with Orbit Launcher. You can host one for your friends too. Check it out: ", "color": "gray" }, link]);
    format!("tellraw {player} {text}")
}

/// Every five hours, tells the members who don't have Orbit about it, and nobody else. Ends with the server.
async fn tell_about_orbit(state: Arc<AppState>, server: Server, mut ended: tokio::sync::watch::Receiver<bool>) {
    let name = &server.name;
    // kept beside the server, so leaving and coming back or a restart doesn't bring it sooner
    let Ok(file) = hosting::server_dir(&state.paths, name).map(|d| d.join("orbit-told.json")) else { return };
    let mut told: HashMap<String, DateTime<Utc>> = read_json(&file).ok().flatten().unwrap_or_default();
    // who the hosting server was asked about, so friends who are on don't mean a question every time
    let mut asked: HashMap<String, std::time::Instant> = HashMap::new();
    loop {
        tokio::select! {
            _ = ended.wait_for(|e| *e) => return,
            _ = tokio::time::sleep(TELL_LOOK) => {}
        }
        let on = state.hosting.players(name);
        asked.retain(|p, _| on.contains(p));
        let waiting: Vec<String> = due(&on, &told, Utc::now())
            .into_iter()
            .filter(|p| !p.eq_ignore_ascii_case(&server.owner.name) && asked.get(p).is_none_or(|at| at.elapsed() > Duration::from_secs(600)))
            .collect();
        if waiting.is_empty() {
            continue;
        }
        let Ok(account) = owner(&state, &server).await else { continue };
        let outside: Vec<String> = match ask(&state, &account, Method::GET, &format!("/servers/members/outside?name={}", enc(name))).await {
            Ok(a) => a["outside"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(str::to_lowercase)).collect(),
            Err(error) => {
                log::warn!("hosting: can't tell who on {name} has Orbit: {error}");
                vec![]
            }
        };
        for player in waiting {
            asked.insert(player.clone(), std::time::Instant::now());
            if outside.contains(&player.to_lowercase()) && state.hosting.say(name, &tell(&player, &server.game_version)).await.is_ok() {
                told.insert(player.to_lowercase(), Utc::now());
                if let Err(error) = write_json(&file, &told) {
                    log::warn!("hosting: couldn't remember who heard about Orbit on {name}: {error}");
                }
            }
        }
    }
}

fn is_player_name(name: &str) -> bool {
    (1..=16).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Whose Minecraft name this is.
async fn find_player(http: &reqwest::Client, name: &str) -> Result<Person> {
    if !is_player_name(name) {
        return Err(LauncherError::msg("That isn't a Minecraft name."));
    }
    let answer = http.get(format!("https://api.mojang.com/users/profiles/minecraft/{name}")).timeout(Duration::from_secs(10)).send().await?;
    if matches!(answer.status().as_u16(), 204 | 404) {
        return Err(LauncherError::msg(format!("There's no Minecraft player called {name}.")));
    }
    let found: Value = answer.error_for_status()?.json().await?;
    let person = Person { uuid: hosting::dashed(&text(&found, "id")), name: text(&found, "name") };
    if person.uuid.len() != 36 || !is_player_name(&person.name) {
        return Err(LauncherError::msg("Minecraft's player list gave an odd answer. Try again in a minute."));
    }
    Ok(person)
}

/// Adds someone by their Minecraft name, with or without Orbit. Returns the name as they write it, too.
pub async fn hosting_add_by_name_with(state: &AppState, server: &str, player: &str) -> Result<(String, Vec<Person>)> {
    let person = find_player(&state.http, player.trim()).await?;
    let path = add_path(server, &person);
    Ok((person.name, change_members(state, server, &path).await?))
}

/// Adds a friend, or takes someone off. A running server lets them in or out at once.
pub async fn hosting_member_with(state: &AppState, name: &str, player: &str, add: bool) -> Result<Vec<Person>> {
    let what = if add { "add" } else { "remove" };
    change_members(state, name, &format!("/servers/members/{what}?name={}&player={}", enc(name), enc(&hosting::dashed(player)))).await
}

async fn change_members(state: &AppState, name: &str, path: &str) -> Result<Vec<Person>> {
    let here = hosting::load(&state.paths, name).ok();
    let account = match &here {
        Some(server) => owner(state, server).await?,
        None => active_account(state).await?,
    };
    let answer = ask(state, &account, Method::POST, path).await?;
    let members = people(&answer["members"]);
    if let Some(server) = here {
        hosting::write_whitelist(&state.paths, &server, &members)?;
        if state.hosting.is_running(name) {
            // the server puts out whoever isn't on the list any more
            state.hosting.say(name, "whitelist reload").await?;
        }
    }
    Ok(members)
}

/// Gives the address back and deletes the server's folder, world and all. Ask first: it can't be undone.
pub async fn hosting_delete_with(state: &AppState, name: &str) -> Result<()> {
    if state.hosting.is_running(name) {
        return Err(LauncherError::msg("Stop the server first."));
    }
    let here = hosting::load(&state.paths, name).ok();
    let account = match &here {
        Some(server) => owner(state, server).await?,
        None => active_account(state).await?,
    };
    let listed = ask(state, &account, Method::GET, "/servers").await?;
    if listed["own"].as_array().into_iter().flatten().any(|t| t["name"] == name) {
        ask(state, &account, Method::POST, &format!("/servers/delete?name={}", enc(name))).await?;
    }
    match here {
        Some(_) => state.hosting.delete(&state.paths, name),
        None => Ok(()),
    }
}

pub fn hosting_memory_with(state: &AppState, name: &str, memory_mb: u32) -> Result<()> {
    let mut server = hosting::load(&state.paths, name)?;
    server.memory_mb = memory_mb.clamp(1024, 32 * 1024);
    hosting::save(&state.paths, &server)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(name: &str, owner: char) -> Server {
        serde_json::from_value(json!({ "name": name, "kind": "paper", "gameVersion": "1.21.11", "memoryMb": 2048, "port": 25600, "javaMajor": 21,
            "owner": { "uuid": owner.to_string().repeat(32), "name": "Bob" }, "created": "2026-12-29T00:00:00Z" }))
        .unwrap()
    }

    #[test]
    fn puts_this_pc_and_the_hosting_server_together() {
        let amy = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
        let answer = json!({
            "own": [{ "name": "bobs", "members": { amy: "Amy" } }, { "name": "old-pc", "members": {} }, { "name": "../bad", "members": {} }],
            "joined": [{ "name": "amys", "address": "evil.example", "owner": amy, "ownerName": "Amy", "online": true, "plays": "Fabric 1.21.11" }]
        });
        let live = |_: &Server| (State::Running, vec!["Amy".to_string()], vec![]);
        let l = merge(&answer, vec![server("bobs", 'b'), server("others", 'c')], Some(&"b".repeat(32)), None, live);
        let names: Vec<_> = l.own.iter().map(|o| (o.name.as_str(), o.here.is_some(), o.yours, o.members.len())).collect();
        assert_eq!(names, [("bobs", true, true, 1), ("others", true, false, 0), ("old-pc", false, true, 0)]);
        // the address is made here, never taken from the answer
        assert_eq!((l.joined[0].address.as_str(), l.joined[0].online), ("amys.servers.minearcade.org", true));
        let off = merge(&Value::Null, vec![server("bobs", 'b')], None, Some("off".into()), live);
        assert_eq!((off.own.len(), off.own[0].yours, off.joined.len()), (1, false, 0));
        let mut s = server("bobs", 'b');
        assert_eq!(plays(&s), "Paper 1.21.11");
        s.instance = Some(hosting::FromInstance { id: "x".into(), name: "Better MC [FORGE] <3 \u{2744}".into() });
        assert_eq!(plays(&s), "Better MC FORGE 3, Paper 1.21.11");
    }

    #[test]
    fn tells_people_without_orbit_every_five_hours() {
        let now = Utc::now();
        let ago = |minutes| now - chrono::Duration::minutes(minutes);
        let told = HashMap::from([("eve".to_string(), ago(299)), ("dan".to_string(), ago(300))]);
        assert_eq!(due(&["Eve".into(), "Dan".into(), "New_1".into()], &told, now), ["Dan", "New_1"]);
        for (version, key, url) in [("1.20.1", "clickEvent", "value"), ("1.21.4", "clickEvent", "value"), ("1.21.5", "click_event", "url"), ("26.4.1", "click_event", "url")] {
            let said = tell("Eve", version);
            let text: Value = serde_json::from_str(said.strip_prefix("tellraw Eve ").unwrap()).unwrap();
            assert_eq!(text[2][key], json!({ "action": "open_url", url: ORBIT_SITE }), "{version}");
        }
        let path = add_path("bobs", &Person { uuid: "e".repeat(32), name: "Eve_1".into() });
        assert_eq!(path, "/servers/members/add?name=bobs&player=eeeeeeee-eeee-eeee-eeee-eeeeeeeeeeee&guest=Eve_1");
        assert!(is_player_name("Eve_1") && !is_player_name("") && !is_player_name("a b") && !is_player_name("../x") && !is_player_name(&"a".repeat(17)));
    }

    #[test]
    fn says_what_a_pack_still_needs() {
        let file = |title: &str, project_type: &str| crate::core::instance::MissingFile {
            project_id: "1".into(), version_id: "2".into(), title: title.into(), icon_url: None, project_type: project_type.into(),
            filename: "a.jar".into(), sha1: String::new(), size: 1, page: String::new(),
        };
        assert_eq!(incomplete("P", &[file("Pretty", "resourcepack")]), None);
        assert!(incomplete("P", &[file("Balm", "mod"), file("Pretty", "resourcepack")]).unwrap().starts_with("P is missing Balm, which"));
        assert!(incomplete("P", &[file("Balm", "mod"), file("FTB", "mod")]).unwrap().contains("Balm and 1 more"));
    }

    /// A real pack's server from start to stop. Needs `ORBIT_TEST_DIR` (a launcher data folder with the instance),
    /// `ORBIT_TEST_PACK` (its id), and `ORBIT_TEST_EULA=yes` from someone who agrees to Minecraft's EULA.
    #[tokio::test]
    #[ignore]
    async fn runs_a_real_pack() {
        let state = AppState::new(crate::core::paths::AppPaths::new(std::env::var("ORBIT_TEST_DIR").unwrap())).unwrap();
        let id = std::env::var("ORBIT_TEST_PACK").unwrap();
        let name = "pack-test";
        let at = std::time::Instant::now();
        if hosting::load(&state.paths, name).is_err() {
            let (pack, kind, game_version, Notes { left, missing }) = pack(&state, &id, crate::core::download::silent()).await.unwrap();
            println!(">> {} mods go on the server, {} left out: {}", pack.mods.len(), left.len(), left.join(", "));
            println!(">> {missing:?}");
            let new = NewServer {
                name: name.into(), kind, game_version, memory_mb: 4096, pack: Some(pack),
                owner: Person { uuid: "b".repeat(32), name: "Bob".into() },
                eula: std::env::var("ORBIT_TEST_EULA").as_deref() == Ok("yes"),
            };
            let made = hosting::create(&state.http, &state.paths, new, crate::core::download::silent()).await.unwrap();
            println!(">> made after {:.0} s: {} {:?}", at.elapsed().as_secs_f32(), plays(&made), made.start);
        }
        let events: Events = Arc::new(|event, v| println!("{event} {v}"));
        state.hosting.start(&state.http, &state.paths, name, &[], events.clone(), crate::core::download::silent()).await.unwrap();
        while state.hosting.state(name) == State::Starting && at.elapsed().as_secs() < 420 {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        println!(">> {:?} after {:.0} s", state.hosting.state(name), at.elapsed().as_secs_f32());
        assert_eq!(state.hosting.state(name), State::Running);
        state.hosting.stop_all(&events).await;
        assert_eq!(state.hosting.state(name), State::Stopped);
        println!(">> stopped cleanly");
    }
}
