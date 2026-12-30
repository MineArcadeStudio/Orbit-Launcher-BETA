//! The Servers page: Minecraft servers on this PC for your friends (`core::hosting`), who may join them, and the
//! friends' servers you're a member of. Runs on the UI thread; events from the backend keep it current.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use orbit_launcher_lib::commands::hosting::{self as host, CreateArgs, Listing, Mine};
use orbit_launcher_lib::commands::{instance as inst, launch, system, versions};
use orbit_launcher_lib::core::hosting::{can_host, dashed, Kind, Person as Member, State, DOMAIN};
use orbit_launcher_lib::core::instance::QuickPlay;
use slint::{ComponentHandle, Global, Model, ModelRc, SharedString, VecModel};

use crate::ctx::{self, App};
use crate::{instance_page, server_files, AppWindow, Create, HostRow, Hosting, LogLine, Nav, Person};

const EULA: &str = "https://aka.ms/MinecraftEULA";
const LOG_LINES: usize = 600;
/// While the page is open: friends' servers going on and offline.
const LOOK_EVERY: Duration = Duration::from_secs(20);

#[derive(Default)]
struct St {
    list: Listing,
    loaded: bool,
    loading: bool,
    /// (name, a friend's)
    sel: Option<(String, bool)>,
    /// Whether members can reach a running server, and why not.
    online: HashMap<String, Result<(), String>>,
    versions: Vec<String>,
    /// Instances a server can be made from: (id, name).
    instances: Vec<(String, String)>,
    log: Rc<VecModel<LogLine>>,
    timer: slint::Timer,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
    static APP: RefCell<Option<Arc<App>>> = const { RefCell::new(None) };
}

fn st<R>(f: impl FnOnce(&mut St) -> R) -> R {
    ST.with(|s| f(&mut s.borrow_mut()))
}

fn app() -> Arc<App> {
    APP.with(|a| a.borrow().clone()).expect("servers::init ran")
}

fn mine() -> Option<Mine> {
    st(|s| match &s.sel {
        Some((name, false)) => s.list.own.iter().find(|o| o.name == *name).cloned(),
        _ => None,
    })
}

// ---------- drawing ----------

fn playing(n: usize) -> String {
    match n {
        0 => "nobody on yet".into(),
        n => format!("{n} playing"),
    }
}

fn state_word(state: State) -> &'static str {
    match state {
        State::Stopped => "stopped",
        State::Starting => "starting",
        State::Running => "running",
        State::Stopping => "stopping",
    }
}

fn own_sub(m: &Mine) -> String {
    let Some(server) = &m.here else { return "On another PC".into() };
    match m.state {
        State::Stopped => host::plays(server),
        State::Starting => "Starting".into(),
        State::Running => format!("Running, {}", playing(m.players.len())),
        State::Stopping => "Stopping".into(),
    }
}

/// The line under the open server's name.
fn status(m: &Mine, online: Option<&Result<(), String>>) -> String {
    let Some(server) = &m.here else { return "This server was made on another PC. Start it from there.".into() };
    let plays = host::plays(server);
    if !m.yours && m.state == State::Stopped {
        return format!("{plays}. {} made this server. Switch to that account to run it.", server.owner.name);
    }
    match m.state {
        State::Stopped => format!("{plays}. Not running."),
        State::Starting => format!("{plays}. Starting, which takes longest the first time."),
        State::Stopping => "Saving the world.".into(),
        State::Running => {
            let who = if m.players.is_empty() { "Nobody on yet".to_string() } else { format!("Playing: {}", m.players.join(", ")) };
            match online {
                Some(Ok(())) => format!("{plays}. Members can join. {who}."),
                Some(Err(why)) => format!("{plays}. Only you can join right now. {why}"),
                None => format!("{plays}. Opening it for your members."),
            }
        }
    }
}

fn people(list: impl IntoIterator<Item = (String, String)>) -> ModelRc<Person> {
    let app = app();
    let model = Rc::new(VecModel::from(
        list.into_iter().map(|(uuid, name)| Person { uuid: uuid.into(), name: name.into(), head: Default::default(), on: false }).collect::<Vec<_>>(),
    ));
    for i in 0..model.row_count() {
        let Some(p) = model.row_data(i) else { continue };
        let m = model.clone();
        app.head(&p.uuid, move |_, head| {
            if let Some(mut row) = m.row_data(i) {
                row.head = head;
                m.set_row_data(i, row);
            }
        });
    }
    ModelRc::from(model)
}

