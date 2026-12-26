//! Friends commands: the same friends, requests and messages as in Orbit Client.

use serde_json::Value;
use tauri::State;

use crate::commands::auth::active_account;
use crate::error::Result;
use crate::state::AppState;

fn enc(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

async fn call(state: &AppState, path: String, body: Option<String>) -> Result<Value> {
    let account = active_account(state).await?;
    state.social.call(&state.http, &account, &path, body).await
}

/// The cosmetics this account owns, as the server decides them: `{"uuid": .., "cosmetics": [ids]}`.
pub async fn cosmetic_claims_with(state: &AppState) -> Result<Value> {
    let account = active_account(state).await?;
    state.social.request(&state.http, &account, reqwest::Method::GET, "/shop/claims", None).await
}

/// Wear `loadout` (`{"HAT": {"id": .., "color": ..}, ..}`); the server only keeps cosmetics this account owns.
pub async fn cosmetic_loadout_put_with(state: &AppState, loadout: &Value) -> Result<Value> {
    let account = active_account(state).await?;
    state.social.request(&state.http, &account, reqwest::Method::PUT, "/loadout", Some(loadout.to_string())).await
}

/// Friends (online, server), requests, blocks and messages newer than `since`.
///
/// While no game runs this also shows you online "in Orbit Launcher"; while one does, the game
/// reports where you are, so the launcher only reads.
#[tauri::command]
pub async fn social_poll(state: State<'_, AppState>, since: u64) -> Result<Value> {
    social_poll_with(&state, since).await
}

/// [`social_poll`] without Tauri.
pub async fn social_poll_with(state: &AppState, since: u64) -> Result<Value> {
    let presence = if state.running_games().await.is_empty() { "&server=launcher" } else { "&presence=0" };
    let account = active_account(state).await?;
    let mut poll = state.social.call(&state.http, &account, &format!("/social/poll?since={since}{presence}&e2e=1"), None).await?;
    state.sealed.open_poll(&state.social, &state.http, &account, &mut poll).await?;
    Ok(poll)
}

/// The advent calendar on the Orbit server: this account's claimed doors this year and the doors open now.
#[tauri::command]
pub async fn advent_status(state: State<'_, AppState>) -> Result<Value> {
    advent_status_with(&state).await
}

/// [`advent_status`] without Tauri.
pub async fn advent_status_with(state: &AppState) -> Result<Value> {
    call(state, "/advent".into(), None).await
}

/// Claim one advent calendar door (1 to 24). The server only accepts it while it's that date somewhere.
#[tauri::command]
pub async fn advent_claim(state: State<'_, AppState>, day: u8) -> Result<Value> {
    advent_claim_with(&state, day).await
}

/// [`advent_claim`] without Tauri.
pub async fn advent_claim_with(state: &AppState, day: u8) -> Result<Value> {
    if !(1..=24).contains(&day) {
        return Err(crate::error::LauncherError::msg("There is no such door."));
    }
    call(state, "/advent/claim".into(), Some(format!("{{\"day\":{day}}}"))).await
}

#[tauri::command]
pub async fn social_request(state: State<'_, AppState>, name: String) -> Result<Value> {
    social_request_with(&state, &name).await
}

/// [`social_request`] without Tauri.
pub async fn social_request_with(state: &AppState, name: &str) -> Result<Value> {
    call(state, format!("/friends/request?name={}", enc(name.trim())), None).await
}

#[tauri::command]
pub async fn social_accept(state: State<'_, AppState>, uuid: String) -> Result<Value> {
    social_accept_with(&state, &uuid).await
}

/// [`social_accept`] without Tauri.
pub async fn social_accept_with(state: &AppState, uuid: &str) -> Result<Value> {
    call(state, format!("/friends/accept?uuid={}", enc(uuid)), None).await
}

/// Unfriend, decline a request or cancel yours.
#[tauri::command]
pub async fn social_remove(state: State<'_, AppState>, uuid: String) -> Result<Value> {
    social_remove_with(&state, &uuid).await
}

/// [`social_remove`] without Tauri.
pub async fn social_remove_with(state: &AppState, uuid: &str) -> Result<Value> {
    call(state, format!("/friends/remove?uuid={}", enc(uuid)), None).await
}

#[tauri::command]
pub async fn social_block(state: State<'_, AppState>, uuid: String, block: bool) -> Result<Value> {
    social_block_with(&state, &uuid, block).await
}

/// [`social_block`] without Tauri.
pub async fn social_block_with(state: &AppState, uuid: &str, block: bool) -> Result<Value> {
    let route = if block { "block" } else { "unblock" };
    call(state, format!("/{route}?uuid={}", enc(uuid)), None).await
}

#[tauri::command]
pub async fn social_message(state: State<'_, AppState>, to: String, text: String) -> Result<Value> {
    social_message_with(&state, &to, text).await
}

/// [`social_message`] without Tauri.
pub async fn social_message_with(state: &AppState, to: &str, text: String) -> Result<Value> {
    let account = active_account(state).await?;
    let body = state.sealed.for_friend(&state.social, &state.http, &account, to, text).await?;
    state.social.call(&state.http, &account, &format!("/messages/send?to={}", enc(to)), Some(body)).await
}

/// The digits to compare with a friend to be sure nobody else reads the chat; None when it isn't encrypted.
pub async fn social_safety_code_with(state: &AppState, friend: &str) -> Result<Option<String>> {
    let account = active_account(state).await?;
    state.sealed.safety_code(&account, friend).await
}
