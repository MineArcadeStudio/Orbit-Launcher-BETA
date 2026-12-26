//! Party Chat (beta): calls with friends and groups through Party Chat's server, and the voice link to its
//! relay (`core::party`, through the native Host: frames from the party come back as `party-voice` events).
//!
//! The sound itself (microphone, speakers, Opus, echo and noise, the ringtone) is in `voice`. While a game with
//! Orbit Client has the call, the launcher lets go of the devices and only shows the call.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use orbit_launcher_lib::commands::party as cmd;
use serde_json::Value;
use slint::{ComponentHandle, Global, Model, ModelRc, VecModel};

use super::voice::{self, VoicePrefs};
use super::{head, same, st as social_st};
use crate::ctx::{self, App};
use crate::{AppWindow, CallInvite, CallMember, Party};

const IDLE: Duration = Duration::from_secs(4);
const ACTIVE: Duration = Duration::from_secs(1);
static RINGTONE: &[u8] = include_bytes!("../../../../src/assets/sounds/ringtone.ogg");

/// The call's audio while the launcher has it. Friends' frames come in on the voice link's thread.
static CALL: Mutex<Option<voice::Call>> = Mutex::new(None);

fn audio<R>(f: impl FnOnce(&voice::Call) -> R) -> Option<R> {
    CALL.lock().ok()?.as_ref().map(f)
}

/// Lets go of the microphone and speakers.
fn stop_audio() {
    if let Ok(mut c) = CALL.lock() {
        *c = None;
    }
}

/// A `party-voice` event: one frame from someone in the call.
pub fn hear(frame: &Value) {
    let number = |k: &str| frame.get(k).and_then(Value::as_u64);
    let (Some(slot), Some(seq), Some(data)) = (number("slot"), number("seq"), frame.get("data").and_then(Value::as_array)) else { return };
    let opus: Vec<u8> = data.iter().filter_map(|b| Some(b.as_u64()? as u8)).collect();
    audio(|c| c.hear(slot as u32, seq as u16, &opus));
}

/// Settings > Voice chat changed: works straight away, also in a call.
pub fn set_voice_prefs(prefs: VoicePrefs) {
    audio(|c| c.set_prefs(prefs));
}

#[derive(Default)]
struct Pt {
    party: Option<Value>,
    invites: Vec<Value>,
    groups: HashMap<String, u64>,
    voice_key: String,
    problem: String,
    game_has_call: bool,
    game_running: bool,
    started: Option<Instant>,
    muted: bool,
    deafened: bool,
    moving: bool,
    leaving: bool,
    answering: String,
    polling: bool,
    /// Party id -> its incoming-call notification.
    /// Who was talking at the last draw (so the 150 ms tick only redraws on a change).
    talking: Vec<String>,
}

thread_local! {
    static PT: RefCell<Pt> = RefCell::new(Pt::default());
    static TIMER: slint::Timer = slint::Timer::default();
    static TICK: slint::Timer = slint::Timer::default();
    static APP: RefCell<Option<Arc<App>>> = const { RefCell::new(None) };
    static RING: RefCell<Option<voice::Ring>> = const { RefCell::new(None) };
}

fn pt<R>(f: impl FnOnce(&mut Pt) -> R) -> R {
    PT.with(|p| f(&mut p.borrow_mut()))
}

fn app() -> Arc<App> {
    APP.with(|a| a.borrow().clone().expect("party::init ran"))
}

fn me_is(uuid: &str) -> bool {
    social_st(|s| s.me.as_deref().map(|me| same(me, uuid)).unwrap_or(false))
}

fn list(v: Option<&Value>, key: &str) -> Vec<Value> {
    v.and_then(|v| v.get(key)).and_then(Value::as_array).cloned().unwrap_or_default()
}