pub(crate) fn redraw(ui: &AppWindow) {
    let g = Hosting::get(ui);
    let app = app();
    st(|s| {
        for o in &mut s.list.own {
            o.state = app.state.hosting.state(&o.name);
            o.players = app.state.hosting.players(&o.name);
        }
    });
    let (own, joined, note, loaded) = st(|s| {
        let own: Vec<HostRow> = s.list.own.iter().map(|o| HostRow { name: o.name.clone().into(), sub: own_sub(o).into(), on: o.state == State::Running }).collect();
        let joined: Vec<HostRow> = s
            .list
            .joined
            .iter()
            .map(|j| {
                let sub = if j.online { format!("{}, online", j.owner.name) } else { format!("{}, offline", j.owner.name) };
                HostRow { name: j.name.clone().into(), sub: sub.into(), on: j.online }
            })
            .collect();
        (own, joined, s.list.problem.clone().unwrap_or_default(), s.loaded)
    });
    g.set_own(ModelRc::new(VecModel::from(own)));
    g.set_joined(ModelRc::new(VecModel::from(joined)));
    g.set_note(note.into());
    g.set_loaded(loaded);
    g.set_signed_in(app.block(async { app.state.accounts.read().await.active_account().is_some() }));
    draw_open(ui);
}

/// The open server's own part.
fn draw_open(ui: &AppWindow) {
    let g = Hosting::get(ui);
    let sel = st(|s| s.sel.clone());
    server_files::show(ui, &mine().filter(|m| m.here.is_some()).map(|m| m.name).unwrap_or_default());
    let Some((name, joined)) = sel else {
        g.set_sel("".into());
        return;
    };
    g.set_sel(name.as_str().into());
    g.set_sel_joined(joined);
    if joined {
        let Some(j) = st(|s| s.list.joined.iter().find(|j| j.name == name).cloned()) else { return };
        g.set_address(j.address.into());
        g.set_online(j.online);
        g.set_plays(j.plays.as_str().into());
        g.set_state("stopped".into());
        let status = match (j.online, j.plays.as_str()) {
            (true, "") => format!("{}'s server. It's online.", j.owner.name),
            (true, plays) => format!("{}'s server. {plays}, online.", j.owner.name),
            _ => format!("{}'s server. It's offline until they start it.", j.owner.name),
        };
        g.set_status(status.into());
        return;
    }
    let Some(m) = mine() else { return };
    g.set_status(st(|s| status(&m, s.online.get(&m.name))).into());
    g.set_address(m.address.as_str().into());
    g.set_state(state_word(m.state).into());
    g.set_here(m.here.is_some());
    g.set_yours(m.yours);
    if let Some(server) = &m.here {
        g.set_plays(host::plays(server).into());
        g.set_owner_name(server.owner.name.as_str().into());
        g.set_memory(server.memory_mb as f32);
        let weak = ui.as_weak();
        app().head(&server.owner.uuid, move |_, head| {
            if let Some(ui) = weak.upgrade() {
                Hosting::get(&ui).set_owner_head(head);
            }
        });
    }
    let members: Vec<(String, String)> = m.members.iter().map(|p| (p.uuid.clone(), p.name.clone())).collect();
    let shown: Vec<(String, String)> = g.get_members().iter().map(|p| (p.uuid.to_string(), p.name.to_string())).collect();
    if members != shown {
        g.set_members(people(members));
    }
}

/// "[12:00:01 WARN]: ..." (Paper) or "[12:00:01] [Server thread/WARN]: ..." (Minecraft's own).
fn tone(line: &str) -> i32 {
    let head = line.split_once("]: ").map_or("", |(h, _)| h);
    if head.ends_with("ERROR") || head.ends_with("FATAL") || line.starts_with("Caused by:") || line.trim_start().starts_with("at ") {
        2
    } else if head.ends_with("WARN") {
        1
    } else {
        0
    }
}

fn draw_log(ui: &AppWindow) {
    let lines = match st(|s| s.sel.clone()) {
        Some((name, false)) => app().state.hosting.log(&name),
        _ => vec![],
    };
    let g = Hosting::get(ui);
    let log = st(|s| s.log.clone());
    log.set_vec(lines.iter().map(|l| LogLine { text: l.as_str().into(), tone: tone(l) }).collect::<Vec<_>>());
    g.set_log_count(0);
    g.set_log_count(log.row_count() as i32);
}

