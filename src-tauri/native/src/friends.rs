//! Friends: the sidebar on the Play page and the Friends page (friends, requests, blocks, chats, groups, GIFs,
//! Ask to join), the same friends server and Party Chat server as Orbit Client and the web launcher.
//! Party Chat's calls live in `friends/party.rs`, the GIF picture decoder in `friends/gif.rs`.
//!
//! Everything here runs on the UI thread: one `St` holds what the servers said, and `redraw` turns it into the
//! Social global (coalesced, so a burst of changes draws once).

mod gif;
pub mod party;
pub mod voice;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use orbit_launcher_lib::core::sealed::CANT_OPEN;
use orbit_launcher_lib::commands::{party as party_cmd, social};
use serde_json::{json, Value};
use slint::{ComponentHandle, Global, Image, Model, ModelRc, VecModel};

use crate::ctx::{self, App};
use crate::{AppWindow, ChatMsg, Friend, GifItem, GroupItem, Nav, Person, Social};

const SLOW: Duration = Duration::from_secs(15);
const FAST: Duration = Duration::from_secs(3);
const HISTORY: usize = 200;
const MAX_GROUP: usize = 8;
const FRIEND_MAX: usize = 256;
const GROUP_MAX: usize = 500;
/// How long an Ask to join (or its yes) stays open.
const JOIN_OPEN_MS: i64 = 15 * 60_000;

/// Ask to join, sent as chat messages the same way Orbit Client does.
const ASK: &str = "[join-ask]";
const DECLINE: &str = "[join-decline]";

/// Well-known public servers: the only ones named to friends (the same list as src/js/public-servers.js,
/// core/discord.rs and Orbit Client's PublicServers).
const PUBLIC_SERVERS: &[&str] = &[
    "hypixel.net", "minemen.club", "cubecraft.net", "wynncraft.com", "2b2t.org", "mineplex.com", "manacube.com",
    "pika-network.net", "jartexnetwork.com", "blocksmc.com", "minehut.com", "minehut.gg", "mccentral.org",
    "purpleprison.org", "lemoncloud.net", "herobrine.org", "oplegends.com", "extremecraft.net", "earthmc.net",
    "mineclub.com", "hoplite.gg", "universocraft.com", "gommehd.net", "invadedlands.net", "munchymc.com",
    "minearcade.org",
];

// ---------------------------------------------------------------- state

#[derive(Clone, Default)]
struct FriendData {
    uuid: String,
    name: String,
    online: bool,
    server: String,
}

#[derive(Clone)]
struct Msg {
    id: u64,
    from: String,
    text: String,
    /// ms since the epoch
    time: i64,
    /// It came end-to-end encrypted.
    sealed: bool,
}

#[derive(Clone, Default)]
struct GroupData {
    id: String,
    name: String,
    owner: String,
    members: Vec<(String, String)>,
    last: u64,
}

#[derive(Clone)]
struct GifInfo {
    still: String,
    w: f32,
    h: f32,
}

/// What a confirm sheet does on yes.
#[derive(Clone)]
enum Pending {
    Remove(String, String),
    Block(String, String),
    Leave(String, String),
    RemoveMember(String, String, String),
    /// A server's address and whose it is.
    Join(String, String),
    /// A safety code on show, to copy.
    Code(String),
}

#[derive(Default)]
struct St {
    /// The signed-in account (uuid as stored), whose friends these are.
    me: Option<String>,
    loaded: bool,
    error: String,
    last_message: u64,
    resyncing: bool,
    polling: bool,
    fast: bool,
    friends: Vec<FriendData>,
    incoming: Vec<(String, String)>,
    outgoing: Vec<(String, String)>,
    blocked: Vec<(String, String)>,
    /// Friends whose messages are end-to-end encrypted.
    encrypted: Vec<String>,
    chats: HashMap<String, Vec<Msg>>,
    unread: HashMap<String, i32>,
    groups: Vec<GroupData>,
    groups_loaded: bool,
    groups_error: String,
    group_chats: HashMap<String, Vec<Msg>>,
    group_have: HashMap<String, u64>,
    group_read: HashMap<String, u64>,
    /// Groups whose messages are end-to-end encrypted.
    group_encrypted: HashSet<String>,
    group_syncing: bool,
    group_again: bool,
    /// "friend" | "group" | ""
    sel_kind: String,
    sel_id: String,
    search: String,
    chat_key: String,
    chat_seq: i32,
    pending: Option<Pending>,
    picks: Vec<String>,
    // GIFs: id -> what it is (None: not available), pictures by id, and the picker.
    gif_known: HashMap<String, Option<GifInfo>>,
    gif_px: HashMap<String, Image>,
    gif_fetching: HashSet<String>,
    gif_lookup_busy: bool,
    gif_lookup_failed: Option<std::time::Instant>,
    gif_results: Vec<String>,
    gif_query: String,
    gif_next: i64,
    gif_busy: bool,
    gif_ask: u64,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
    static APP: RefCell<Option<Arc<App>>> = const { RefCell::new(None) };
    static HEADS: RefCell<HashMap<String, Image>> = RefCell::new(HashMap::new());
    static HEADS_ASKED: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    static DIRTY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static POLL_TIMER: slint::Timer = slint::Timer::default();
    static GIF_TIMER: slint::Timer = slint::Timer::default();
    static FRIENDS_MODEL: Rc<VecModel<Friend>> = Rc::new(VecModel::default());
}

fn st<R>(f: impl FnOnce(&mut St) -> R) -> R {
    ST.with(|s| f(&mut s.borrow_mut()))
}

fn app() -> Arc<App> {
    APP.with(|a| a.borrow().clone().expect("friends::init ran"))
}

// ---------------------------------------------------------------- small helpers

/// uuids with and without dashes, any case, compare equal.
fn same(a: &str, b: &str) -> bool {
    !a.is_empty() && a.replace('-', "").eq_ignore_ascii_case(&b.replace('-', ""))
}

fn is_me(uuid: &str) -> bool {
    st(|s| s.me.as_deref().map(|me| same(me, uuid)).unwrap_or(false))
}