fn text(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

fn name_of(v: &Value) -> String {
    // The friend list has the real name; the call server may only know a placeholder for people it hasn't seen.
    if let Some(k) = super::known_name(&text(v, "uuid")) { return k; }
    let n = text(v, "name");
    if n.is_empty() { text(v, "uuid").chars().take(8).collect() } else { n }
}

// ---------------------------------------------------------------- what the friends page asks

pub fn has_party() -> bool {
    pt(|p| p.party.is_some())
}

pub fn in_call_uuids() -> Vec<String> {
    pt(|p| list(p.party.as_ref(), "members").iter().map(|m| text(m, "uuid")).collect())
}

pub fn ringing_uuids() -> Vec<String> {
    pt(|p| list(p.party.as_ref(), "ringing").iter().map(|m| text(m, "uuid")).collect())
}

pub fn group_summary() -> HashMap<String, u64> {
    pt(|p| p.groups.clone())
}

/// Another account (or signed out): no call, no link.
pub fn reset() {
    let had = pt(|p| p.party.is_some() || !p.voice_key.is_empty());
    pt(|p| *p = Pt::default());
    stop_audio();
    ring(false);
    if had {
        let a = self::app();
        let a2 = a.clone();
        a.spawn(async move { cmd::party_voice_stop_with(&a2.state).await }, |_, _| {});
    }
}

// ---------------------------------------------------------------- polling

fn schedule(after: Duration) {
    TIMER.with(|t| t.start(slint::TimerMode::SingleShot, after, poll));
}

pub fn refresh() {
    schedule(Duration::ZERO);
}

fn poll() {
    if pt(|p| p.polling) {
        return;
    }
    if social_st(|s| s.me.is_none()) {
        schedule(IDLE);
        return;
    }
    pt(|p| p.polling = true);
    let a = app();
    let a2 = a.clone();
    a.spawn(
        async move {
            let state = cmd::party_poll_with(&a2.state).await.map_err(ctx::err)?;
            let game = cmd::party_game_running_with(&a2.state).await.unwrap_or(false);
            Ok::<_, String>((state, game))
        },
        |ui, result| {
            pt(|p| p.polling = false);
            // Errors keep the last state; the dock shows nothing new until the server answers again.
            if let Ok((state, game)) = result {
                apply(ui, state, game);
            }
            let busy = pt(|p| p.party.is_some() || !p.invites.is_empty());
            schedule(if busy { ACTIVE } else { IDLE });
        },
    );
}

fn apply(ui: &AppWindow, state: Value, game_running: bool) {
    let party = state.get("party").filter(|p| !p.is_null()).cloned();
    let invites = list(Some(&state), "invites");
    let voice = state.get("voice").filter(|v| !v.is_null()).cloned();
    let groups: HashMap<String, u64> =
        state.get("groups").and_then(Value::as_object).map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_u64()?))).collect()).unwrap_or_default();

    let had = pt(|p| p.party.as_ref().map(|p| text(p, "id")));
    let now = party.as_ref().map(|p| text(p, "id"));
    // Hanging up says so itself.
    if had.is_some() && now.is_none() && !pt(|p| p.leaving) {
        ctx::toast(ui, "info", "The call ended", "");
    }
    if had != now {
        pt(|p| {
            p.started = now.as_ref().map(|_| Instant::now());
        });
    }

    // The launcher has the voice link when the server says the launcher has your side of the call. A server from
    // before devices sends none: then the launcher only steps aside for a running game.
    let holder = voice.as_ref().map(|v| text(v, "device")).filter(|d| !d.is_empty()).unwrap_or_else(|| "legacy".into());
    let here = voice.is_some() && (holder == "launcher" || (holder == "legacy" && !game_running));
    // On its way out (leaving, or moving to the game): the poll after that says who has it.
    let link_here = here && !pt(|p| p.leaving || p.moving);
    let key = match (&voice, link_here) {
        (Some(v), true) => {
            let mut v = v.clone();
            if let Some(o) = v.as_object_mut() {
                o.remove("device");
            }
            v.to_string()
        }
        _ => String::new(),
    };
    if key != pt(|p| p.voice_key.clone()) {
        pt(|p| {
            p.voice_key = key.clone();
            p.problem.clear();
        });
        stop_audio();
        let a = self::app();
        let a2 = a.clone();
        let link = voice.clone().filter(|_| link_here);
        a.spawn(
            async move {
                cmd::party_voice_stop_with(&a2.state).await.ok();
                let Some(v) = link else { return Ok(false) };
                let port = v.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
                let slot = v.get("slot").and_then(Value::as_u64).unwrap_or(0) as u32;
                cmd::party_voice_start_with(&a2.host, &text(&v, "host"), port, slot, &text(&v, "key")).await.map_err(ctx::err)?;
                Ok::<bool, String>(true)
            },
            move |ui, result| {
                // A newer link was asked for meanwhile: that one's result counts.
                if pt(|p| p.voice_key != key) {
                    return;
                }
                if let Ok(true) = result {
                    start_audio();
                }
                pt(|p| p.problem = result.err().unwrap_or_default());
                draw(ui);
            },
        );
    }

    // A game with Orbit Client rings in the game instead.
    ring(!invites.is_empty() && !game_running);

    pt(|p| {
        p.party = party;
        p.invites = invites;
        p.groups = groups.clone();
        p.game_has_call = voice.is_some() && !here;
        p.game_running = game_running;
    });
    super::sync_groups(Some(groups), false);
    start_tick();
    super::redraw();
}