// ---------- loading ----------

pub fn refresh(ui: &AppWindow) {
    if st(|s| std::mem::replace(&mut s.loading, true)) {
        return;
    }
    let _ = ui;
    let a = app();
    let a2 = a.clone();
    a.spawn(async move { host::hosting_list_with(&a2.state).await }, |ui, list| {
        let gone = st(|s| {
            s.loading = false;
            s.loaded = true;
            // one failed look doesn't take friends' servers off the page
            let joined = if list.problem.is_some() { std::mem::take(&mut s.list.joined) } else { list.joined.clone() };
            s.list = Listing { joined, ..list };
            let there = match &s.sel {
                Some((n, false)) => s.list.own.iter().any(|o| o.name == *n),
                Some((n, true)) => s.list.joined.iter().any(|o| o.name == *n),
                None => false,
            };
            if !there {
                s.sel = s.list.own.first().map(|o| (o.name.clone(), false)).or(s.list.joined.first().map(|j| (j.name.clone(), true)));
            }
            !there
        });
        redraw(ui);
        if gone {
            draw_log(ui);
        } else {
            server_files::look_again(ui);
        }
    });
}

fn select(ui: &AppWindow, name: &str, joined: bool) {
    let sel = Some((name.to_string(), joined));
    if st(|s| s.sel == sel) {
        return;
    }
    server_files::ask_first(ui, |ui| {
        st(|s| s.sel = sel);
        draw_open(ui);
        draw_log(ui);
    });
}

fn on_event(ui: &AppWindow, event: &str, v: &serde_json::Value) {
    let name = v["name"].as_str().unwrap_or("");
    match event {
        "hosting://log" => {
            if st(|s| s.sel.as_ref().is_some_and(|(n, joined)| n == name && !joined)) {
                let line = v["line"].as_str().unwrap_or("");
                let log = st(|s| s.log.clone());
                if log.row_count() >= LOG_LINES {
                    log.remove(0);
                }
                log.push(LogLine { text: line.into(), tone: tone(line) });
                let g = Hosting::get(ui);
                // counts on past the cap, so the view still follows
                g.set_log_count(g.get_log_count().wrapping_add(1).max(1));
            }
        }
        "hosting://players" => redraw(ui),
        "hosting://whitelist" => on_whitelist(name, v["player"].as_str().unwrap_or(""), v["added"] == true),
        "hosting://state" => {
            if v["state"] != "running" {
                st(|s| s.online.remove(name));
            }
            if v["state"] == "starting" {
                draw_log(ui);
            }
            redraw(ui);
            if let Some(why) = v["why"].as_str() {
                ctx::toast(ui, "error", &format!("{name} stopped"), why);
            }
        }
        "hosting://online" => {
            let now = if v["online"] == true { Ok(()) } else { Err(v["why"].as_str().unwrap_or("").to_string()) };
            let first = now.is_ok() && st(|s| !matches!(s.online.get(name), Some(Ok(()))));
            st(|s| s.online.insert(name.to_string(), now));
            redraw(ui);
            if first {
                ctx::toast(ui, "success", &format!("{name} is online"), "Your members can join.");
            }
        }
        _ => {}
    }
}

// ---------- doing ----------

/// Runs something for the open sheet: busy while it runs, its error in the sheet, and the sheet closes when it worked.
pub(crate) fn act<T: Send + 'static>(ui: &AppWindow, fut: impl std::future::Future<Output = orbit_launcher_lib::error::Result<T>> + Send + 'static, done: impl FnOnce(&AppWindow, T) + 'static) {
    let g = Hosting::get(ui);
    g.set_busy(true);
    g.set_error("".into());
    app().spawn(async move { fut.await.map_err(ctx::err) }, move |ui, r| {
        let g = Hosting::get(ui);
        g.set_busy(false);
        ctx::progress(ui, "", -1.0);
        match r {
            Ok(v) => {
                g.set_sheet("".into());
                done(ui, v);
            }
            // Remove has no sheet to show it in
            Err(e) if g.get_sheet().is_empty() => {
                ctx::toast(ui, "error", "That didn't work", &e);
            }
            Err(e) => g.set_error(e.into()),
        }
    });
}

