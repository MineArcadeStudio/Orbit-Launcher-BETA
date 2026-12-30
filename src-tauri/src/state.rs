//! Shared application state handed to every Tauri command.

use std::sync::Arc;

use tokio::sync::RwLock;

use crate::core::auth::AccountStore;
use crate::core::config::Settings;
use crate::core::download::ProgressSink;
use crate::core::instance::InstanceStore;
use crate::core::launch::{GameEvent, GameEventSink};
use crate::core::paths::AppPaths;
use crate::error::Result;

/// What the launcher runs inside: the Tauri app, or a native front end that brings its own
/// event channel and owns the state itself. Commands that report progress or watch a game
/// take one of these, so the same launch chain serves both.
#[derive(Clone)]
pub enum Host {
    Tauri(tauri::AppHandle),
    Native {
        /// Gets every event the Tauri app would emit, by the same name and with the same payload.
        emit: Arc<dyn Fn(&str, serde_json::Value) + Send + Sync>,
        state: Arc<AppState>,
    },
}

impl Host {
    /// Send an event to the front end. Best effort, like `app.emit`: a payload that can't be
    /// serialised is dropped.
    pub fn emit<T: serde::Serialize>(&self, event: &str, payload: T) {
        // Tauri wants a `Clone` payload; as a `Value` any payload is, and the JSON the web UI
        // gets is the same.
        let Ok(value) = serde_json::to_value(payload) else { return };
        match self {
            Host::Tauri(app) => {
                use tauri::Emitter;
                let _ = app.emit(event, value);
            }
            Host::Native { emit, .. } => emit(event, value),
        }
    }

    /// Run f with the AppState (Tauri: app.state::<AppState>(); Native: the Arc).
    pub fn with_state<R>(&self, f: impl FnOnce(&AppState) -> R) -> R {
        match self {
            Host::Tauri(app) => {
                use tauri::Manager;
                f(&app.state::<AppState>())
            }
            Host::Native { state, .. } => f(state),
        }
    }

    /// Await `f` with the AppState. For work that outlives the call that started it (a game
    /// exiting, orphaned games), where only the host is still around.
    async fn with_state_async<F>(&self, f: F)
    where
        F: for<'a> FnOnce(&'a AppState) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>>,
    {
        match self {
            Host::Tauri(app) => {
                use tauri::Manager;
                let state = app.state::<AppState>();
                f(&state).await
            }
            Host::Native { state, .. } => f(state).await,
        }
    }
}

impl From<&tauri::AppHandle> for Host {
    fn from(app: &tauri::AppHandle) -> Self {
        Host::Tauri(app.clone())
    }
}

/// One running game.
pub struct GameSession {
    pub instance_id: String,
    pub pid: u32,
    /// Sending `()` makes the watcher kill the game; taken once a stop was asked for.
    pub stop: Option<tokio::sync::oneshot::Sender<()>>,
}

pub struct AppState {
    /// Shared HTTP client with sane timeouts and a descriptive user agent.
    pub http: reqwest::Client,
    /// Where everything lives on disk.
    pub paths: AppPaths,
    pub settings: RwLock<Settings>,
    pub instances: RwLock<InstanceStore>,
    pub accounts: RwLock<AccountStore>,
    /// Held while a Microsoft token is being refreshed, so two commands needing
    /// a fresh token at once don't both redeem the same refresh token.
    pub token_refresh: tokio::sync::Mutex<()>,
    /// Every running game process, by session id. One instance can run several
    /// times at once (multi-launching), so a session, not an instance, is a game.
    pub sessions: tokio::sync::Mutex<std::collections::HashMap<u64, GameSession>>,
    /// The server each running game is on (by instance id), as its log says: what the launcher sends a
    /// friend who asked to join. Only ever sent to a friend the player said yes to.
    pub game_servers: std::sync::Mutex<std::collections::HashMap<String, String>>,
    /// The id the next launch gets.
    pub next_session: std::sync::atomic::AtomicU64,
    /// Discord Rich Presence (a no-op without an application ID).
    pub presence: crate::core::discord::Presence,
    /// Friends through Orbit Client's server: where it is, and the sign-in.
    pub social: crate::core::social::Social,
    /// End-to-end encryption of friend messages: this PC's keys and the friends'.
    pub sealed: crate::core::sealed::Sealed,
    /// Party Chat's voice link while in a call (see `core::party`).
    pub party_voice: crate::core::party::PartyVoice,
    /// Minecraft servers running on this PC (see `core::hosting`).
    pub hosting: crate::core::hosting::Hosting,
    /// Instance folders renamed at start-up, `(old id, new id)`, for the UI to carry its
    /// per-instance preferences over (taken once by `instance_take_renames`).
    pub renamed_folders: std::sync::Mutex<Vec<(String, String)>>,
}