/// The link is up: open the devices. Your frames go out in order, on one task that ends with the call.
fn start_audio() {
    let a = app();
    let (muted, deafened) = pt(|p| (p.muted, p.deafened));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(u16, Vec<u8>)>();
    let state = a.state.clone();
    a.rt.spawn(async move {
        while let Some((seq, frame)) = rx.recv().await {
            let _ = cmd::party_voice_send_with(&state, seq, &frame).await;
        }
    });
    let call = voice::Call::start(crate::settings::voice_prefs(&a), muted, deafened, move |seq, frame| _ = tx.send((seq, frame)));
    if let Ok(mut c) = CALL.lock() {
        *c = Some(call);
    }
}

fn ring(on: bool) {
    RING.with(|r| {
        let mut r = r.borrow_mut();
        if !on {
            *r = None;
        } else if r.is_none() {
            *r = Some(voice::Ring::start(crate::settings::voice_prefs(&app()).output, RINGTONE));
        }
    });
}

// ---------------------------------------------------------------- actions

/// A call action; the server answers with the new call state, which shows at once.
fn act<F>(fut: F, success: Option<String>, done: impl FnOnce(&AppWindow) + 'static)
where
    F: std::future::Future<Output = orbit_launcher_lib::error::Result<Value>> + Send + 'static,
{
    let a = app();
    let a2 = a.clone();
    a.spawn(
        async move {
            let state = fut.await.map_err(ctx::err)?;
            let game = cmd::party_game_running_with(&a2.state).await.unwrap_or(false);
            Ok::<_, String>((state, game))
        },
        move |ui, result| {
            match result {
                Ok((state, game)) => {
                    if let Some(msg) = success {
                        ctx::toast(ui, "success", &msg, "");
                    }
                    if state.get("party").is_some() || state.get("invites").is_some() {
                        apply(ui, state, game);
                    }
                }
                Err(e) => {
                    ctx::toast(ui, "error", &e, "");
                }
            }
            done(ui);
            refresh();
        },
    );
}

pub fn call_friend(ui: &AppWindow, uuid: &str, name: &str) {
    if !cfg!(windows) {
        ctx::toast(ui, "info", "Party Chat is Windows-only for now", "");
        return;
    }
    let a = app();
    let uuid = uuid.to_string();
    act(async move { cmd::party_call_with(&a.state, &uuid).await }, Some(format!("Calling {name}…")), |_| {});
}

pub fn call_group(ui: &AppWindow, id: &str, name: &str) {
    if !cfg!(windows) {
        ctx::toast(ui, "info", "Party Chat is Windows-only for now", "");
        return;
    }
    let a = app();
    let path = format!("/groups/call?group={}", super::enc(id));
    act(async move { cmd::party_api_with(&a.state, &path, None).await }, Some(format!("Calling {name}…")), |_| {});
}

fn answer(ui: &AppWindow, party: &str) {
    pt(|p| p.answering = party.to_string());
    draw(ui);
    let a = app();
    let id = party.to_string();
    act(async move { cmd::party_accept_with(&a.state, &id).await }, None, |ui| {
        pt(|p| p.answering.clear());
        draw(ui);
    });
}

fn decline(ui: &AppWindow, party: &str) {
    pt(|p| p.answering = party.to_string());
    draw(ui);
    let a = app();
    let id = party.to_string();
    act(async move { cmd::party_decline_with(&a.state, &id).await }, None, |ui| {
        pt(|p| p.answering.clear());
        draw(ui);
    });
}

// ---------------------------------------------------------------- drawing

fn clock_of(started: Option<Instant>) -> String {
    let Some(t) = started else { return String::new() };
    let total = t.elapsed().as_secs();
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

fn talking_now() -> Vec<String> {
    let (members, deafened, muted) = pt(|p| (list(p.party.as_ref(), "members"), p.deafened, p.muted));
    audio(|c| {
        members
            .iter()
            .filter(|m| {
                if me_is(&text(m, "uuid")) {
                    return !muted && !deafened && c.talking();
                }
                let slot = m.get("slot").and_then(Value::as_u64).unwrap_or(u64::MAX) as u32;
                !deafened && c.hearing(slot)
            })
            .map(|m| text(m, "uuid"))
            .collect()
    })
    .unwrap_or_default()
}

/// What the link says is wrong, or else the devices.
fn with_devices(problem: String) -> String {
    if problem.is_empty() { audio(|c| c.problem()).unwrap_or_default() } else { problem }
}

pub fn draw(ui: &AppWindow) {
    let g = Party::get(ui);
    let talking = talking_now();
    pt(|p| p.talking = talking.clone());
    let (party, invites, muted, deafened, answering) = pt(|p| (p.party.clone(), p.invites.clone(), p.muted, p.deafened, p.answering.clone()));
    let mut members: Vec<CallMember> = Vec::new();
    for m in list(party.as_ref(), "members") {
        let uuid = text(&m, "uuid");
        let me = me_is(&uuid);
        let connected = m.get("connected").and_then(Value::as_bool).unwrap_or(true);
        let note = if me && deafened {
            "Deafened"
        } else if me && muted {
            "Muted"
        } else if !me && !connected {
            "Joining…"
        } else {
            ""
        };
        members.push(CallMember {
            head: head(&uuid),
            name: name_of(&m).into(),
            note: note.into(),
            talking: talking.iter().any(|t| t == &uuid),
            me,
            ringing: false,
            uuid: uuid.into(),
        });
    }
    for m in list(party.as_ref(), "ringing") {
        let uuid = text(&m, "uuid");
        members.push(CallMember { head: head(&uuid), name: name_of(&m).into(), note: "Ringing…".into(), talking: false, me: false, ringing: true, uuid: uuid.into() });
    }
    let invite_rows: Vec<CallInvite> = invites
        .iter()
        .map(|i| {
            let from = i.get("from").cloned().unwrap_or_default();
            let count = i.get("members").and_then(Value::as_u64).unwrap_or(1);
            let party_id = text(i, "party");
            CallInvite {
                busy: answering == party_id,
                party: party_id.into(),
                name: name_of(&from).into(),
                head: head(&text(&from, "uuid")),
                label: if count > 1 { format!("Group call · {count} people") } else { "is calling you".into() }.into(),
            }
        })
        .collect();
    set_rows(&g.get_members(), members, |m| g.set_members(m));
    set_rows(&g.get_invites(), invite_rows, |m| g.set_invites(m));
    let (game_has_call, game_running, moving, leaving, problem, started) =
        pt(|p| (p.game_has_call, p.game_running, p.moving, p.leaving, p.problem.clone(), p.started));
    g.set_active(party.is_some());
    g.set_muted(muted);
    g.set_deafened(deafened);
    g.set_game_has_call(game_has_call);
    g.set_game_running(game_running);
    g.set_moving(moving);
    g.set_leaving(leaving);
    g.set_problem(if game_has_call { String::new() } else { with_devices(problem) }.into());
    g.set_clock(clock_of(started).into());
}

fn set_rows<T: Clone + PartialEq + 'static>(current: &ModelRc<T>, rows: Vec<T>, set: impl FnOnce(ModelRc<T>)) {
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

/// While in a call: the clock and who's talking, a few times a second. Stops when the call does.
fn start_tick() {
    let active = pt(|p| p.party.is_some());
    TICK.with(|t| {
        if !active {
            t.stop();
            return;
        }
        if t.running() {
            return;
        }
        t.start(slint::TimerMode::Repeated, Duration::from_millis(150), || {
            let Some(ui) = app().weak.upgrade() else { return };
            let talking = talking_now();
            let g = Party::get(&ui);
            let problem = pt(|p| (!p.game_has_call).then(|| p.problem.clone())).map(with_devices).unwrap_or_default();
            if talking != pt(|p| p.talking.clone()) || g.get_problem() != problem.as_str() {
                draw(&ui);
            } else {
                let clock = clock_of(pt(|p| p.started));
                if g.get_clock() != clock.as_str() {
                    g.set_clock(clock.into());
                }
            }
        });
    });
}

// ---------------------------------------------------------------- wiring

pub fn init(app: &Arc<App>, ui: &AppWindow) {
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));
    let g = Party::get(ui);
    g.set_members(ModelRc::new(VecModel::<CallMember>::default()));
    g.set_invites(ModelRc::new(VecModel::<CallInvite>::default()));
    if cfg!(windows) {
        schedule(Duration::from_millis(1500));
    }

    // A game closing can hand the call back to the launcher.
    ctx::on_event(|_, event, _| {
        if event == "game://exit" {
            refresh();
        }
    });

    let weak = ui.as_weak();
    g.on_mute(move || {
        if let Some(ui) = weak.upgrade() {
            let on = pt(|p| {
                p.muted = !p.muted;
                p.muted
            });
            audio(|c| c.set_muted(on));
            draw(&ui);
        }
    });
    let weak = ui.as_weak();
    g.on_deafen(move || {
        if let Some(ui) = weak.upgrade() {
            let on = pt(|p| {
                p.deafened = !p.deafened;
                p.deafened
            });
            audio(|c| c.set_deafened(on));
            draw(&ui);
        }
    });
    let weak = ui.as_weak();
    g.on_leave(move || {
        let Some(ui) = weak.upgrade() else { return };
        // The microphone is off the moment you leave, not when the server answers.
        pt(|p| {
            p.leaving = true;
            p.voice_key.clear();
        });
        stop_audio();
        draw(&ui);
        let a = self::app();
        act(async move { cmd::party_leave_with(&a.state).await }, Some("You left the call".into()), |ui| {
            pt(|p| p.leaving = false);
            draw(ui);
        });
    });
    let weak = ui.as_weak();
    g.on_move(move |to| {
        let Some(ui) = weak.upgrade() else { return };
        pt(|p| {
            p.moving = true;
            p.voice_key.clear();
        });
        stop_audio();
        draw(&ui);
        let a = self::app();
        let msg = if to == "game" { "Call moved to Minecraft" } else { "Call moved to the launcher" };
        let to = to.to_string();
        act(async move { cmd::party_move_with(&a.state, &to).await }, Some(msg.into()), |ui| {
            pt(|p| p.moving = false);
            draw(ui);
        });
    });
    let weak = ui.as_weak();
    g.on_answer(move |party| {
        if let Some(ui) = weak.upgrade() {
            answer(&ui, &party);
        }
    });
    let weak = ui.as_weak();
    g.on_decline(move |party| {
        if let Some(ui) = weak.upgrade() {
            decline(&ui, &party);
        }
    });
}