fn new_server(ui: &AppWindow) {
    let g = Hosting::get(ui);
    let a = app();
    if a.block(async { a.state.accounts.read().await.active_account().is_none() }) {
        crate::Accounts::get(ui).invoke_open_menu();
        return;
    }
    g.set_new_name("".into());
    g.set_new_kind(0);
    g.set_eula(false);
    g.set_error("".into());
    g.set_new_memory(4096f32.min(g.get_memory_top()));
    g.set_versions_state("loading".into());
    g.set_sheet("new".into());
    let a2 = a.clone();
    a.spawn(
        async move {
            let list = versions::versions_list_with(&a2.state, false).await?;
            let mut mine = inst::instance_list_with(&a2.state).await;
            mine.sort_by(|a, b| b.last_played.cmp(&a.last_played));
            Ok::<_, orbit_launcher_lib::error::LauncherError>((list.into_iter().map(|v| v.id).filter(|v| can_host(v)).collect::<Vec<_>>(), mine))
        },
        |ui, r| {
            let g = Hosting::get(ui);
            match r {
                Ok((list, mine)) => {
                    let played = mine.first().map(|i| i.game_version.clone());
                    let fits: Vec<_> = mine.into_iter().filter(|i| matches!(i.loader.as_str(), "fabric" | "forge" | "neoforge") && can_host(&i.game_version)).collect();
                    let labels = fits.iter().map(|i| SharedString::from(format!("{} ({} {})", i.name, ctx::loader_label(&i.loader), i.game_version)));
                    g.set_instances(ModelRc::new(VecModel::from(labels.collect::<Vec<_>>())));
                    g.set_instance(0);
                    st(|s| s.instances = fits.into_iter().map(|i| (i.id, i.name)).collect());
                    // the version you play is the one you can join with
                    let at = played.and_then(|p| list.iter().position(|v| *v == p)).unwrap_or(0);
                    g.set_versions(ModelRc::new(VecModel::from(list.iter().map(SharedString::from).collect::<Vec<_>>())));
                    st(|s| s.versions = list);
                    g.set_version(at as i32);
                    g.set_versions_state("ok".into());
                }
                Err(_) => g.set_versions_state("error".into()),
            }
        },
    );
}

fn create(ui: &AppWindow) {
    let g = Hosting::get(ui);
    let game_version = st(|s| s.versions.get(g.get_version().max(0) as usize).cloned()).unwrap_or_default();
    let instance = if g.get_new_kind() == 3 { st(|s| s.instances.get(g.get_instance().max(0) as usize).map(|(id, _)| id.clone())) } else { None };
    let args = CreateArgs {
        name: g.get_new_name().trim_matches('-').to_string(),
        kind: [Kind::Vanilla, Kind::Paper, Kind::Fabric][g.get_new_kind().clamp(0, 2) as usize],
        game_version,
        memory_mb: g.get_new_memory() as u32,
        eula: g.get_eula(),
        instance,
    };
    let a = app();
    act(ui, async move { host::hosting_create_with(&a.host, &a.state, args).await }, |ui, (server, notes)| {
        st(|s| s.sel = Some((server.name.clone(), false)));
        Hosting::get(ui).set_tab(3);
        if let Some(missing) = notes.missing {
            ctx::toast(ui, "info", "The pack isn't complete", &missing);
        }
        ctx::toast(ui, "success", &format!("{} is ready", server.name), match notes.left.len() {
            0 => "Add the people who may join, then start it.".to_string(),
            1 => "1 mod was left out because it only works for players. Add the people who may join, then start it.".to_string(),
            n => format!("{n} mods were left out because they only work for players. Add the people who may join, then start it."),
        }.as_str());
        refresh(ui);
    });
}

fn start(ui: &AppWindow) {
    let Some(m) = mine() else { return };
    Hosting::get(ui).set_tab(0);
    // shown at once; the event says the same a moment later
    Hosting::get(ui).set_state("starting".into());
    let a = app();
    let a2 = a.clone();
    a.spawn(async move { host::hosting_start_with(&a2.host, &a2.state, &m.name).await.map_err(ctx::err) }, |ui, r| {
        ctx::progress(ui, "", -1.0);
        redraw(ui);
        if let Err(e) = r {
            ctx::toast(ui, "error", "Couldn't start the server", &e);
        }
    });
}

