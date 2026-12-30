//! Party Chat (beta) commands: calls through Party Chat's server, voice through `core::party`.
//! Windows only for now; the frontend hides Party Chat elsewhere.

use base64::Engine;
use serde_json::Value;
use tauri::{AppHandle, State};

use crate::commands::auth::active_account;
use crate::error::{LauncherError, Result};
use crate::state::{AppState, Host};

fn enc(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

/// Party Chat's own server (calls, and the voice relay it points to). It takes the friends server's
/// sign-in and checks it with that server.
const PARTY_SERVER: &str = "https://party.minearcade.org";

fn party_server() -> String {
    // Debug builds only: a local test server.
    #[cfg(debug_assertions)]
    if let Ok(server) = std::env::var("ORBIT_PARTY_SERVER") {
        return server;
    }
    PARTY_SERVER.to_string()
}

/// Every request says it comes from the launcher, so the server knows which of your apps has the call's audio.
async fn call(state: &AppState, path: String) -> Result<Value> {
    call_with(state, path, None).await
}

async fn call_with(state: &AppState, path: String, body: Option<String>) -> Result<Value> {
    let account = active_account(state).await?;
    let path = format!("{path}{}device=launcher", if path.contains('?') { '&' } else { '?' });
    state.social.call_at(&state.http, &account, Some(&party_server()), &path, body).await
}

/// `{ party: { id, members: [{ uuid, name, slot, connected }], ringing: [{ uuid, name }] } | null,
///    voice: { host, port, slot, key, device } | null, groups: { id: newest message id }, invites: [{ party, from: { uuid, name }, members, expiresIn }] }`
#[tauri::command]
pub async fn party_poll(state: State<'_, AppState>) -> Result<Value> {
    party_poll_with(&state).await
}

/// [`party_poll`] without Tauri.
pub async fn party_poll_with(state: &AppState) -> Result<Value> {
    call(state, "/party/poll".into()).await
}

/// Calls a friend, or invites them to the party you're in.
#[tauri::command]
pub async fn party_call(state: State<'_, AppState>, to: String) -> Result<Value> {
    party_call_with(&state, &to).await
}

/// [`party_call`] without Tauri.
pub async fn party_call_with(state: &AppState, to: &str) -> Result<Value> {
    call(state, format!("/party/call?to={}", enc(to))).await
}

#[tauri::command]
pub async fn party_accept(state: State<'_, AppState>, party: String) -> Result<Value> {
    party_accept_with(&state, &party).await
}

/// [`party_accept`] without Tauri.
pub async fn party_accept_with(state: &AppState, party: &str) -> Result<Value> {
    call(state, format!("/party/accept?party={}", enc(party))).await
}

#[tauri::command]
pub async fn party_decline(state: State<'_, AppState>, party: String) -> Result<Value> {
    party_decline_with(&state, &party).await
}

/// [`party_decline`] without Tauri.
pub async fn party_decline_with(state: &AppState, party: &str) -> Result<Value> {
    call(state, format!("/party/decline?party={}", enc(party))).await
}

#[tauri::command]
pub async fn party_leave(state: State<'_, AppState>) -> Result<Value> {
    party_leave_with(&state).await
}

/// [`party_leave`] without Tauri.
pub async fn party_leave_with(state: &AppState) -> Result<Value> {
    state.party_voice.stop().await;
    call(state, "/party/leave".into()).await
}

/// Moves your side of the call to the launcher or the game (`to` = "launcher" | "game").
#[tauri::command]
pub async fn party_move(state: State<'_, AppState>, to: String) -> Result<Value> {
    party_move_with(&state, &to).await
}

/// [`party_move`] without Tauri.
pub async fn party_move_with(state: &AppState, to: &str) -> Result<Value> {
    if to != "launcher" && to != "game" {
        return Err(LauncherError::msg("Bad device"));
    }
    if to == "game" {
        state.party_voice.stop().await;
    }
    call(state, format!("/party/move?to={to}")).await
}

/// Groups and GIFs on Party Chat's server: `path` like "/groups/send?group=..." and an optional JSON body.
/// Only those two parts of the server can be reached this way.
#[tauri::command]
pub async fn party_api(state: State<'_, AppState>, path: String, body: Option<Value>) -> Result<Value> {
    party_api_with(&state, &path, body).await
}

/// [`party_api`] without Tauri.
pub async fn party_api_with(state: &AppState, path: &str, body: Option<Value>) -> Result<Value> {
    let allowed = (path.starts_with("/groups/") || path.starts_with("/gifs/"))
        && path.len() < 2048
        && path.chars().all(|c| c.is_ascii_alphanumeric() || "/?&=%-_.,+".contains(c));
    if !allowed {
        return Err(LauncherError::msg("Bad Party Chat request"));
    }
    call_with(state, path.to_string(), body.map(|b| b.to_string())).await
}

/// What Party Chat's server says about a route it doesn't have (a group that isn't there has its own message).
const NO_ROUTE: &str = "not found";

/// Tells Party Chat's server this PC's message key when it's time, and asks for the keys of a group.
async fn refresh_group(state: &AppState, group: &str) -> Result<()> {
    let account = active_account(state).await?;
    let ask = async {
        if let Some(key) = state.sealed.key_for_party(&account).await? {
            call(state, format!("/groups/key?key={key}")).await?;
            state.sealed.told_party(&account).await?;
        }
        call(state, format!("/groups/keys?group={}", enc(group))).await
    };
    let answer = match ask.await {
        // A server from before encrypted groups: nobody has keys.
        Err(e) if [NO_ROUTE, crate::core::social::NEEDS_UPDATE].contains(&e.to_string().as_str()) => Value::Null,
        other => other?,
    };
    state.sealed.take_group(&account, group, &answer).await
}

/// Whether a group's messages are end-to-end encrypted (everyone in it has an Orbit that can read those).
pub async fn group_encrypted_with(state: &AppState, group: &str, members: &[String]) -> Result<bool> {
    let account = active_account(state).await?;
    if let Some(known) = state.sealed.group_encrypted(&account, group, members).await? {
        return Ok(known);
    }
    refresh_group(state, group).await?;
    Ok(state.sealed.group_encrypted(&account, group, members).await?.unwrap_or(false))
}

/// A group's messages after an id, opened; each has `sealed` (whether it came encrypted).
pub async fn group_messages_with(state: &AppState, group: &str, after: u64) -> Result<Vec<Value>> {
    let account = active_account(state).await?;
    let mut answer = call(state, format!("/groups/messages?group={}&after={after}&e2e=1", enc(group))).await?;
    if state.sealed.group_has_strangers(&account, &mut answer).await.unwrap_or(false) {
        refresh_group(state, group).await?;
    }
    state.sealed.open_group(&account, group, &mut answer).await;
    Ok(answer.get_mut("messages").and_then(Value::as_array_mut).map(std::mem::take).unwrap_or_default())
}

/// Sends a text to a group. `members` is who the player sees in it: nobody else gets to read it.
pub async fn group_send_with(state: &AppState, group: &str, members: &[String], text: String) -> Result<Value> {
    let account = active_account(state).await?;
    refresh_group(state, group).await?;
    let text = state.sealed.for_group(&account, group, members, text).await?;
    call_with(state, format!("/groups/send?group={}", enc(group)), Some(serde_json::json!({ "text": text }).to_string())).await
}

/// The digits everyone in a group sees the same when nobody else reads it; None when it isn't encrypted.
pub async fn group_code_with(state: &AppState, group: &str) -> Result<Option<String>> {
    let account = active_account(state).await?;
    refresh_group(state, group).await?;
    state.sealed.group_code(&account, group).await
}

/// Players who have a PC that wasn't there before; each is given once.
pub async fn new_keys_with(state: &AppState) -> Vec<String> {
    let Ok(account) = active_account(state).await else { return Vec::new() };
    state.sealed.new_keys(&account).await.unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Groups against test servers (`ORBIT_SOCIAL_SERVER`, `ORBIT_PARTY_SERVER`, `ORBIT_SOCIAL_TOKEN`) with the account
    /// in `ORBIT_TEST_DIR`. `ORBIT_TEST_DO`: `send|group|uuid,uuid|text`, `read|group`, `state|group|uuids`, `code|group`,
    /// `news`; several on separate lines. Prints a `>>` line for each. orbit-party-server/test/test_groups.py runs it.
    #[tokio::test]
    #[ignore]
    async fn groups_against_a_test_server() {
        let state = AppState::new(crate::core::paths::AppPaths::new(std::env::var("ORBIT_TEST_DIR").unwrap())).unwrap();
        for line in std::env::var("ORBIT_TEST_DO").unwrap().lines() {
            let list = |m: &str| m.split(',').map(String::from).collect::<Vec<_>>();
            let out = match line.splitn(4, '|').collect::<Vec<_>>()[..] {
                ["send", group, members, text] => group_send_with(&state, group, &list(members), text.into()).await,
                ["read", group] => group_messages_with(&state, group, 0).await.map(Value::from),
                ["state", group, members] => group_encrypted_with(&state, group, &list(members)).await.map(Value::from),
                ["code", group] => group_code_with(&state, group).await.map(Value::from),
                ["news"] => Ok(new_keys_with(&state).await.into()),
                _ => panic!("unknown: {line}"),
            };
            println!(">>{}", out.unwrap_or_else(|e| serde_json::json!({ "error": e.to_string() })));
        }
    }
}

/// Party Chat's noise suppression, the way Crispy does it: RNNoise (nnnoiseless), a small neural network
/// that keeps speech and takes out the rest (fans, typing, hum, traffic). One denoiser for the microphone,
/// kept between frames; `reset` starts it fresh (a new call or another microphone).
static DENOISER: std::sync::Mutex<Option<Box<nnnoiseless::DenoiseState<'static>>>> = std::sync::Mutex::new(None);

/// Denoises a block of 48 kHz microphone samples (-1..1, a multiple of 480 long; 10 ms of delay).
#[tauri::command]
pub fn party_denoise(samples: Vec<f32>, reset: bool) -> Vec<f32> {
    const FRAME: usize = nnnoiseless::DenoiseState::FRAME_SIZE;
    let Ok(mut slot) = DENOISER.lock() else { return samples };
    if reset || slot.is_none() {
        *slot = Some(nnnoiseless::DenoiseState::new());
    }
    let Some(state) = slot.as_mut() else { return samples };
    let mut out = Vec::with_capacity(samples.len());
    let (mut input, mut output) = ([0.0f32; FRAME], [0.0f32; FRAME]);
    for chunk in samples.chunks(FRAME) {
        if chunk.len() < FRAME {
            out.extend_from_slice(chunk);
            continue;
        }
        for (i, s) in chunk.iter().enumerate() {
            input[i] = s * 32768.0;
        }
        state.process_frame(&mut output, &input);
        out.extend(output.iter().map(|s| (s / 32768.0).clamp(-1.0, 1.0)));
    }
    out
}

/// The server a running game is on, for Ask to join: sent only to the friend the player let in.
#[tauri::command]
pub async fn game_server_address(state: State<'_, AppState>) -> Result<Option<String>> {
    game_server_address_with(&state).await
}

/// [`game_server_address`] without Tauri.
pub async fn game_server_address_with(state: &AppState) -> Result<Option<String>> {
    let running = state.running_games().await;
    let servers = state.game_servers.lock().map(|s| s.clone()).unwrap_or_default();
    Ok(running.iter().rev().find_map(|id| servers.get(id).cloned()))
}

/// Whether a game with Orbit Client is running, so the call dock can offer to move the call there.
#[tauri::command]
pub async fn party_game_running(state: State<'_, AppState>) -> Result<bool> {
    party_game_running_with(&state).await
}

/// [`party_game_running`] without Tauri.
pub async fn party_game_running_with(state: &AppState) -> Result<bool> {
    Ok(!party_launcher_audio_with(state).await?)
}

/// Whether the launcher should do the call's audio: not while a game with Orbit Client runs, since the game
/// takes the call over then (same account, same party).
#[tauri::command]
pub async fn party_launcher_audio(state: State<'_, AppState>) -> Result<bool> {
    party_launcher_audio_with(&state).await
}

/// [`party_launcher_audio`] without Tauri.
pub async fn party_launcher_audio_with(state: &AppState) -> Result<bool> {
    let running = state.running_games().await;
    if running.is_empty() {
        return Ok(true);
    }
    let store = state.instances.read().await;
    Ok(!store.instances.iter().any(|i| running.contains(&i.id) && crate::commands::orbit::has_orbit_client(i)))
}

#[tauri::command]
pub async fn party_voice_start(app: AppHandle, host: String, port: u16, slot: u32, key: String) -> Result<()> {
    party_voice_start_with(&Host::from(&app), &host, port, slot, &key).await
}

/// [`party_voice_start`] without Tauri: frames from the party come back as `party-voice` events through `app`.
pub async fn party_voice_start_with(app: &Host, host: &str, port: u16, slot: u32, key: &str) -> Result<()> {
    if !cfg!(windows) {
        return Err(LauncherError::msg("Party Chat is Windows-only in the beta"));
    }
    let key = base64::engine::general_purpose::STANDARD.decode(key.as_bytes()).map_err(|_| LauncherError::msg("Bad voice key"))?;
    let voice_host = app.clone();
    match app {
        Host::Tauri(handle) => {
            use tauri::Manager;
            handle.state::<AppState>().party_voice.start(voice_host, host, port, slot, &key).await
        }
        Host::Native { state, .. } => state.party_voice.start(voice_host, host, port, slot, &key).await,
    }
}

#[tauri::command]
pub async fn party_voice_stop(state: State<'_, AppState>) -> Result<()> {
    party_voice_stop_with(&state).await
}

/// [`party_voice_stop`] without Tauri.
pub async fn party_voice_stop_with(state: &AppState) -> Result<()> {
    state.party_voice.stop().await;
    Ok(())
}

/// One 20 ms Opus frame of your voice, encoded by the webview.
#[tauri::command]
pub async fn party_voice_send(state: State<'_, AppState>, seq: u16, data: Vec<u8>) -> Result<()> {
    party_voice_send_with(&state, seq, &data).await
}

/// [`party_voice_send`] without Tauri.
pub async fn party_voice_send_with(state: &AppState, seq: u16, data: &[u8]) -> Result<()> {
    state.party_voice.send(seq, data).await
}

#[cfg(test)]
mod denoise_tests {
    use super::party_denoise;

    /// There's one denoiser, as there's one microphone: these tests take turns with it.
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn rnnoise_takes_out_steady_noise() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        // Two seconds of flat white hiss, the hardest kind for RNNoise (it does far better on fans, hum and typing:
        // about 27 dB on a mixed clip). After a moment to settle it should still be clearly quieter.
        let mut seed: u32 = 7;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 * 0.1 - 0.05
        };
        let mut first = true;
        let (mut before, mut after) = (0.0f64, 0.0f64);
        for block in 0..100 {
            let input: Vec<f32> = (0..960).map(|_| noise()).collect();
            let output = party_denoise(input.clone(), first);
            first = false;
            assert_eq!(output.len(), input.len());
            if block >= 50 {
                before += input.iter().map(|s| (*s as f64).powi(2)).sum::<f64>();
                after += output.iter().map(|s| (*s as f64).powi(2)).sum::<f64>();
            }
        }
        let drop_db = 10.0 * (before / after).log10();
        assert!(drop_db > 5.0, "noise only {drop_db:.1} dB quieter");
    }

    #[test]
    fn a_short_tail_passes_through() {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let output = party_denoise(vec![0.25; 500], true);
        assert_eq!(output.len(), 500);
        assert_eq!(&output[480..], &[0.25; 20]);
    }
}