impl AppState {
    pub fn new(paths: AppPaths) -> Result<Self> {
        paths.ensure()?;

        let settings = Settings::load(&paths)?;
        let mut instances = InstanceStore::load(&paths)?;
        instances.reconcile(&paths)?;
        // Instances from before 0.6.10 sit in random-looking folders; give them their names.
        // Not ones a game left running by an earlier launcher may still have open.
        let running: Vec<String> = crate::core::launch::load_running(&paths).into_iter().map(|g| g.instance_id).collect();
        let renamed_folders = instances.name_folders(&paths, &running);
        let accounts = AccountStore::load(&paths)?;

        let http = reqwest::Client::builder()
            .user_agent(crate::USER_AGENT)
            .timeout(std::time::Duration::from_secs(120))
            .connect_timeout(std::time::Duration::from_secs(20))
            .pool_max_idle_per_host(16)
            .redirect(reqwest::redirect::Policy::limited(10))
            .build()
            .map_err(crate::error::LauncherError::from)?;

        let presence = crate::core::discord::Presence::start(settings.discord_rich_presence);

        Ok(Self {
            sealed: crate::core::sealed::Sealed::new(&paths.root),
            http,
            paths,
            settings: RwLock::new(settings),
            instances: RwLock::new(instances),
            accounts: RwLock::new(accounts),
            token_refresh: tokio::sync::Mutex::new(()),
            sessions: tokio::sync::Mutex::new(std::collections::HashMap::new()),
            game_servers: std::sync::Mutex::new(std::collections::HashMap::new()),
            next_session: std::sync::atomic::AtomicU64::new(1),
            presence,
            social: Default::default(),
            party_voice: Default::default(),
            hosting: Default::default(),
            renamed_folders: std::sync::Mutex::new(renamed_folders),
        })
    }

    /// The instance id of every running game, once per game (an instance running twice is listed twice).
    pub async fn running_games(&self) -> Vec<String> {
        let sessions = self.sessions.lock().await;
        let mut ids: Vec<(u64, String)> = sessions
            .iter()
            .filter(|(_, game)| game.pid != 0)
            .map(|(session, game)| (*session, game.instance_id.clone()))
            .collect();
        ids.sort();
        ids.into_iter().map(|(_, id)| id).collect()
    }

    /// Whether any game of this instance is running (or starting).
    pub async fn is_running(&self, instance_id: &str) -> bool {
        self.sessions.lock().await.values().any(|game| game.instance_id == instance_id)
    }

    /// Current Modrinth base url, honouring user settings.
    pub async fn modrinth_base(&self) -> String {
        self.settings.read().await.modrinth_api_url.clone()
    }

    /// Put the featured server (farms.minearcade.org by default) at the top of a
    /// new instance's in-game multiplayer list. Best effort: a list that can't
    /// be written never stops an instance from being created.
    pub async fn seed_server_list(&self, game_dir: &std::path::Path) {
        let address = self.settings.read().await.featured_server.clone();
        if let Err(error) = crate::core::servers::ensure_server(
            game_dir,
            crate::core::config::DEFAULT_SERVER_NAME,
            &address,
        ) {
            log::warn!("could not add {address} to the server list: {error}");
        }
    }

    /// Add the play time of games a previous launcher run started but never saw exit
    /// (see [`crate::core::launch::RunningGame`]). One still running is checked again every
    /// 30 seconds until it's gone; the time is only credited then.
    pub fn adopt_orphaned_games(&self, host: &Host) {
        use crate::core::launch;
        let orphans = launch::load_running(&self.paths);
        if orphans.is_empty() {
            return;
        }
        let host = host.clone();
        tauri::async_runtime::spawn(async move {
            host.with_state_async(move |state| Box::pin(Self::adopt(state, orphans))).await;
        });
    }