fn restart(ui: &AppWindow) {
    let Some(m) = mine() else { return };
    Hosting::get(ui).set_tab(0);
    let a = app();
    let a2 = a.clone();
    a.spawn(async move { host::hosting_restart_with(&a2.host, &a2.state, &m.name).await.map_err(ctx::err) }, |ui, r| {
        ctx::progress(ui, "", -1.0);
        redraw(ui);
        if let Err(e) = r {
            ctx::toast(ui, "error", "Couldn't start the server again", &e);
        }
    });
}

fn member(ui: &AppWindow, uuid: String, add: bool) {
    let Some(m) = mine() else { return };
    let a = app();
    let name = m.name.clone();
    act(ui, async move { host::hosting_member_with(&a.state, &m.name, &uuid, add).await }, move |ui, members| {
        st(|s| {
            if let Some(o) = s.list.own.iter_mut().find(|o| o.name == name) {
                o.members = members;
            }
        });
        draw_open(ui);
    });
}

/// Someone without Orbit (or a friend), by their Minecraft name.
fn add_by_name(ui: &AppWindow) {
    let g = Hosting::get(ui);
    let typed = g.get_add_name().trim().to_string();
    let Some(m) = mine() else { return };
    if typed.is_empty() || g.get_busy() {
        return;
    }
    let a = app();
    let name = m.name.clone();
    act(ui, async move { host::hosting_add_by_name_with(&a.state, &m.name, &typed).await }, move |ui, (player, members)| added(ui, &name, &player, members));
}

fn set_members(ui: &AppWindow, server: &str, members: Vec<Member>) {
    st(|s| {
        if let Some(o) = s.list.own.iter_mut().find(|o| o.name == server) {
            o.members = members;
        }
    });
    draw_open(ui);
}

fn added(ui: &AppWindow, server: &str, player: &str, members: Vec<Member>) {
    set_members(ui, server, members);
    ctx::toast(ui, "success", &format!("{player} can join"), &format!("Send them the address: {server}.{DOMAIN}"));
}

/// Someone used Minecraft's own whitelist command: the members follow it, or the tunnel would still turn them away.
fn on_whitelist(server: &str, player: &str, add: bool) {
    let Some(members) = st(|s| s.list.own.iter().find(|o| o.name == server).map(|o| o.members.clone())) else { return };
    let known = members.iter().find(|m| m.name.eq_ignore_ascii_case(player));
    let a = app();
    let a2 = a.clone();
    let (server, player) = (server.to_string(), player.to_string());
    let (server2, player2) = (server.clone(), player.clone());
    match (add, known) {
        (true, None) => a.spawn(async move { host::hosting_add_by_name_with(&a2.state, &server, &player).await.map_err(ctx::err) }, move |ui, r| match r {
            Ok((player, members)) => added(ui, &server2, &player, members),
            Err(e) => {
                ctx::toast(ui, "error", &format!("{player2} can't join yet"), &e);
            }
        }),
        (false, Some(m)) => {
            let uuid = m.uuid.clone();
            a.spawn(async move { host::hosting_member_with(&a2.state, &server, &uuid, false).await.map_err(ctx::err) }, move |ui, r| match r {
                Ok(members) => set_members(ui, &server2, members),
                Err(e) => {
                    ctx::toast(ui, "error", &format!("{player2} is still a member"), &e);
                }
            })
        }
        _ => {}
    }
}

fn open_add(ui: &AppWindow) {
    let Some(m) = mine() else { return };
    let have: Vec<String> = m.members.iter().map(|p| dashed(&p.uuid)).collect();
    let left = crate::friends::names().into_iter().filter(|(uuid, _)| !have.contains(&dashed(uuid)));
    let g = Hosting::get(ui);
    g.set_picks(people(left));
    g.set_add_name("".into());
    g.set_error("".into());
    g.set_sheet("add".into());
}