fn enc(value: &str) -> String {
    // The same form encoding the backend's party_api path check accepts.
    let mut out = String::new();
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn s(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

fn name_or_uuid(v: &Value) -> String {
    let name = s(v, "name");
    if name.is_empty() {
        s(v, "uuid").chars().take(8).collect()
    } else {
        name
    }
}

fn people(v: &Value, key: &str) -> Vec<(String, String)> {
    v.get(key).and_then(Value::as_array).map(|a| a.iter().map(|p| (s(p, "uuid"), name_or_uuid(p))).collect()).unwrap_or_default()
}

/// The host to show for a server address (no port) when it's a well-known public server.
fn shown_server(address: &str) -> Option<String> {
    let mut host = address.trim().to_lowercase();
    if host.is_empty() || host.starts_with('[') {
        return None;
    }
    if let Some((h, port)) = host.rsplit_once(':') {
        if port.chars().all(|c| c.is_ascii_digit()) {
            host = h.to_string();
        }
    }
    let host = host.trim_end_matches('.').to_string();
    PUBLIC_SERVERS.iter().any(|k| host == *k || host.ends_with(&format!(".{k}"))).then_some(host)
}

fn on_server(f: &FriendData) -> bool {
    f.online && !["", "singleplayer", "launcher"].contains(&f.server.as_str())
}

fn joinable(f: &FriendData) -> bool {
    on_server(f) && valid_address(&f.server) && shown_server(&f.server).is_some()
}

fn status_of(f: &FriendData) -> String {
    if !f.online {
        return "Offline".into();
    }
    match f.server.as_str() {
        "" => "Online".into(),
        "singleplayer" => "In singleplayer".into(),
        "launcher" => "In Orbit Launcher".into(),
        other => match shown_server(other) {
            Some(host) => format!("Playing on {host}"),
            None => "Playing on a server".into(),
        },
    }
}

fn valid_address(a: &str) -> bool {
    !a.is_empty() && a.len() <= 100 && a.chars().all(|c| c.is_ascii_alphanumeric() || "._:[]-".contains(c))
}

fn invite_address(text: &str) -> Option<String> {
    let t = text.trim();
    let inner = t.strip_prefix("[join-invite:")?.strip_suffix(']')?;
    valid_address(inner).then(|| inner.to_string())
}

fn is_join_token(text: &str) -> bool {
    let t = text.trim();
    t == ASK || t == DECLINE || invite_address(t).is_some()
}

fn describe_join(text: &str, mine: bool) -> Option<&'static str> {
    let t = text.trim();
    if t == ASK {
        Some(if mine { "You asked to join" } else { "Asked to join you" })
    } else if t == DECLINE {
        Some(if mine { "You said not right now" } else { "Can't take you right now" })
    } else if invite_address(t).is_some() {
        Some(if mine { "You let them join" } else { "Let you join their server" })
    } else {
        None
    }
}

enum Join {
    Asked,
    Waiting,
    Invite(String),
}

/// Where Ask to join stands in a chat with a friend. An invite only counts as the answer to your own ask, so
/// nobody can send you to a server you never asked about.
fn join_state(messages: &[Msg]) -> Option<Join> {
    let mut tokens = messages.iter().rev().filter(|m| is_join_token(&m.text));
    let last = tokens.next()?;
    if chrono::Utc::now().timestamp_millis() - last.time >= JOIN_OPEN_MS {
        return None;
    }
    let mine = is_me(&last.from);
    if last.text.trim() == ASK {
        return Some(if mine { Join::Waiting } else { Join::Asked });
    }
    match invite_address(&last.text) {
        Some(address) if !mine => tokens
            .find(|m| is_me(&m.from))
            .is_some_and(|m| m.text.trim() == ASK && last.time - m.time < JOIN_OPEN_MS)
            .then_some(Join::Invite(address)),
        _ => None,
    }
}

/// The id of a message that is only a GIF.
fn gif_only(text: &str) -> Option<String> {
    let t = text.trim();
    let id = t.strip_prefix("[gif:")?.strip_suffix(']')?;
    (!id.is_empty() && id.len() <= 40 && id.chars().all(|c| c.is_ascii_alphanumeric())).then(|| id.to_string())
}

/// A message's text with GIFs written as "GIF" (for notifications and mixed messages).
fn without_gifs(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("[gif:") {
        out.push_str(&rest[..start]);
        match rest[start..].find(']') {
            Some(end) => {
                out.push_str("GIF");
                rest = &rest[start + end + 1..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

fn clock(ms: i64) -> String {
    use chrono::TimeZone;
    let Some(when) = chrono::Local.timestamp_millis_opt(ms).single() else { return String::new() };
    let now = chrono::Local::now();
    if when.date_naive() == now.date_naive() {
        when.format("%H:%M").to_string()
    } else if now.signed_duration_since(when).num_days() < 6 {
        when.format("%a %H:%M").to_string()
    } else {
        when.format("%-d %b, %H:%M").to_string()
    }
}

fn prefs_path(app: &App) -> std::path::PathBuf {
    app.state.paths.root.join("native-friends.json")
}

fn save_prefs() {
    let app = app();
    let read = st(|s| s.group_read.clone());
    let _ = std::fs::write(prefs_path(&app), json!({ "groupRead": read }).to_string());
}

fn load_prefs(app: &App) {
    let Ok(text) = std::fs::read_to_string(prefs_path(app)) else { return };
    let Ok(v) = serde_json::from_str::<Value>(&text) else { return };
    if let Some(map) = v.get("groupRead").and_then(Value::as_object) {
        let read = map.iter().filter_map(|(k, v)| Some((k.clone(), v.as_u64()?))).collect();
        st(|s| s.group_read = read);
    }
}

/// A player's head, from the shared cache; fetched once, then everything redraws.
pub(crate) fn head(uuid: &str) -> Image {
    if uuid.is_empty() {
        return Image::default();
    }
    if let Some(img) = HEADS.with(|h| h.borrow().get(uuid).cloned()) {
        return img;
    }
    let asked = HEADS_ASKED.with(|a| !a.borrow_mut().insert(uuid.to_string()));
    if !asked {
        let key = uuid.to_string();
        app().head(uuid, move |_, img| {
            HEADS.with(|h| h.borrow_mut().insert(key, img));
            redraw();
        });
    }
    Image::default()
}

fn page_open(ui: &AppWindow) -> bool {
    Nav::get(ui).get_page() == "friends"
}

// ---------------------------------------------------------------- polling

fn schedule(after: Duration) {
    POLL_TIMER.with(|t| t.start(slint::TimerMode::SingleShot, after, poll));
}

/// Poll again now (after an action), so the change shows at once.
pub fn refresh() {
    schedule(Duration::from_millis(0));
}

fn poll() {
    if st(|s| s.polling) {
        return;
    }
    st(|s| s.polling = true);
    let app = app();
    let since = st(|s| s.last_message);
    let me_before = st(|s| s.me.clone());
    let a = app.clone();
    app.spawn(
        async move {
            let me = a.state.accounts.read().await.active_account().map(|acc| acc.uuid.clone());
            if me.is_none() {
                return (None, Err(String::new()));
            }
            // Another account: everything from the start.
            let since = if me != me_before { 0 } else { since };
            (me, social::social_poll_with(&a.state, since).await.map_err(ctx::err))
        },
        |ui, (me, result)| {
            st(|s| s.polling = false);
            let changed = st(|s| s.me != me);
            if changed {
                reset(me.clone());
            }
            let s_g = Social::get(ui);
            s_g.set_loaded(true);
            match (me, result) {
                (None, _) => {
                    s_g.set_signed_in(false);
                    s_g.set_can_call(false);
                    s_g.set_note("Sign in to see your friends.".into());
                }
                (Some(_), Ok(v)) => {
                    s_g.set_signed_in(true);
                    s_g.set_can_call(cfg!(windows));
                    apply(ui, &v);
                }
                (Some(_), Err(e)) => {
                    s_g.set_signed_in(true);
                    st(|s| s.error = format!("Friends are unavailable right now. {e}"));
                    s_g.set_note(format!("Friends are unavailable right now. {e}").into());
                }
            }
            redraw();
            schedule(if st(|s| s.fast) { FAST } else { SLOW });
        },
    );
}

fn reset(me: Option<String>) {
    st(|s| {
        let read = std::mem::take(&mut s.group_read);
        let fast = s.fast;
        *s = St { me, fast, group_read: read, ..St::default() };
    });
    party::reset();
}

fn apply(ui: &AppWindow, v: &Value) {
    let notify = st(|s| s.loaded);
    let mut friends: Vec<FriendData> = v
        .get("friends")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|f| FriendData {
                    uuid: s(f, "uuid"),
                    name: name_or_uuid(f),
                    online: f.get("online").and_then(Value::as_bool).unwrap_or(false),
                    server: s(f, "server"),
                })
                .collect()
        })
        .unwrap_or_default();
    friends.sort_by(|a, b| b.online.cmp(&a.online).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    let incoming = people(v, "incoming");
    let outgoing = people(v, "outgoing");
    let blocked = people(v, "blocked");

    // Pop-ups: a friend came online, accepted, or someone asked to be friends.
    if notify {
        let (old, asked, requested) = st(|s| (s.friends.clone(), s.outgoing.clone(), s.incoming.clone()));
        for f in &friends {
            let was = old.iter().find(|o| o.uuid == f.uuid);
            if was.is_none() && asked.iter().any(|(u, _)| u == &f.uuid) {
                ctx::toast(ui, "success", &format!("{} accepted your friend request", f.name), "");
            } else if was.map(|w| !w.online && f.online).unwrap_or(false) {
                ctx::toast(ui, "info", &format!("{} is online", f.name), &status_of(f));
            }
        }
        for (uuid, name) in &incoming {
            if !requested.iter().any(|(u, _)| u == uuid) {
                ctx::toast_with(ui, "info", &format!("Friend request from {name}"), "", "Open Friends", Some(Rc::new(|ui: &AppWindow| {
                    Nav::get(ui).invoke_show("friends".into());
                })));
            }
        }
    }

    let listed = |key: &str| -> Vec<String> {
        v.get(key).and_then(Value::as_array).into_iter().flatten().filter_map(|u| u.as_str().map(String::from)).collect()
    };
    let encrypted = listed("encrypted");
    // Shown even with pop-ups off: it's how a player would notice a key that isn't their friend's.
    let names: Vec<(String, String)> = friends.iter().map(|f| (f.uuid.clone(), f.name.clone())).collect();
    tell_new_keys(ui, listed("newKeys"), &names);

    // Messages: newer than what we have.
    let last_message = v.get("lastMessage").and_then(Value::as_u64);
    let restarted = st(|s| last_message.map(|l| l < s.last_message).unwrap_or(false));
    if restarted {
        st(|s| {
            s.last_message = 0;
            s.chats.clear();
        });
        refresh();
    }
    let quiet = st(|s| {
        let q = restarted || s.resyncing;
        s.resyncing = restarted;
        q
    });
    let open_chat = st(|s| if s.sel_kind == "friend" { s.sel_id.clone() } else { String::new() });
    let visible = page_open(ui);
    let mut pops: Vec<(String, String, String)> = Vec::new();
    for m in v.get("messages").and_then(Value::as_array).cloned().unwrap_or_default() {
        let id = m.get("id").and_then(Value::as_u64).unwrap_or(0);
        if id <= st(|s| s.last_message) {
            continue;
        }
        let from = s(&m, "from");
        let to = s(&m, "to");
        let text = s(&m, "text");
        let time = m.get("time").and_then(Value::as_i64).unwrap_or_else(|| chrono::Utc::now().timestamp_millis());
        let mine = is_me(&from);
        let other = if mine { to } else { from.clone() };
        // The friend's uuid as the friends list writes it.
        let other = friends.iter().find(|f| same(&f.uuid, &other)).map(|f| f.uuid.clone()).unwrap_or(other);
        st(|s| {
            s.last_message = id;
            let chat = s.chats.entry(other.clone()).or_default();
            chat.push(Msg { id, from, text: text.clone(), time, sealed: m.get("sealed").and_then(Value::as_bool).unwrap_or(false) });
            if chat.len() > HISTORY {
                chat.remove(0);
            }
        });
        let showing = visible && other == open_chat;
        if !mine && notify && !quiet && !showing {
            st(|s| *s.unread.entry(other.clone()).or_default() += 1);
            pops.push((other, text, String::new()));
        }
    }
    for (other, text, _) in pops {
        let name = friends.iter().find(|f| f.uuid == other).map(|f| f.name.clone()).unwrap_or_else(|| "A friend".into());
        let target = other.clone();
        let open: Rc<dyn Fn(&AppWindow)> = Rc::new(move |ui: &AppWindow| open_friend(ui, &target));
        if text.trim() == ASK {
            ctx::toast_with(ui, "message", &format!("{name} wants to join you"), "Open your chat with them to let them in.", "Open chat", Some(open));
        } else {
            let body = describe_join(&text, false).map(String::from).unwrap_or_else(|| without_gifs(&text));
            ctx::toast_with(ui, "message", &name, &body, "Reply", Some(open));
        }
    }

    // Chats with people who aren't friends anymore go.
    st(|s| {
        s.chats.retain(|k, _| friends.iter().any(|f| &f.uuid == k));
        s.unread.retain(|k, _| friends.iter().any(|f| &f.uuid == k));
        if s.sel_kind == "friend" && !friends.iter().any(|f| f.uuid == s.sel_id) {
            s.sel_kind.clear();
            s.sel_id.clear();
        }
        s.friends = friends;
        s.incoming = incoming;
        s.outgoing = outgoing;
        s.blocked = blocked;
        s.encrypted = encrypted;
        s.loaded = true;
        s.error.clear();
    });
}

fn tell_new_keys(ui: &AppWindow, players: Vec<String>, friends: &[(String, String)]) {
    for uuid in players {
        if is_me(&uuid) {
            ctx::toast(ui, "info", "Your account is on a new PC", "Your new messages can be read there too. If that wasn't you, change your Microsoft password.");
            continue;
        }
        let in_group = || st(|s| s.groups.iter().flat_map(|g| &g.members).find(|(u, _)| same(u, &uuid)).map(|(_, n)| n.clone()));
        if let Some(name) = friends.iter().find(|(u, _)| same(u, &uuid)).map(|(_, n)| n.clone()).or_else(in_group) {
            ctx::toast(ui, "info", &format!("{name} has a new PC"), "Or they set Orbit up again. Your safety code with them changed.");
        }
    }
}

/// Opens a friend's chat on the Friends page.
fn open_friend(ui: &AppWindow, uuid: &str) {
    st(|s| {
        s.sel_kind = "friend".into();
        s.sel_id = uuid.to_string();
        s.unread.remove(uuid);
        s.chat_seq += 1;
    });
    Nav::get(ui).invoke_show("friends".into());
    redraw();
}

fn open_group(ui: &AppWindow, id: &str) {
    st(|s| {
        s.sel_kind = "group".into();
        s.sel_id = id.to_string();
        s.chat_seq += 1;
    });
    mark_group_read(id);
    Nav::get(ui).invoke_show("friends".into());
    redraw();
    // Someone in it may have updated Orbit (or not) since.
    let Some(g) = st(|s| s.groups.iter().find(|g| g.id == id).cloned()) else { return };
    let a = app();
    app().spawn(async move { group_encrypted(&a.state, &g).await.map(|on| (g.id, on)) }, |_, known| {
        if let Some((id, on)) = known {
            set_group_encrypted(&id, on);
            redraw();
        }
    });
}

async fn group_encrypted(state: &orbit_launcher_lib::state::AppState, g: &GroupData) -> Option<bool> {
    let members: Vec<String> = g.members.iter().map(|(u, _)| u.clone()).collect();
    match party_cmd::group_encrypted_with(state, &g.id, &members).await {
        Ok(on) => Some(on),
        Err(e) => {
            log::warn!("groups: couldn't get the keys: {e}");
            None
        }
    }
}

fn set_group_encrypted(id: &str, on: bool) {
    st(|s| if on { s.group_encrypted.insert(id.to_string()) } else { s.group_encrypted.remove(id) });
}

// ---------------------------------------------------------------- groups (on Party Chat's server)

/// Brings groups up to date with the newest message ids the call poll gives (`summary`), or reloads them.
pub(crate) fn sync_groups(summary: Option<HashMap<String, u64>>, reload: bool) {
    if st(|s| s.group_syncing) {
        st(|s| s.group_again = true);
        return;
    }
    if st(|s| s.me.is_none()) {
        return;
    }
    let summary = summary.unwrap_or_else(party::group_summary);
    let (changed, stale) = st(|s| {
        let listed: HashSet<&String> = s.groups.iter().map(|g| &g.id).collect();
        let changed = reload
            || !s.groups_loaded
            || !s.groups_error.is_empty()
            || summary.len() != listed.len()
            || summary.keys().any(|id| !listed.contains(id))
            || s.groups.iter().any(|g| summary.get(&g.id).copied().unwrap_or(0) > g.last);
        let stale: Vec<String> = summary.iter().filter(|(id, n)| **n > s.group_have.get(*id).copied().unwrap_or(0)).map(|(id, _)| id.clone()).collect();
        (changed, stale)
    });
    if !changed && stale.is_empty() {
        return;
    }
    st(|s| s.group_syncing = true);
    let app = app();
    let a = app.clone();
    let have = st(|s| s.group_have.clone());
    let first = !st(|s| s.groups_loaded);
    let known: Vec<GroupData> = st(|s| s.groups.clone());
    app.spawn(
        async move {
            let mut groups = known;
            if changed {
                let list = party_cmd::party_api_with(&a.state, "/groups/list", None).await.map_err(ctx::err)?;
                groups = list.get("groups").and_then(Value::as_array).map(|g| g.iter().map(group_of).collect()).unwrap_or_default();
            }
            // Messages of every group that has newer ones than we do.
            let mut fetched: Vec<(String, Vec<Value>)> = Vec::new();
            for g in &groups {
                let after = have.get(&g.id).copied().unwrap_or(0);
                let newest = g.last.max(stale.iter().any(|id| id == &g.id).then_some(u64::MAX).unwrap_or(0));
                if newest > after {
                    fetched.push((g.id.clone(), party_cmd::group_messages_with(&a.state, &g.id, after).await.map_err(ctx::err)?));
                }
            }
            // Also gives the server this PC's key, so the others can encrypt for it.
            let mut encrypted: Vec<(String, bool)> = Vec::new();
            for g in &groups {
                if let Some(on) = group_encrypted(&a.state, g).await {
                    encrypted.push((g.id.clone(), on));
                }
            }
            let new_keys = party_cmd::new_keys_with(&a.state).await;
            Ok::<_, String>((groups, fetched, encrypted, new_keys))
        },
        move |ui, result| {
            st(|s| s.group_syncing = false);
            match result {
                Ok((groups, fetched, encrypted, new_keys)) => {
                    for (id, on) in encrypted {
                        set_group_encrypted(&id, on);
                    }
                    st(|s| {
                        s.group_chats.retain(|id, _| groups.iter().any(|g| &g.id == id));
                        s.groups = groups;
                        s.groups_loaded = true;
                        s.groups_error.clear();
                    });
                    for (id, messages) in fetched {
                        take_group_messages(ui, &id, messages, !first);
                    }
                    let friends: Vec<(String, String)> = st(|s| s.friends.iter().map(|f| (f.uuid.clone(), f.name.clone())).collect());
                    tell_new_keys(ui, new_keys, &friends);
                }
                Err(e) => st(|s| {
                    s.groups_loaded = true;
                    s.groups_error = e;
                }),
            }
            redraw();
            if st(|s| std::mem::take(&mut s.group_again)) {
                sync_groups(None, false);
            }
        },
    );
}

fn group_of(g: &Value) -> GroupData {
    GroupData {
        id: s(g, "id"),
        name: s(g, "name"),
        owner: s(g, "owner"),
        members: people(g, "members"),
        last: g.get("last").and_then(Value::as_u64).unwrap_or(0),
    }
}

fn take_group_messages(ui: &AppWindow, id: &str, messages: Vec<Value>, notify: bool) {
    let mut fresh: Vec<Msg> = Vec::new();
    st(|s| {
        let chat = s.group_chats.entry(id.to_string()).or_default();
        for m in &messages {
            let mid = m.get("id").and_then(Value::as_u64).unwrap_or(0);
            if mid <= s.group_have.get(id).copied().unwrap_or(0) {
                continue;
            }
            let msg = Msg {
                id: mid,
                from: s_of(m, "from"),
                text: s_of(m, "text"),
                time: m.get("at").and_then(Value::as_i64).unwrap_or(0),
                sealed: m.get("sealed").and_then(Value::as_bool).unwrap_or(false),
            };
            s.group_have.insert(id.to_string(), mid);
            chat.push(msg.clone());
            fresh.push(msg);
        }
        while chat.len() > HISTORY {
            chat.remove(0);
        }
    });
    fresh.retain(|m| !m.from.is_empty() && !is_me(&m.from));
    let open = st(|s| s.sel_kind == "group" && s.sel_id == id) && page_open(ui);
    if open {
        mark_group_read(id);
    } else if notify {
        if let Some(newest) = fresh.last() {
            let group = st(|s| s.groups.iter().find(|g| g.id == id).cloned()).unwrap_or_default();
            let who = group.members.iter().find(|(u, _)| same(u, &newest.from)).map(|(_, n)| n.clone()).unwrap_or_else(|| "Someone".into());
            let text = if gif_only(&newest.text).is_some() { "Sent a GIF".to_string() } else { without_gifs(&newest.text) };
            let body = if fresh.len() > 1 { format!("{} new messages · {text}", fresh.len()) } else { text };
            let gid = id.to_string();
            ctx::toast_with(ui, "message", &format!("{who} in {}", group.name), &body, "Reply", Some(Rc::new(move |ui: &AppWindow| open_group(ui, &gid))));
        }
    }
}

fn s_of(v: &Value, key: &str) -> String {
    s(v, key)
}

fn mark_group_read(id: &str) {
    let changed = st(|s| {
        let last = s.group_chats.get(id).and_then(|c| c.last()).map(|m| m.id).unwrap_or(0);
        if last > s.group_read.get(id).copied().unwrap_or(0) {
            s.group_read.insert(id.to_string(), last);
            true
        } else {
            false
        }
    });
    if changed {
        save_prefs();
    }
}

fn group_unread(s: &St, g: &GroupData) -> i32 {
    let read = s.group_read.get(&g.id).copied().unwrap_or(0);
    let me = s.me.clone().unwrap_or_default();
    s.group_chats.get(&g.id).map(|c| c.iter().filter(|m| m.id > read && !m.from.is_empty() && !same(&m.from, &me)).count() as i32).unwrap_or(0)
}

// ---------------------------------------------------------------- drawing

/// Draw everything again soon (many changes in a row draw once).
/// Every friend: (uuid, name).
pub fn names() -> Vec<(String, String)> {
    st(|s| s.friends.iter().map(|f| (f.uuid.clone(), f.name.clone())).collect())
}

pub(crate) fn redraw() {
    if DIRTY.with(|d| d.replace(true)) {
        return;
    }
    slint::Timer::single_shot(Duration::from_millis(10), || {
        DIRTY.with(|d| d.set(false));
        if let Some(ui) = app().weak.upgrade() {
            draw(&ui);
        }
    });
}

fn draw(ui: &AppWindow) {
    let g = Social::get(ui);
    let visible = page_open(ui);
    // The open chat isn't unread.
    st(|s| {
        if visible && s.sel_kind == "friend" {
            let id = s.sel_id.clone();
            s.unread.remove(&id);
        }
    });
    if visible && st(|s| s.sel_kind == "group") {
        let id = st(|s| s.sel_id.clone());
        mark_group_read(&id);
    }
    let needle = st(|s| s.search.to_lowercase());
    let in_call = party::in_call_uuids();

    // Friends (the sidebar and the list).
    let rows: Vec<Friend> = st(|s| {
        s.friends
            .iter()
            .map(|f| Friend {
                uuid: f.uuid.clone().into(),
                name: f.name.clone().into(),
                status: status_of(f).into(),
                online: f.online,
                head: Image::default(),
                unread: s.unread.get(&f.uuid).copied().unwrap_or(0),
                shown: needle.is_empty() || f.name.to_lowercase().contains(&needle),
                in_call: in_call.iter().any(|u| same(u, &f.uuid)),
                can_join: on_server(f),
            })
            .collect()
    });
    let rows: Vec<Friend> = rows.into_iter().map(|mut f| {
        f.head = head(&f.uuid);
        f
    }).collect();
    FRIENDS_MODEL.with(|m| {
        if m.row_count() == rows.len() {
            for (i, r) in rows.into_iter().enumerate() {
                if m.row_data(i).as_ref() != Some(&r) {
                    m.set_row_data(i, r);
                }
            }
        } else {
            m.set_vec(rows);
        }
    });
    let (online, requests, error, note_loaded) = st(|s| (s.friends.iter().filter(|f| f.online).count(), s.incoming.len(), s.error.clone(), s.loaded));
    g.set_online_count(online as i32);
    g.set_requests(requests as i32);
    if note_loaded {
        g.set_note(if st(|s| s.friends.is_empty()) { "No friends yet. Add one with +.".into() } else { "".into() });
    }
    g.set_error(error.into());

    let person = |(uuid, name): &(String, String)| Person { uuid: uuid.into(), name: name.into(), head: head(uuid), on: false };
    let (incoming, outgoing, blocked) = st(|s| (s.incoming.clone(), s.outgoing.clone(), s.blocked.clone()));
    set_people(&g.get_incoming(), incoming.iter().map(person).collect(), |m| g.set_incoming(m));
    set_people(&g.get_outgoing(), outgoing.iter().map(person).collect(), |m| g.set_outgoing(m));
    set_people(&g.get_blocked(), blocked.iter().map(person).collect(), |m| g.set_blocked(m));

    // Groups.
    let groups: Vec<(GroupData, i32)> = st(|s| s.groups.iter().map(|gr| (gr.clone(), group_unread(s, gr))).collect());
    let group_rows: Vec<GroupItem> = groups
        .iter()
        .map(|(gr, unread)| {
            let others: Vec<&(String, String)> = gr.members.iter().filter(|(u, _)| !is_me(u)).collect();
            GroupItem {
                id: gr.id.clone().into(),
                name: gr.name.clone().into(),
                sub: format!("{} {}", gr.members.len(), if gr.members.len() == 1 { "person" } else { "people" }).into(),
                unread: *unread,
                head_a: others.first().map(|(u, _)| head(u)).unwrap_or_default(),
                head_b: others.get(1).map(|(u, _)| head(u)).unwrap_or_default(),
                shown: needle.is_empty() || gr.name.to_lowercase().contains(&needle),
            }
        })
        .collect();
    set_model(&g.get_groups(), group_rows, |m| g.set_groups(m));
    let (gl, ge) = st(|s| (s.groups_loaded, s.groups_error.clone()));
    g.set_groups_loaded(gl);
    g.set_groups_note(
        if !ge.is_empty() {
            ge
        } else if gl {
            "No groups yet. Make one to text and call a few friends at once.".into()
        } else {
            "Loading groups…".into()
        }
        .into(),
    );

    draw_chat(ui);
    party::draw(ui);
}

fn set_people(current: &ModelRc<Person>, rows: Vec<Person>, set: impl FnOnce(ModelRc<Person>)) {
    set_model(current, rows, set)
}

/// Replaces a model's rows, keeping the model (and the list's scroll) when only rows changed.
fn set_model<T: Clone + PartialEq + 'static>(current: &ModelRc<T>, rows: Vec<T>, set: impl FnOnce(ModelRc<T>)) {
    if let Some(vm) = current.as_any().downcast_ref::<VecModel<T>>() {
        if vm.row_count() == rows.len() {
            for (i, r) in rows.into_iter().enumerate() {
                if vm.row_data(i).as_ref() != Some(&r) {
                    vm.set_row_data(i, r);
                }
            }
        } else {
            vm.set_vec(rows);
        }
        return;
    }
    set(ModelRc::new(VecModel::from(rows)));
}

fn draw_chat(ui: &AppWindow) {
    let g = Social::get(ui);
    let (kind, id) = st(|s| (s.sel_kind.clone(), s.sel_id.clone()));
    g.set_sel_kind(kind.clone().into());
    g.set_sel_id(id.clone().into());
    g.set_chat_seq(st(|s| s.chat_seq));
    let party_on = party::has_party();
    let messages: Vec<Msg>;
    let mut names: HashMap<String, String> = HashMap::new();
    let mut is_group = false;
    match kind.as_str() {
        "friend" => {
            let Some(f) = st(|s| s.friends.iter().find(|f| f.uuid == id).cloned()) else { return };
            messages = st(|s| s.chats.get(&id).cloned().unwrap_or_default());
            g.set_chat_name(f.name.clone().into());
            let encrypted = st(|s| s.encrypted.iter().any(|u| same(u, &f.uuid)));
            g.set_chat_status(format!("{} · {}", status_of(&f), if encrypted { "Encrypted" } else { "Not encrypted" }).into());
            g.set_chat_encrypted(encrypted);
            g.set_chat_head(head(&f.uuid));
            g.set_chat_online(f.online);
            g.set_chat_max(FRIEND_MAX as i32);
            g.set_chat_hello(format!("Say hi to {}", f.name).into());
            g.set_chat_call(
                if !cfg!(windows) {
                    ""
                } else if party::in_call_uuids().iter().any(|u| same(u, &f.uuid)) {
                    "in-call"
                } else if party::ringing_uuids().iter().any(|u| same(u, &f.uuid)) {
                    "ringing"
                } else if party_on {
                    "invite"
                } else {
                    "call"
                }
                .into(),
            );
            let join = join_state(&messages);
            g.set_chat_join(
                if joinable(&f) {
                    "join"
                } else if on_server(&f) {
                    if matches!(join, Some(Join::Waiting)) { "asked" } else { "ask" }
                } else {
                    ""
                }
                .into(),
            );
            g.set_join_banner(
                match join {
                    Some(Join::Asked) => "asked",
                    Some(Join::Invite(_)) => "invite",
                    _ => "",
                }
                .into(),
            );
            g.set_chat_owner(false);
        }
        "group" => {
            let Some(gr) = st(|s| s.groups.iter().find(|g| g.id == id).cloned()) else { return };
            is_group = true;
            messages = st(|s| s.group_chats.get(&id).cloned().unwrap_or_default());
            names = gr.members.iter().cloned().collect();
            let others: Vec<&(String, String)> = gr.members.iter().filter(|(u, _)| !is_me(u)).collect();
            g.set_chat_name(gr.name.clone().into());
            let list: Vec<String> = gr.members.iter().map(|(u, n)| if is_me(u) { "You".into() } else { n.clone() }).collect();
            let encrypted = st(|s| s.group_encrypted.contains(&id));
            g.set_chat_status(format!("{} · {}", if encrypted { "Encrypted" } else { "Not encrypted" }, list.join(", ")).into());
            g.set_chat_encrypted(encrypted);
            g.set_chat_head(others.first().map(|(u, _)| head(u)).unwrap_or_default());
            g.set_chat_head_b(others.get(1).map(|(u, _)| head(u)).unwrap_or_default());
            g.set_chat_online(false);
            g.set_chat_max(GROUP_MAX as i32);
            g.set_chat_hello(format!("Say hi to {}", gr.name).into());
            let in_call = party::in_call_uuids();
            let ringing = party::ringing_uuids();
            let all_in = !others.is_empty() && others.iter().all(|(u, _)| in_call.iter().chain(ringing.iter()).any(|x| same(x, u)));
            g.set_chat_call(if !cfg!(windows) || others.is_empty() { "" } else if all_in { "in-call" } else if party_on { "invite" } else { "call" }.into());
            g.set_chat_join("".into());
            g.set_join_banner("".into());
            g.set_chat_owner(is_me(&gr.owner));
        }
        _ => {
            st(|s| s.chat_key.clear());
            return;
        }
    }

    // Only rebuild the bubbles when the chat changed (keeps the scroll and saves work).
    let gif_state: usize = st(|s| s.gif_known.len() + s.gif_px.len());
    let key = format!("{kind}:{id}:{}:{}:{gif_state}:{}", messages.len(), messages.last().map(|m| m.id).unwrap_or(0), names.len());
    if st(|s| s.chat_key == key) {
        return;
    }
    st(|s| s.chat_key = key);
    let mut wanted: Vec<String> = Vec::new();
    let mut rows: Vec<ChatMsg> = Vec::with_capacity(messages.len());
    let mut last_from = String::new();
    let mut last_time = 0i64;
    // Once a chat is encrypted, a message that didn't come that way says so.
    let mut sealed_before = false;
    // Messages from before this PC had Orbit show as one line, not one each.
    let mut closed = 0;
    for m in &messages {
        if m.sealed && m.text == CANT_OPEN {
            closed += 1;
            sealed_before = true;
            if closed > 1 {
                rows.pop();
            }
            rows.push(ChatMsg {
                mine: false,
                name: Default::default(),
                text: if closed == 1 { "1 message can't be opened on this PC".into() } else { format!("{closed} messages can't be opened on this PC").into() },
                time: Default::default(),
                kind: "note".into(),
                gif: Image::default(),
                gif_w: 0.0,
                gif_h: 0.0,
                gap: true,
            });
            last_from.clear();
            continue;
        }
        closed = 0;
        let plain = sealed_before && !m.sealed;
        sealed_before |= m.sealed;
        let mine = is_me(&m.from);
        let note = is_group && m.from.is_empty();
        let gap = m.from != last_from || m.time - last_time > 10 * 60_000;
        let name = if is_group && !mine && !note && m.from != last_from {
            names.iter().find(|(u, _)| same(u, &m.from)).map(|(_, n)| n.clone()).unwrap_or_else(|| "Someone".into())
        } else {
            String::new()
        };
        last_from = m.from.clone();
        last_time = m.time;
        let mut row = ChatMsg {
            mine,
            name: name.into(),
            text: Default::default(),
            time: if plain { format!("Not encrypted · {}", clock(m.time)) } else { clock(m.time) }.into(),
            kind: "text".into(),
            gif: Image::default(),
            gif_w: 0.0,
            gif_h: 0.0,
            gap,
        };
        if note {
            row.kind = "note".into();
            row.text = m.text.clone().into();
            row.time = Default::default();
        } else if let (false, Some(join)) = (is_group, describe_join(&m.text, mine)) {
            row.kind = "join".into();
            row.text = join.into();
        } else if let Some(gid) = gif_only(&m.text) {
            row.kind = "gif".into();
            let (known, px) = st(|s| (s.gif_known.get(&gid).cloned(), s.gif_px.get(&gid).cloned()));
            match known {
                Some(Some(info)) => {
                    let w = info.w.clamp(60.0, 220.0);
                    row.gif_w = w;
                    row.gif_h = if info.w > 0.0 { (info.h / info.w * w).clamp(40.0, 260.0) } else { 150.0 };
                    match px {
                        Some(img) => row.gif = img,
                        None => {
                            row.text = "GIF".into();
                            wanted.push(gid);
                        }
                    }
                }
                Some(None) => {
                    row.gif_w = 160.0;
                    row.gif_h = 44.0;
                    row.text = "GIF unavailable".into();
                }
                None => {
                    row.gif_w = 200.0;
                    row.gif_h = 150.0;
                    row.text = "GIF".into();
                    wanted.push(gid);
                }
            }
        } else {
            row.text = without_gifs(&m.text).into();
            if row.text.is_empty() {
                row.text = m.text.clone().into();
            }
        }
        rows.push(row);
    }
    // Messages sent in a run (same person, minutes apart) share one time, on the last of the run.
    for i in 0..rows.len().saturating_sub(1) {
        if !rows[i + 1].gap && rows[i + 1].kind != "note" && !rows[i].time.starts_with("Not") {
            rows[i].time = Default::default();
        }
    }
    g.set_messages(ModelRc::new(VecModel::from(rows)));
    // Once the bubbles are laid out (wrapped text settles a frame later), stay at the newest message.
    for ms in [30u64, 250] {
        slint::Timer::single_shot(Duration::from_millis(ms), || {
            if let Some(ui) = app().weak.upgrade() {
                let g = Social::get(&ui);
                g.set_scroll_tick(g.get_scroll_tick() + 1);
            }
        });
    }
    if !wanted.is_empty() {
        load_gifs(wanted);
    }
}

// ---------------------------------------------------------------- GIFs

fn media_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://media") else { return false };
    let rest = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    rest.starts_with(".giphy.com/")
}

fn gif_info(g: &Value) -> Option<(String, GifInfo)> {
    let url = s(g, "url");
    let still = s(g, "still");
    if !media_url(&url) {
        return None;
    }
    let still = if media_url(&still) { still } else { url };
    let num = |k: &str| g.get(k).and_then(Value::as_f64).unwrap_or(0.0) as f32;
    Some((s(g, "id"), GifInfo { still, w: num("w"), h: num("h") }))
}

/// Looks GIFs up through Party Chat's server (never trusting an id as it is), then fetches their pictures.
fn load_gifs(ids: Vec<String>) {
    let (unknown, known): (Vec<String>, Vec<String>) = st(|s| ids.into_iter().partition(|id| !s.gif_known.contains_key(id)));
    for id in known {
        fetch_gif_picture(&id);
    }
    let retry_ok = st(|s| s.gif_lookup_failed.map(|t| t.elapsed() > Duration::from_secs(60)).unwrap_or(true));
    if unknown.is_empty() || st(|s| s.gif_lookup_busy) || !retry_ok {
        return;
    }
    let ids: Vec<String> = unknown.into_iter().take(25).collect();
    st(|s| s.gif_lookup_busy = true);
    let app = app();
    let a = app.clone();
    let path = format!("/gifs/get?ids={}", ids.iter().map(|i| enc(i)).collect::<Vec<_>>().join(","));
    app.spawn(async move { party_cmd::party_api_with(&a.state, &path, None).await.map_err(ctx::err) }, move |_, result| {
        st(|s| s.gif_lookup_busy = false);
        match result {
            Ok(v) => {
                st(|s| {
                    for id in &ids {
                        s.gif_known.insert(id.clone(), None);
                    }
                    for g in v.get("gifs").and_then(Value::as_array).cloned().unwrap_or_default() {
                        if let Some((id, info)) = gif_info(&g) {
                            s.gif_known.insert(id, Some(info));
                        }
                    }
                });
                for id in &ids {
                    fetch_gif_picture(id);
                }
                redraw();
            }
            Err(_) => st(|s| s.gif_lookup_failed = Some(std::time::Instant::now())),
        }
    });
}

/// The most a chat GIF's picture may be.
const MAX_GIF_BYTES: usize = 8 << 20;

fn fetch_gif_picture(id: &str) {
    let Some(Some(info)) = st(|s| s.gif_known.get(id).cloned()) else { return };
    if st(|s| s.gif_px.contains_key(id) || !s.gif_fetching.insert(id.to_string())) {
        return;
    }
    let app = app();
    let http = app.state.http.clone();
    let id = id.to_string();
    app.spawn(
        async move {
            let mut reply = http.get(&info.still).send().await.ok()?.error_for_status().ok()?;
            let mut bytes = Vec::new();
            while let Some(chunk) = reply.chunk().await.ok()? {
                bytes.extend_from_slice(&chunk);
                if bytes.len() > MAX_GIF_BYTES {
                    return None;
                }
            }
            let img = gif::first_frame(&bytes).or_else(|| image::load_from_memory(&bytes).ok().map(|i| i.to_rgba8()))?;
            let img = if img.width() > 240 {
                image::imageops::thumbnail(&img, 240, (240 * img.height() / img.width().max(1)).max(1))
            } else {
                img
            };
            Some(ctx::pixels(&img))
        },
        move |_, px| {
            st(|s| {
                s.gif_fetching.remove(&id);
                if let Some(px) = px {
                    s.gif_px.insert(id.clone(), Image::from_rgba8(px));
                }
            });
            draw_gif_picker();
            redraw();
        },
    );
}

fn gif_load(more: bool) {
    if more && (st(|s| s.gif_busy || s.gif_next < 0)) {
        return;
    }
    let ask = st(|s| {
        s.gif_ask += 1;
        s.gif_busy = true;
        if !more {
            s.gif_results.clear();
            s.gif_next = 0;
        }
        s.gif_ask
    });
    draw_gif_picker();
    let (query, next) = st(|s| (s.gif_query.clone(), s.gif_next.max(0)));
    let path = if query.is_empty() { format!("/gifs/trending?offset={next}") } else { format!("/gifs/search?q={}&offset={next}", enc(&query)) };
    let app = app();
    let a = app.clone();
    app.spawn(async move { party_cmd::party_api_with(&a.state, &path, None).await.map_err(ctx::err) }, move |ui, result| {
        if st(|s| s.gif_ask != ask) {
            return;
        }
        st(|s| s.gif_busy = false);
        let g = Social::get(ui);
        match result {
            Ok(v) => {
                let fresh: Vec<(String, GifInfo)> = v.get("gifs").and_then(Value::as_array).map(|a| a.iter().filter_map(gif_info).collect()).unwrap_or_default();
                let ids: Vec<String> = fresh.iter().map(|(id, _)| id.clone()).collect();
                st(|s| {
                    for (id, info) in fresh {
                        s.gif_known.insert(id.clone(), Some(info));
                        if !s.gif_results.contains(&id) {
                            s.gif_results.push(id);
                        }
                    }
                    s.gif_next = v.get("next").and_then(Value::as_i64).unwrap_or(-1);
                });
                for id in &ids {
                    fetch_gif_picture(id);
                }
                let (empty, q) = st(|s| (s.gif_results.is_empty(), s.gif_query.clone()));
                g.set_gif_note(if empty { if q.is_empty() { "No GIFs right now" } else { "No GIFs found. Try another word." } } else { "" }.into());
            }
            Err(e) => g.set_gif_note(e.into()),
        }
        draw_gif_picker();
    });
}

fn draw_gif_picker() {
    let Some(ui) = app().weak.upgrade() else { return };
    let g = Social::get(&ui);
    let rows: Vec<GifItem> = st(|s| s.gif_results.iter().map(|id| GifItem { id: id.into(), image: s.gif_px.get(id).cloned().unwrap_or_default() }).collect());
    set_model(&g.get_gifs(), rows, |m| g.set_gifs(m));
    g.set_gif_loading(st(|s| s.gif_busy));
}

// ---------------------------------------------------------------- actions

/// Runs a friends-server action; toasts the error, or `success`, then polls again.
fn act<F>(fut: F, success: Option<String>, done: impl FnOnce(&AppWindow, bool) + 'static)
where
    F: std::future::Future<Output = orbit_launcher_lib::error::Result<Value>> + Send + 'static,
{
    app().spawn(async move { fut.await.map_err(ctx::err) }, move |ui, result| {
        match &result {
            Ok(_) => {
                if let Some(msg) = &success {
                    ctx::toast(ui, "success", msg, "");
                }
            }
            Err(e) => {
                ctx::toast(ui, "error", e, "");
            }
        }
        done(ui, result.is_ok());
        refresh();
    });
}

/// A friend's name by uuid (dashed or not), for places where the server has no name.
pub fn known_name(uuid: &str) -> Option<String> {
    st(|s| s.friends.iter().find(|f| same(&f.uuid, uuid)).map(|f| f.name.clone()))
}

fn friend(uuid: &str) -> Option<FriendData> {
    st(|s| s.friends.iter().find(|f| f.uuid == uuid).cloned())
}

fn send_text(ui: &AppWindow, text: String) {
    let text = text.trim().to_string();
    if text.is_empty() || Social::get(ui).get_sending() {
        return;
    }
    let (kind, id) = st(|s| (s.sel_kind.clone(), s.sel_id.clone()));
    let max = if kind == "group" { GROUP_MAX } else { FRIEND_MAX };
    if text.chars().count() > max {
        ctx::toast(ui, "error", "That message is too long", &format!("Messages can be up to {max} characters."));
        return;
    }
    let g = Social::get(ui);
    g.set_sending(true);
    let a = app();
    let typed = text.clone();
    let finish = move |ui: &AppWindow, ok: bool| {
        let g = Social::get(ui);
        g.set_sending(false);
        if ok && g.get_draft().trim() == typed {
            g.set_draft("".into());
        }
    };
    match kind.as_str() {
        "friend" => {
            let a2 = a.clone();
            act(async move { social::social_message_with(&a2.state, &id, text).await }, None, finish);
        }
        "group" => {
            let a2 = a.clone();
            let gid = id.clone();
            let members: Vec<String> = st(|s| s.groups.iter().find(|g| g.id == id).map(|g| g.members.iter().map(|(u, _)| u.clone()).collect()).unwrap_or_default());
            a.spawn(
                async move {
                    party_cmd::group_send_with(&a2.state, &gid, &members, text).await.map_err(ctx::err)?;
                    Ok::<(), String>(())
                },
                move |ui, result| {
                    if let Err(e) = &result {
                        ctx::toast(ui, "error", e, "");
                    }
                    finish(ui, result.is_ok());
                    // Fetch it now so it shows at once.
                    let mut summary = party::group_summary();
                    let have = st(|s| s.group_have.get(&id).copied().unwrap_or(0));
                    if result.is_ok() {
                        summary.insert(id.clone(), have + 1);
                    }
                    // Not sent: who's in it, or what their Orbit can read, may have changed.
                    sync_groups(Some(summary), result.is_err());
                },
            );
        }
        _ => g.set_sending(false),
    }
}

/// Starts Orbit Client (installing it first if needed) and has it join `address`.
fn play_on(ui: &AppWindow, address: String, label: String) {
    let a = app();
    let a2 = a.clone();
    ctx::toast(ui, "info", &format!("Starting Orbit Client for {label}"), "");
    a.spawn(
        async move {
            use orbit_launcher_lib::commands::orbit;
            let existing = a2.state.instances.read().await.instances.iter().find(|i| orbit::is_orbit(i)).map(|i| i.id.clone());
            let id = match existing {
                Some(id) => id,
                None => orbit::orbit_client_install_with(&a2.host, &a2.state).await.map_err(ctx::err)?.id,
            };
            let quick = orbit_launcher_lib::core::instance::QuickPlay::Multiplayer { address };
            orbit_launcher_lib::commands::launch::launch_with(&a2.host, &a2.state, id, Some(quick)).await.map_err(ctx::err)?;
            Ok::<(), String>(())
        },
        |ui, result| {
            ctx::progress(ui, "", -1.0);
            if let Err(e) = result {
                ctx::toast(ui, "error", "Couldn't start the game", &e);
            }
            crate::lobby::refresh();
        },
    );
}

/// Join from the sidebar or the chat: straight in on a public server, through their yes, or ask.
fn join_friend(ui: &AppWindow, uuid: &str) {
    let Some(f) = friend(uuid) else { return };
    if joinable(&f) {
        let label = shown_server(&f.server).unwrap_or_default();
        play_on(ui, f.server.clone(), label);
        return;
    }
    let messages = st(|s| s.chats.get(uuid).cloned().unwrap_or_default());
    match join_state(&messages) {
        Some(Join::Invite(address)) => confirm_join(ui, address, &f.name),
        Some(Join::Waiting) => {
            ctx::toast(ui, "info", &format!("Waiting for {}", f.name), "They'll see your ask in their chat.");
        }
        _ if on_server(&f) => ask_join(&f),
        _ => {
            ctx::toast(ui, "info", &format!("{} isn't on a server", f.name), "");
        }
    }
}

/// Shows where a friend's invite leads before connecting: any server you join sees your IP address.
fn confirm_join(ui: &AppWindow, address: String, name: &str) {
    let body = format!("This connects you to {address}. Like any server you join, it will see your IP address.");
    confirm(ui, Pending::Join(address, name.to_string()), &format!("Join {name}'s server?"), &body, "Join");
}

fn ask_join(f: &FriendData) {
    let a = app();
    let uuid = f.uuid.clone();
    act(async move { social::social_message_with(&a.state, &uuid, ASK.into()).await }, Some(format!("Asked {} to join", f.name)), |_, _| {});
}

fn show_code(ui: &AppWindow, code: Result<Option<String>, String>, name: &str, how: &str) {
    match code {
        Ok(Some(code)) => confirm(ui, Pending::Code(code.clone()), &format!("Safety code with {name}"), &format!("{code}\n\n{how}"), "Copy code"),
        Ok(None) => {
            ctx::toast(ui, "info", "This chat isn't encrypted yet", "");
        }
        Err(e) => {
            ctx::toast(ui, "error", &e, "");
        }
    }
}

fn chat_action(ui: &AppWindow, what: &str) {
    let (kind, id) = st(|s| (s.sel_kind.clone(), s.sel_id.clone()));
    let g = Social::get(ui);
    if kind == "friend" {
        let Some(f) = friend(&id) else { return };
        match what {
            "call" => party::call_friend(ui, &f.uuid, &f.name),
            "join" => {
                let label = shown_server(&f.server).unwrap_or_default();
                play_on(ui, f.server.clone(), label);
            }
            "ask" => ask_join(&f),
            "not-now" => {
                let a = app();
                let uuid = f.uuid.clone();
                act(async move { social::social_message_with(&a.state, &uuid, DECLINE.into()).await }, Some(format!("Told {} not right now", f.name)), |_, _| {});
            }
            "let-in" => {
                let a = app();
                let a2 = a.clone();
                let uuid = f.uuid.clone();
                let name = f.name.clone();
                a.spawn(async move { party_cmd::game_server_address_with(&a2.state).await.ok().flatten() }, move |ui, address| {
                    let Some(address) = address else {
                        ctx::toast(ui, "info", "Join a server first, then let them in", "");
                        return;
                    };
                    if !valid_address(&address) {
                        ctx::toast(ui, "error", "This server's address can't be shared", "");
                        return;
                    }
                    let a = app();
                    act(
                        async move { social::social_message_with(&a.state, &uuid, format!("[join-invite:{address}]")).await },
                        Some(format!("Sent {name} your server")),
                        |_, _| {},
                    );
                });
            }
            "join-invite" => {
                let messages = st(|s| s.chats.get(&f.uuid).cloned().unwrap_or_default());
                match join_state(&messages) {
                    Some(Join::Invite(address)) => confirm_join(ui, address, &f.name),
                    _ => {
                        ctx::toast(ui, "info", "That invite ran out", "Ask again.");
                    }
                }
            }
            "code" => {
                let (a, name, uuid) = (app(), f.name.clone(), f.uuid.clone());
                app().spawn(async move { social::social_safety_code_with(&a.state, &uuid).await.map_err(ctx::err) }, move |ui, code| {
                    let how = format!("Ask {name} for theirs in a call. The same code on both sides means only the two of you can read this chat.");
                    show_code(ui, code, &name, &how);
                });
            }
            "remove" => confirm(ui, Pending::Remove(f.uuid.clone(), f.name.clone()), &format!("Remove {}?", f.name), "You can add each other again later.", "Remove"),
            "block" => confirm(
                ui,
                Pending::Block(f.uuid.clone(), f.name.clone()),
                &format!("Block {}?", f.name),
                "This removes them from your friends. They can't send you requests or messages until you unblock them.",
                "Block",
            ),
            _ => {}
        }
        return;
    }
    let Some(gr) = st(|s| s.groups.iter().find(|g| g.id == id).cloned()) else { return };
    match what {
        "call" => party::call_group(ui, &gr.id, &gr.name),
        "code" => {
            let (a, name) = (app(), gr.name.clone());
            app().spawn(async move { party_cmd::group_code_with(&a.state, &gr.id).await.map_err(ctx::err) }, move |ui, code| {
                show_code(ui, code, &name, "Compare it in a call. The same code for everyone means only the people in this group can read it.");
            });
        }
        "add-people" => {
            if gr.members.len() >= MAX_GROUP {
                ctx::toast(ui, "info", "This group is full", &format!("Groups are up to {MAX_GROUP} people."));
                return;
            }
            let picks: Vec<Person> = st(|s| s.friends.iter().filter(|f| !gr.members.iter().any(|(u, _)| same(u, &f.uuid))).map(|f| (f.uuid.clone(), f.name.clone())).collect::<Vec<_>>())
                .into_iter()
                .map(|(u, n)| Person { head: head(&u), uuid: u.into(), name: n.into(), on: false })
                .collect();
            g.set_picks(ModelRc::new(VecModel::from(picks)));
            g.set_sheet("add-member".into());
        }
        "members" => {
            let picks: Vec<Person> = gr.members.iter().filter(|(u, _)| !is_me(u)).map(|(u, n)| Person { head: head(u), uuid: u.into(), name: n.into(), on: false }).collect();
            g.set_picks(ModelRc::new(VecModel::from(picks)));
            g.set_sheet("members".into());
        }
        "rename" => {
            g.set_sheet_text(gr.name.clone().into());
            g.set_sheet("rename".into());
        }
        "leave" => confirm(ui, Pending::Leave(gr.id.clone(), gr.name.clone()), &format!("Leave {}?", gr.name), "Someone in the group can add you again later.", "Leave"),
        _ => {}
    }
}

fn confirm(ui: &AppWindow, pending: Pending, title: &str, body: &str, label: &str) {
    st(|s| s.pending = Some(pending));
    let g = Social::get(ui);
    g.set_confirm_title(title.into());
    g.set_confirm_body(body.into());
    g.set_confirm_label(label.into());
    g.set_busy(false);
    g.set_sheet("confirm".into());
}

/// A group action on Party Chat's server; closes the sheet and reloads the groups when it worked.
fn group_act(path: String, success: Option<String>, then: impl FnOnce(&AppWindow, &Value) + 'static) {
    let a = app();
    let a2 = a.clone();
    if let Some(ui) = a.weak.upgrade() {
        Social::get(&ui).set_busy(true);
    }
    a.spawn(async move { party_cmd::party_api_with(&a2.state, &path, None).await.map_err(ctx::err) }, move |ui, result| {
        let g = Social::get(ui);
        g.set_busy(false);
        match result {
            Ok(v) => {
                if let Some(msg) = success {
                    ctx::toast(ui, "success", &msg, "");
                }
                g.set_sheet("".into());
                then(ui, &v);
                sync_groups(None, true);
            }
            Err(e) => {
                ctx::toast(ui, "error", &e, "");
            }
        }
    });
}

fn do_confirm(ui: &AppWindow) {
    let Some(pending) = st(|s| s.pending.clone()) else {
        Social::get(ui).set_sheet("".into());
        return;
    };
    let g = Social::get(ui);
    let a = app();
    match pending {
        Pending::Remove(uuid, name) => {
            g.set_busy(true);
            act(async move { social::social_remove_with(&a.state, &uuid).await }, Some(format!("Removed {name}")), |ui, _| {
                Social::get(ui).set_busy(false);
                Social::get(ui).set_sheet("".into());
            });
        }
        Pending::Block(uuid, name) => {
            g.set_busy(true);
            act(async move { social::social_block_with(&a.state, &uuid, true).await }, Some(format!("Blocked {name}")), |ui, _| {
                Social::get(ui).set_busy(false);
                Social::get(ui).set_sheet("".into());
            });
        }
        Pending::Leave(gid, name) => {
            let me = st(|s| s.me.clone()).unwrap_or_default();
            let self_id = st(|s| s.groups.iter().find(|g| g.id == gid).and_then(|g| g.members.iter().find(|(u, _)| same(u, &me)).map(|(u, _)| u.clone()))).unwrap_or(me);
            group_act(format!("/groups/remove?group={}&uuid={}", enc(&gid), enc(&self_id)), Some(format!("You left {name}")), move |_, _| {
                st(|s| {
                    if s.sel_id == gid {
                        s.sel_kind.clear();
                        s.sel_id.clear();
                    }
                });
            });
        }
        Pending::Code(code) => {
            g.set_sheet("".into());
            crate::instance_page::copy_text(ui, &code, "Safety code copied");
        }
        Pending::Join(address, name) => {
            g.set_sheet("".into());
            play_on(ui, address, format!("{name}'s server"));
        }
        Pending::RemoveMember(gid, uuid, name) => {
            group_act(format!("/groups/remove?group={}&uuid={}", enc(&gid), enc(&uuid)), Some(format!("Removed {name}")), |_, _| {});
        }
    }
    st(|s| s.pending = None);
}

// ---------------------------------------------------------------- wiring

pub fn init(app: &Arc<App>, ui: &AppWindow) {
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));
    load_prefs(app);
    let g = Social::get(ui);
    FRIENDS_MODEL.with(|m| g.set_friends(ModelRc::from(m.clone())));
    g.set_incoming(ModelRc::new(VecModel::<Person>::default()));
    g.set_outgoing(ModelRc::new(VecModel::<Person>::default()));
    g.set_blocked(ModelRc::new(VecModel::<Person>::default()));
    g.set_groups(ModelRc::new(VecModel::<GroupItem>::default()));
    g.set_gifs(ModelRc::new(VecModel::<GifItem>::default()));
    g.set_can_call(cfg!(windows));
    schedule(Duration::from_millis(600));

    // The Friends page polls every few seconds while it's open.
    ctx::on_page(|_, page| {
        let fast = page == "friends";
        let was = st(|s| std::mem::replace(&mut s.fast, fast));
        if fast && !was {
            refresh();
            sync_groups(None, false);
        }
        redraw();
    });

    let weak = ui.as_weak();
    g.on_filter(move |text| {
        st(|s| s.search = text.to_string());
        if weak.upgrade().is_some() {
            redraw();
        }
    });
    let weak = ui.as_weak();
    g.on_chat(move |uuid| {
        if let Some(ui) = weak.upgrade() {
            open_friend(&ui, &uuid);
        }
    });
    let weak = ui.as_weak();
    g.on_add_friend(move || {
        if let Some(ui) = weak.upgrade() {
            Nav::get(&ui).invoke_show("friends".into());
            let g = Social::get(&ui);
            g.set_sheet_text("".into());
            g.set_sheet("add".into());
        }
    });
    let weak = ui.as_weak();
    g.on_call(move |uuid| {
        if let Some(ui) = weak.upgrade() {
            if let Some(f) = friend(&uuid) {
                party::call_friend(&ui, &f.uuid, &f.name);
            }
        }
    });
    let weak = ui.as_weak();
    g.on_join(move |uuid| {
        if let Some(ui) = weak.upgrade() {
            join_friend(&ui, &uuid);
        }
    });
    let weak = ui.as_weak();
    g.on_select_friend(move |uuid| {
        if let Some(ui) = weak.upgrade() {
            Social::get(&ui).set_gif_open(false);
            open_friend(&ui, &uuid);
        }
    });
    let weak = ui.as_weak();
    g.on_select_group(move |id| {
        if let Some(ui) = weak.upgrade() {
            Social::get(&ui).set_gif_open(false);
            open_group(&ui, &id);
        }
    });
    let weak = ui.as_weak();
    g.on_send(move |text| {
        if let Some(ui) = weak.upgrade() {
            send_text(&ui, text.to_string());
        }
    });
    let a = app.clone();
    g.on_accept(move |uuid| {
        let a = a.clone();
        let name = st(|s| s.incoming.iter().find(|(u, _)| *u == uuid.as_str()).map(|(_, n)| n.clone())).unwrap_or_default();
        let uuid = uuid.to_string();
        act(async move { social::social_accept_with(&a.state, &uuid).await }, Some(format!("You and {name} are friends now")), |_, _| {});
    });
    let a = app.clone();
    g.on_decline(move |uuid| {
        let a = a.clone();
        let uuid = uuid.to_string();
        act(async move { social::social_remove_with(&a.state, &uuid).await }, Some("Request declined".into()), |_, _| {});
    });
    let a = app.clone();
    g.on_cancel_request(move |uuid| {
        let a = a.clone();
        let uuid = uuid.to_string();
        act(async move { social::social_remove_with(&a.state, &uuid).await }, Some("Request cancelled".into()), |_, _| {});
    });
    let a = app.clone();
    g.on_unblock(move |uuid| {
        let a = a.clone();
        let name = st(|s| s.blocked.iter().find(|(u, _)| *u == uuid.as_str()).map(|(_, n)| n.clone())).unwrap_or_default();
        let uuid = uuid.to_string();
        act(async move { social::social_block_with(&a.state, &uuid, false).await }, Some(format!("Unblocked {name}")), |_, _| {});
    });
    let weak = ui.as_weak();
    g.on_chat_action(move |what| {
        if let Some(ui) = weak.upgrade() {
            chat_action(&ui, &what);
        }
    });

    // Sheets.
    let weak = ui.as_weak();
    g.on_close_sheet(move || {
        if let Some(ui) = weak.upgrade() {
            let g = Social::get(&ui);
            if !g.get_busy() {
                g.set_sheet("".into());
            }
        }
    });
    let weak = ui.as_weak();
    g.on_confirm(move || {
        if let Some(ui) = weak.upgrade() {
            do_confirm(&ui);
        }
    });
    let a = app.clone();
    let weak = ui.as_weak();
    g.on_request(move |name| {
        let Some(ui) = weak.upgrade() else { return };
        let name = name.trim().to_string();
        let valid = !name.is_empty() && name.len() <= 16 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid {
            ctx::toast(&ui, "error", "That isn't a Minecraft name", "Names are 1 to 16 letters, numbers or _.");
            return;
        }
        Social::get(&ui).set_busy(true);
        let a = a.clone();
        let n = name.clone();
        act(async move { social::social_request_with(&a.state, &n).await }, Some(format!("Friend request sent to {name}")), |ui, ok| {
            let g = Social::get(ui);
            g.set_busy(false);
            if ok {
                g.set_sheet("".into());
                g.set_sheet_text("".into());
            }
        });
    });
    let weak = ui.as_weak();
    g.on_toggle_pick(move |uuid| {
        let Some(ui) = weak.upgrade() else { return };
        let full = st(|s| {
            if let Some(i) = s.picks.iter().position(|p| p == uuid.as_str()) {
                s.picks.remove(i);
                false
            } else if s.picks.len() >= MAX_GROUP - 1 {
                true
            } else {
                s.picks.push(uuid.to_string());
                false
            }
        });
        if full {
            ctx::toast(&ui, "info", "That's the most a group can have", &format!("Groups are up to {MAX_GROUP} people, you included."));
        }
        draw_picks(&ui);
    });
    let weak = ui.as_weak();
    g.on_open_sheet(move |which| {
        let Some(ui) = weak.upgrade() else { return };
        let g = Social::get(&ui);
        g.set_sheet_text("".into());
        g.set_busy(false);
        if which == "new-group" {
            // A new group starts with nobody picked.
            st(|s| s.picks.clear());
            draw_picks(&ui);
        }
        g.set_sheet(which);
    });
    g.on_create_group(move |name| {
        let name = name.trim().to_string();
        if name.is_empty() {
            return;
        }
        let members = st(|s| s.picks.clone());
        let path = format!("/groups/create?name={}&members={}", enc(&name), members.iter().map(|m| enc(m)).collect::<Vec<_>>().join(","));
        group_act(path, Some(format!("Made {name}")), |ui, v| {
            if let Some(id) = v.get("group").and_then(|g| g.get("id")).and_then(Value::as_str) {
                open_group(ui, id);
            }
        });
    });
    g.on_add_member(move |uuid| {
        let gid = st(|s| s.sel_id.clone());
        let name = friend(&uuid).map(|f| f.name).unwrap_or_default();
        group_act(format!("/groups/add?group={}&uuid={}", enc(&gid), enc(&uuid)), Some(format!("Added {name}")), |_, _| {});
    });
    g.on_rename_group(move |name| {
        let name = name.trim().to_string();
        if name.is_empty() {
            return;
        }
        let gid = st(|s| s.sel_id.clone());
        group_act(format!("/groups/rename?group={}&name={}", enc(&gid), enc(&name)), None, |_, _| {});
    });
    let weak = ui.as_weak();
    g.on_remove_member(move |uuid| {
        let Some(ui) = weak.upgrade() else { return };
        let gid = st(|s| s.sel_id.clone());
        let name = st(|s| s.groups.iter().find(|g| g.id == gid).and_then(|g| g.members.iter().find(|(u, _)| *u == uuid.as_str()).map(|(_, n)| n.clone()))).unwrap_or_default();
        let group = st(|s| s.groups.iter().find(|g| g.id == gid).map(|g| g.name.clone())).unwrap_or_default();
        confirm(&ui, Pending::RemoveMember(gid, uuid.to_string(), name.clone()), &format!("Remove {name}?"), &format!("They stop getting {group}'s messages and calls."), "Remove");
    });

    // GIFs.
    let weak = ui.as_weak();
    g.on_gif_toggle(move || {
        let Some(ui) = weak.upgrade() else { return };
        let g = Social::get(&ui);
        let open = !g.get_gif_open();
        g.set_gif_open(open);
        if open && st(|s| s.gif_results.is_empty() && !s.gif_busy) {
            st(|s| s.gif_query.clear());
            gif_load(false);
        }
    });
    g.on_gif_search(move |text| {
        let text = text.trim().chars().take(50).collect::<String>();
        GIF_TIMER.with(|t| {
            t.start(slint::TimerMode::SingleShot, Duration::from_millis(350), move || {
                if st(|s| s.gif_query != text) {
                    st(|s| s.gif_query = text.clone());
                    gif_load(false);
                }
            })
        });
    });
    g.on_gif_more(|| gif_load(true));
    let weak = ui.as_weak();
    g.on_gif_pick(move |id| {
        if let Some(ui) = weak.upgrade() {
            Social::get(&ui).set_gif_open(false);
            send_text(&ui, format!("[gif:{id}]"));
        }
    });

    party::init(app, ui);
}

fn draw_picks(ui: &AppWindow) {
    let picks: Vec<Person> = st(|s| s.friends.iter().map(|f| (f.uuid.clone(), f.name.clone(), s.picks.contains(&f.uuid))).collect::<Vec<_>>())
        .into_iter()
        .map(|(u, n, on)| Person { head: head(&u), uuid: u.into(), name: n.into(), on })
        .collect();
    let g = Social::get(ui);
    set_model(&g.get_picks(), picks, |m| g.set_picks(m));
}

#[cfg(test)]
mod join_tests {
    use super::*;

    fn said(from: &str, text: &str, minutes_ago: i64) -> Msg {
        Msg { id: 0, from: from.into(), text: text.into(), time: chrono::Utc::now().timestamp_millis() - minutes_ago * 60_000, sealed: false }
    }

    fn invited(messages: &[Msg]) -> Option<String> {
        match join_state(messages) {
            Some(Join::Invite(address)) => Some(address),
            _ => None,
        }
    }

    #[test]
    fn invites_only_answer_your_own_ask() {
        st(|s| s.me = Some("me".into()));
        let invite = "[join-invite:play.example.net]";
        assert_eq!(invited(&[said("me", ASK, 3), said("them", invite, 1)]).as_deref(), Some("play.example.net"));
        assert_eq!(invited(&[said("me", ASK, 3), said("them", "sure", 2), said("them", invite, 1)]).as_deref(), Some("play.example.net"));
        assert_eq!(invited(&[said("them", invite, 1)]), None, "never asked");
        assert_eq!(invited(&[said("me", "hi", 2), said("them", invite, 1)]), None, "an ordinary message isn't an ask");
        assert_eq!(invited(&[said("me", ASK, 30), said("them", invite, 1)]), None, "asked long ago");
        assert_eq!(invited(&[said("me", ASK, 9), said("me", DECLINE, 5), said("them", invite, 1)]), None);
    }
}