    async fn adopt(state: &AppState, mut orphans: Vec<crate::core::launch::RunningGame>) {
        use crate::core::launch;
        {
            loop {
                let mut still_running = Vec::new();
                for game in orphans {
                    if launch::java_is_running(game.pid).await {
                        still_running.push(game);
                        continue;
                    }
                    let mut store = state.instances.write().await;
                    if let Ok(instance) = store.get_mut(&game.instance_id) {
                        let game_dir = crate::core::instance::game_dir(&state.paths, instance);
                        let secs = launch::orphan_play_secs(&game, &game_dir);
                        log::info!("adding {secs}s of play time to {} from a game the launcher didn't see exit", game.instance_id);
                        instance.play_time_secs = instance.play_time_secs.saturating_add(secs);
                        if let Err(error) = store.persist(&state.paths, &game.instance_id) {
                            log::warn!("couldn't save play time for {}: {error}", game.instance_id);
                        }
                    }
                    launch::forget_running(&state.paths, &game);
                }
                if still_running.is_empty() {
                    break;
                }
                orphans = still_running;
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            }
        }
    }

    /// A progress sink that forwards snapshots to the frontend.
    pub fn sink(&self, host: &Host) -> ProgressSink {
        let host = host.clone();
        Arc::new(move |progress| {
            host.emit("download://progress", progress);
        })
    }

    /// A sink for game console output and process lifecycle events.
    ///
    /// Output goes out as `game://output` and the final status as `game://exit`,
    /// which is what the in-app console listens to. On exit the game's session is
    /// dropped and its length added to the instance's play time (and saved) first, so
    /// the UI's refresh on `game://exit` already shows both.
    pub fn game_sink(&self, host: &Host) -> GameEventSink {
        let host = host.clone();
        Arc::new(move |event| match event {
            GameEvent::Output(output) => {
                // Discord follows the game: where the log says the player went.
                host.with_state(|state| {
                    state.presence.game_log(&output.instance_id, &output.line);
                    if let Some(address) = crate::core::discord::raw_address_from_log(&output.line) {
                        if let Ok(mut servers) = state.game_servers.lock() {
                            match address {
                                Some(address) => servers.insert(output.instance_id.clone(), address),
                                None => servers.remove(&output.instance_id),
                            };
                        }
                    }
                });
                host.emit("game://output", output);
            }
            GameEvent::Exit(exit) => {
                let host = host.clone();
                tauri::async_runtime::spawn(async move {
                    let finished = exit.clone();
                    host.with_state_async(move |state| Box::pin(Self::game_exited(state, finished))).await;
                    host.emit("game://exit", exit);
                });
            }
        })
    }

    /// A game's process is gone: drop its session and save what it changed, before the UI hears of it.
    async fn game_exited(state: &AppState, exit: crate::core::launch::GameExit) {
        {
            let mut sessions = state.sessions.lock().await;
            sessions.remove(&exit.session);
            if !sessions.values().any(|game| game.instance_id == exit.instance_id) {
                state.presence.game_stopped(&exit.instance_id);
                if let Ok(mut servers) = state.game_servers.lock() {
                    servers.remove(&exit.instance_id);
                }
            }
        }
        // Game settings sync: what the player changed in this game becomes the shared settings.
        // Not while another copy of the instance still runs (that one will close later).
        if state.settings.read().await.sync_game_options && !state.is_running(&exit.instance_id).await {
            let instance = state.instances.read().await.get(&exit.instance_id).ok().cloned();
            if let Some(instance) = instance.filter(|i| i.settings.sync_options) {
                let game_dir = crate::core::instance::game_dir(&state.paths, &instance);
                if let Err(error) =
                    crate::core::options_sync::collect(&state.paths, &game_dir, &instance.game_version, &instance.name)
                {
                    log::warn!("settings sync: couldn't save {}'s settings: {error}", instance.id);
                }
            }
        }
        {
            let mut store = state.instances.write().await;
            if let Ok(instance) = store.get_mut(&exit.instance_id) {
                instance.play_time_secs = instance.play_time_secs.saturating_add(exit.play_secs);
                instance.last_played = Some(chrono::Utc::now().to_rfc3339());
                if let Err(error) = store.persist(&state.paths, &exit.instance_id) {
                    log::warn!("couldn't save play time for {}: {error}", exit.instance_id);
                }
            }
        }
    }
}