/// Joins with the instance that plays the server's version, the last one played first.
fn join(ui: &AppWindow) {
    let g = Hosting::get(ui);
    let plays = g.get_plays().to_string();
    let version = plays.rsplit(' ').next().unwrap_or("").to_string();
    // "Better MC, Forge 1.20.1": the pack, when it was made from one, and what it runs on
    let (pack, runs) = plays.rsplit_once(", ").unwrap_or(("", &plays));
    let (pack, loader) = (pack.to_string(), runs.split(' ').next().unwrap_or("").to_lowercase());
    let here = mine().and_then(|m| m.here);
    let from = here.as_ref().and_then(|s| s.instance.as_ref()).map(|i| i.id.clone()).unwrap_or_default();
    // your own server is right here: no trip through the tunnel
    let address = match here {
        Some(server) => format!("localhost:{}", server.port),
        None => g.get_address().to_string(),
    };
    g.set_joining(true);
    let a = app();
    let a2 = a.clone();
    let wanted = version.clone();
    a.spawn(
        async move {
            let mut fits: Vec<_> = inst::instance_list_with(&a2.state).await.into_iter().filter(|i| i.game_version == wanted).collect();
            // the very instance, then one named like the pack, then one with the loader, then the one played last
            let rank = |i: &orbit_launcher_lib::core::launch::InstanceSummary| (i.id == from, !pack.is_empty() && i.name.contains(&pack), i.loader == loader);
            fits.sort_by(|a, b| rank(b).cmp(&rank(a)).then(b.last_played.cmp(&a.last_played)));
            let Some(i) = fits.into_iter().next() else { return Ok(None) };
            launch::launch_with(&a2.host, &a2.state, i.id, Some(QuickPlay::Multiplayer { address })).await.map_err(ctx::err)?;
            Ok::<_, String>(Some(i.name))
        },
        move |ui, r| {
            Hosting::get(ui).set_joining(false);
            ctx::progress(ui, "", -1.0);
            match r {
                Ok(Some(name)) => {
                    ctx::toast(ui, "info", &format!("Joining with {name}"), "");
                }
                Ok(None) => {
                    let make: Rc<dyn Fn(&AppWindow)> = Rc::new(|ui| Create::get(ui).invoke_new_instance());
                    ctx::toast_with(ui, "error", &format!("You need a Minecraft {version} instance"), "The server runs that version.", "New instance", Some(make));
                }
                Err(e) => {
                    ctx::toast(ui, "error", "Couldn't start the game", &e);
                }
            }
            crate::lobby::refresh();
        },
    );
}

// ---------- closing the launcher ----------

/// May the launcher close now? With a server running it asks first, and closes once the world is saved.
pub fn may_close(ui: &AppWindow) -> bool {
    if server_files::unsaved() {
        server_files::ask_first(ui, |ui| crate::Shell::get(ui).invoke_close_window());
        return false;
    }
    let running = APP.with(|a| a.borrow().as_ref().map(|a| a.state.hosting.running()).unwrap_or_default());
    if running.is_empty() {
        return true;
    }
    let g = Hosting::get(ui);
    if !g.get_busy() {
        g.set_closing(running.join(" and ").into());
        g.set_sheet("close".into());
    }
    false
}

/// For what restarts or replaces the launcher: says so and returns true when a server is in the way.
pub fn in_the_way(ui: &AppWindow) -> bool {
    if server_files::unsaved() {
        ctx::toast(ui, "error", "Save your file first", "A file on the Servers page has changes that aren't saved.");
        return true;
    }
    let running = app().state.hosting.running();
    if running.is_empty() {
        return false;
    }
    ctx::toast(ui, "error", "Stop your server first", &format!("{} runs inside Orbit.", running.join(" and ")));
    true
}

/// What's typed as a name, made into one: "Steve's SMP" is "steves-smp".
fn tidy_name(typed: &str) -> String {
    let mut out = String::new();
    for c in typed.to_lowercase().chars() {
        match c {
            'a'..='z' | '0'..='9' => out.push(c),
            ' ' | '-' | '_' | '.' if !out.is_empty() && !out.ends_with('-') => out.push('-'),
            _ => {}
        }
    }
    out.truncate(24);
    out
}

pub fn init(a: &Arc<App>, ui: &AppWindow) {
    APP.with(|x| *x.borrow_mut() = Some(a.clone()));
    let g = Hosting::get(ui);
    g.set_log(ModelRc::from(st(|s| s.log.clone())));
    g.set_memory_top((crate::total_memory_mb().min(32768) / 512 * 512).max(2048) as f32);

    ctx::on_page(|ui, page| {
        if page == "servers" {
            refresh(ui);
        }
    });
    ctx::on_event(on_event);
    let weak = ui.as_weak();
    st(|s| {
        s.timer.start(slint::TimerMode::Repeated, LOOK_EVERY, move || {
            if let Some(ui) = weak.upgrade() {
                if Nav::get(&ui).get_page() == "servers" && ui.window().is_visible() && !ui.window().is_minimized() {
                    refresh(&ui);
                }
            }
        })
    });

    macro_rules! on {
        ($set:ident, |$ui:ident $(, $arg:ident)*| $body:expr) => {{
            let weak = ui.as_weak();
            g.$set(move |$($arg),*| {
                if let Some(up) = weak.upgrade() {
                    let $ui = &up;
                    $body
                }
            });
        }};
    }
    on!(on_select, |ui, name, joined| select(ui, &name, joined));
    on!(on_new_server, |ui| new_server(ui));
    on!(on_create, |ui| create(ui));
    on!(on_start, |ui| start(ui));
    on!(on_join, |ui| join(ui));
    on!(on_open_add, |ui| open_add(ui));
    on!(on_add_by_name, |ui| add_by_name(ui));
    on!(on_add_member, |ui, uuid| member(ui, uuid.into(), true));
    on!(on_remove_member, |ui, uuid| {
        if !Hosting::get(ui).get_busy() {
            member(ui, uuid.into(), false);
        }
    });
    on!(on_copy, |ui| instance_page::copy_text(ui, &Hosting::get(ui).get_address(), "Copied the address"));
    on!(on_close_sheet, |ui| {
        Hosting::get(ui).set_sheet("".into());
        server_files::sheet_closed();
    });
    on!(on_restart, |ui| restart(ui));
    on!(on_stop, |_ui| {
        if let Some(m) = mine() {
            let a = app();
            let a2 = a.clone();
            a.rt.spawn(async move { host::hosting_stop_with(&a2.host, &a2.state, &m.name).await });
        }
    });
    on!(on_command, |_ui, text| {
        if let Some(m) = mine() {
            let a = app();
            let a2 = a.clone();
            a.spawn(async move { a2.state.hosting.say(&m.name, &text).await.map_err(ctx::err) }, |ui, r| {
                if let Err(e) = r {
                    ctx::toast(ui, "error", "Couldn't send that", &e);
                }
            });
        }
    });
    on!(on_memory_set, |ui, mb| {
        if let Some(m) = mine() {
            if let Err(e) = host::hosting_memory_with(&app().state, &m.name, mb as u32) {
                ctx::toast(ui, "error", "Couldn't save that", &ctx::err(e));
            }
            st(|s| {
                if let Some(server) = s.list.own.iter_mut().find(|o| o.name == m.name).and_then(|o| o.here.as_mut()) {
                    server.memory_mb = mb as u32;
                }
            });
        }
    });
    on!(on_read_eula, |ui| {
        if let Err(e) = system::open_url_with(EULA) {
            ctx::toast(ui, "error", "Couldn't open your browser", &ctx::err(e));
        }
    });
    on!(on_delete, |ui| {
        if let Some(m) = mine() {
            let a = app();
            act(ui, async move { host::hosting_delete_with(&a.state, &m.name).await }, |ui, _| {
                st(|s| s.sel = None);
                refresh(ui);
            });
        }
    });
    on!(on_stop_and_close, |ui| {
        Hosting::get(ui).set_busy(true);
        let a = app();
        let a2 = a.clone();
        a.spawn(async move { host::hosting_stop_all_with(&a2.host, &a2.state).await }, |_, _| {
            let _ = slint::quit_event_loop();
        });
    });
    g.on_tidy_name(|t| tidy_name(&t).into());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_tidied_while_typing() {
        for (typed, tidy) in [("Steve's SMP", "steves-smp"), ("a--b", "a-b"), ("-a", "a"), ("ab ", "ab-"), ("héllo", "hllo"), ("x".repeat(40).as_str(), "x".repeat(24).as_str())] {
            assert_eq!(tidy_name(typed), tidy);
        }
    }

    #[test]
    fn console_colours() {
        assert_eq!(tone("[12:00:01 WARN]: x"), 1);
        assert_eq!(tone("[12:00:01] [Server thread/ERROR]: x"), 2);
        assert_eq!(tone("[12:00:01] [Server thread/INFO]: <Bob> ERROR"), 0);
    }
}
