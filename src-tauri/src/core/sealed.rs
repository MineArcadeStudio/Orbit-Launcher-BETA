//! End-to-end encrypted friend messages, shared with Orbit Client (`social/SealedMessages.java`; any change here has
//! to be made there too, and the tests of both check the same sample).
//!
//! Every account has a key pair on each PC, in `message-keys` in the launcher's folder, used by the launcher and the
//! game alike. The private half never leaves the PC. A message is locked once for every PC of the friend and of the
//! sender (who reads their own messages back from the server too), so Orbit's server only passes it on.
//!
//! ```text
//! "e2e1:" + base64( sender key 32 | salt 32 | count 1 | count x (key id 8 | wrapped 48) | body )
//! place   = "orbit-e2e-v1|" from "|" to
//! body    = AES-256-GCM(message key, place | sender key | salt)  of  length 2 | text | zeros to a multiple of 64
//! wrapped = AES-256-GCM(HKDF-SHA256(X25519, salt, "orbit-e2e-v1 key" | sender key | its key), place | SHA-256(body))  of  message key
//! ```
//!
//! Each AES key is used once, so the nonce is zero. The wrap covers the body, so a friend who can open a message can't
//! put other words in it for someone else's PC.
//!
//! Group messages (launcher only) are the same with "group:" and the group's id as `to`, locked for every PC of everyone
//! in the group. Party Chat's server has those keys, as people in a group needn't be friends.
//!
//! What the server could still try is handing out a key of its own. New keys are therefore reported to the player, and
//! two friends can compare a safety code.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use aes_gcm::aead::rand_core::RngCore;
use aes_gcm::aead::{Aead, KeyInit, OsRng, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use hkdf::Hkdf;
use serde_json::Value;
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};

use super::auth::Account;
use super::social::{Social, NEEDS_UPDATE};
use crate::error::{LauncherError, Result};

const MARK: &str = "e2e1:";
const HEAD: usize = 32 + 32 + 1;
const WRAP: usize = 8 + 48;
/// How many PCs a friend message is locked for at most, and any message (a group: 8 people with 4 PCs, and this one).
const MAX_PCS: usize = 16;
const MAX_WRAPS: usize = 33;
/// How often the friends' keys are asked for again (they're also asked for before every message sent).
const REFRESH: Duration = Duration::from_secs(5 * 60);
const SEND_ANYWAY: Duration = Duration::from_secs(60);
/// Shown instead of a message this PC has no key for.
pub const CANT_OPEN: &str = "This message can't be opened on this PC.";

type Key = [u8; 32];

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn key_from_hex(text: &str) -> Option<Key> {
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut key = [0u8; 32];
    for (i, b) in key.iter_mut().enumerate() {
        *b = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(key)
}

/// A uuid as the server writes it: lower case with dashes.
fn dashed(uuid: &str) -> String {
    uuid::Uuid::parse_str(uuid).map(|u| u.hyphenated().to_string()).unwrap_or_else(|_| uuid.to_lowercase())
}

fn place(from: &str, to: &str) -> Vec<u8> {
    format!("orbit-e2e-v1|{from}|{to}").into_bytes()
}

fn aes(key: &Key) -> Aes256Gcm {
    Aes256Gcm::new(key.into())
}

fn wrap_key(shared: &Key, salt: &[u8], sender: &Key, receiver: &Key) -> Key {
    let mut out = [0u8; 32];
    let info = [b"orbit-e2e-v1 key".as_slice(), sender, receiver].concat();
    Hkdf::<Sha256>::new(Some(salt), shared).expand(&info, &mut out).expect("32 bytes is a valid length");
    out
}

/// The X25519 secret, or None for a key made to give a known result.
fn agree(secret: &StaticSecret, public: &Key) -> Option<Key> {
    let shared = secret.diffie_hellman(&PublicKey::from(*public));
    shared.was_contributory().then(|| shared.to_bytes())
}

fn key_id(key: &Key) -> [u8; 8] {
    Sha256::digest(key)[..8].try_into().expect("8 of 32 bytes")
}

fn seal(secret: &StaticSecret, from: &str, to: &str, text: &str, pcs: &[Key]) -> Option<String> {
    let (mut message_key, mut salt) = ([0u8; 32], [0u8; 32]);
    OsRng.fill_bytes(&mut message_key);
    OsRng.fill_bytes(&mut salt);
    seal_with(secret, from, to, text, pcs, &message_key, &salt)
}

fn seal_with(secret: &StaticSecret, from: &str, to: &str, text: &str, pcs: &[Key], message_key: &Key, salt: &Key) -> Option<String> {
    if pcs.is_empty() || pcs.len() > MAX_WRAPS {
        return None;
    }
    let zero = Nonce::default();
    let sender = PublicKey::from(secret).to_bytes();
    let place = place(from, to);
    let mut plain = u16::try_from(text.len()).ok()?.to_be_bytes().to_vec();
    plain.extend_from_slice(text.as_bytes());
    plain.resize(plain.len().div_ceil(64) * 64, 0);
    let aad = [place.as_slice(), &sender, salt].concat();
    let body = aes(message_key).encrypt(&zero, Payload { msg: &plain, aad: &aad }).ok()?;
    let aad = [place.as_slice(), &Sha256::digest(&body)].concat();
    let mut out = [sender.as_slice(), salt, &[pcs.len() as u8]].concat();
    for pc in pcs {
        let wrap = wrap_key(&agree(secret, pc)?, salt, &sender, pc);
        out.extend_from_slice(&key_id(pc));
        out.extend(aes(&wrap).encrypt(&zero, Payload { msg: message_key, aad: &aad }).ok()?);
    }
    out.extend(body);
    Some(format!("{MARK}{}", BASE64.encode(out)))
}

/// Who a sealed message says it's from (checked against that player's keys by the caller) and its salt.
fn header(sealed: &str) -> Option<(Key, Key, Vec<u8>)> {
    let bytes = BASE64.decode(sealed.strip_prefix(MARK)?).ok()?;
    if bytes.len() < HEAD {
        return None;
    }
    Some((bytes[..32].try_into().ok()?, bytes[32..64].try_into().ok()?, bytes))
}

fn open(secret: &StaticSecret, from: &str, to: &str, sealed: &str) -> Option<String> {
    let (sender, salt, bytes) = header(sealed)?;
    let count = bytes[64] as usize;
    let body_at = HEAD + count * WRAP;
    if count == 0 || count > MAX_WRAPS || bytes.len() < body_at + 64 + 16 {
        return None;
    }
    let me = PublicKey::from(secret).to_bytes();
    let zero = Nonce::default();
    let body = &bytes[body_at..];
    let place = place(from, to);
    let mine = bytes[HEAD..body_at].chunks(WRAP).find(|w| w[..8] == key_id(&me))?;
    let wrap = wrap_key(&agree(secret, &sender)?, &salt, &sender, &me);
    let aad = [place.as_slice(), &Sha256::digest(body)].concat();
    let message_key: Key = aes(&wrap).decrypt(&zero, Payload { msg: &mine[8..], aad: &aad }).ok()?.try_into().ok()?;
    let aad = [place.as_slice(), &sender, &salt].concat();
    let plain = aes(&message_key).decrypt(&zero, Payload { msg: body, aad: &aad }).ok()?;
    let length = u16::from_be_bytes([plain[0], plain[1]]) as usize;
    String::from_utf8(plain.get(2..2 + length)?.to_vec()).ok()
}

/// 30 digits everyone in a chat sees the same, made from the keys of all their PCs.
fn safety_code(mut sides: Vec<(&str, &[String])>) -> String {
    sides.sort_by_key(|(uuid, _)| uuid.to_string());
    let mut hash = Sha256::new();
    hash.update(b"orbit-e2e-v1 code");
    for (uuid, keys) in sides {
        let keys: BTreeSet<&String> = keys.iter().collect();
        hash.update(format!("|{uuid}:{}", keys.len()));
        for key in keys {
            hash.update(key);
        }
    }
    let digest = hash.finalize();
    let groups: Vec<String> = digest
        .chunks(5)
        .take(6)
        .map(|c| format!("{:05}", c.iter().fold(0u64, |n, b| n << 8 | *b as u64) % 100_000))
        .collect();
    groups.join(" ")
}

/// This account's key on this PC, made the first time. The game may be making it at the same moment.
fn load_secret(file: &Path) -> std::io::Result<StaticSecret> {
    use std::io::Write;
    for _ in 0..20 {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        match options.open(file) {
            Ok(mut out) => {
                let mut key = [0u8; 32];
                OsRng.fill_bytes(&mut key);
                out.write_all(hex(&key).as_bytes())?;
                out.sync_all()?;
                return Ok(StaticSecret::from(key));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        if let Some(key) = key_from_hex(std::fs::read_to_string(file)?.trim()) {
            return Ok(StaticSecret::from(key));
        }
        // Half written by the game: look again.
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "the message key file is damaged"))
}

/// What Party Chat's server said about a group's keys.
struct Group {
    /// The keys to lock new messages for, of each person in the group.
    on: BTreeMap<String, Vec<String>>,
    checked: Instant,
}

impl Group {
    /// Everyone in it can read encrypted messages.
    fn encrypted(&self) -> bool {
        !self.on.is_empty() && self.on.values().all(|k| !k.is_empty())
    }
}

fn group_place(group: &str) -> String {
    format!("group:{group}")
}

/// One account's keys and what's known of its friends'.
struct Mine {
    me: String,
    secret: StaticSecret,
    public: String,
    seen_file: PathBuf,
    /// Every key each player has ever had here: who a message can be from, and what counts as new. Also has an entry
    /// for each group that has been encrypted (`group_place`), so it can't quietly stop being that.
    seen: BTreeMap<String, Vec<String>>,
    /// The keys to lock new messages for.
    on: HashMap<String, Vec<String>>,
    groups: HashMap<String, Group>,
    /// When Party Chat's server was last told this PC's key.
    told_party: Option<Instant>,
    asked: BTreeSet<String>,
    checked: Option<Instant>,
    /// When the server was last told this PC's key.
    told: Option<Instant>,
    /// The message id each salt came with: the same message sent again by the server isn't shown twice.
    salts: HashMap<Key, u64>,
    /// (friend, text, when) of a message held back because the friend can't read encrypted ones anymore.
    held: Option<(String, String, Instant)>,
    /// Players with new keys the player hasn't been told about.
    news: BTreeSet<String>,
}

impl Mine {
    fn load(dir: &Path, me: &str) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let secret = load_secret(&dir.join(format!("{me}.key")))?;
        let seen_file = dir.join(format!("{me}.launcher.json"));
        let seen = std::fs::read(&seen_file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Ok(Self {
            me: me.into(),
            public: hex(PublicKey::from(&secret).as_bytes()),
            secret,
            seen_file,
            seen,
            on: HashMap::new(),
            groups: HashMap::new(),
            told_party: None,
            asked: BTreeSet::new(),
            checked: None,
            told: None,
            salts: HashMap::new(),
            held: None,
            news: BTreeSet::new(),
        })
    }

    /// Takes a `/keys/list` answer for `asked`.
    fn take(&mut self, asked: &BTreeSet<String>, answer: &Value) {
        let before = self.seen.clone();
        for uuid in asked {
            let on = self.learn(uuid, answer);
            self.on.insert(uuid.clone(), on);
        }
        self.save_seen(&before);
    }

    /// Remembers a player's keys in an answer, and gives those to lock new messages for.
    fn learn(&mut self, uuid: &str, answer: &Value) -> Vec<String> {
        let list = answer.pointer(&format!("/keys/{uuid}")).and_then(Value::as_array).cloned().unwrap_or_default();
        let known = self.had_keys(uuid);
        let mut on = Vec::new();
        for k in &list {
            let (Some(key), Some(used)) = (k.get("key").and_then(Value::as_str), k.get("on").and_then(Value::as_bool)) else { continue };
            if key_from_hex(key).is_none() {
                continue;
            }
            let seen = self.seen.entry(uuid.to_string()).or_default();
            if !seen.iter().any(|s| s == key) {
                seen.push(key.to_string());
                if known && key != self.public {
                    self.news.insert(uuid.to_string());
                }
            }
            if used {
                on.push(key.to_string());
            }
        }
        on
    }

    fn save_seen(&self, before: &BTreeMap<String, Vec<String>>) {
        if &self.seen != before {
            if let Err(e) = super::paths::write_json(&self.seen_file, &self.seen) {
                log::warn!("messages: couldn't save the known keys: {e}");
            }
        }
    }

    /// Takes a `/groups/keys` answer; Null from a server that doesn't have any.
    fn take_group(&mut self, group: &str, answer: &Value) {
        let before = self.seen.clone();
        let members: BTreeSet<String> =
            answer.get("members").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(dashed).collect();
        // People who left are only there for the messages they wrote.
        let players: Vec<String> = answer.get("keys").and_then(Value::as_object).map(|k| k.keys().cloned().collect()).unwrap_or_default();
        let mut on: BTreeMap<String, Vec<String>> = members.iter().map(|m| (m.clone(), Vec::new())).collect();
        for player in players {
            let keys = self.learn(&player, answer);
            if let Some(list) = on.get_mut(&player) {
                *list = keys;
            }
        }
        let known = Group { on, checked: Instant::now() };
        if known.encrypted() {
            self.seen.insert(group_place(group), vec!["encrypted".into()]);
        }
        self.groups.insert(group.to_string(), known);
        self.save_seen(&before);
    }

    /// What to send to a group for `text`, given who the player sees in it: only they get to read it.
    fn for_group(&mut self, group: &str, shown: &BTreeSet<String>, text: String) -> Result<String> {
        let place = group_place(group);
        let Some(known) = self.groups.get(group) else { return Err(LauncherError::msg("Couldn't check who's in the group.")) };
        if !known.on.is_empty() && !known.on.keys().eq(shown.iter()) {
            return Err(LauncherError::msg("Not sent: who's in the group just changed. Check the group, then send it again."));
        }
        if known.encrypted() {
            let mut done = BTreeSet::new();
            let pcs: Vec<Key> = std::iter::once(&self.public)
                .chain(known.on.values().flatten())
                .filter(|k| done.insert((*k).clone()))
                .filter_map(|k| key_from_hex(k))
                .collect();
            self.held = None;
            return seal(&self.secret, &self.me, &place, &text, &pcs).ok_or_else(|| LauncherError::msg("Couldn't encrypt the message."));
        }
        if !self.had_keys(&place) {
            return Ok(text);
        }
        if self.confirmed(&place, &text) {
            // The player knows now, so it isn't asked for every message.
            let before = self.seen.clone();
            self.seen.remove(&place);
            self.save_seen(&before);
            return Ok(text);
        }
        Err(LauncherError::msg("Not sent: someone in this group has an Orbit that can't read encrypted messages. Send it again to send it unencrypted."))
    }

    /// Holds a message back, or says that it's the same one again.
    fn confirmed(&mut self, to: &str, text: &str) -> bool {
        if let Some((who, what, when)) = self.held.take() {
            if who == to && what == text && when.elapsed() < SEND_ANYWAY {
                return true;
            }
        }
        self.held = Some((to.to_string(), text.to_string(), Instant::now()));
        false
    }

    fn encrypted(&self, uuid: &str) -> bool {
        self.on.get(uuid).map(|k| !k.is_empty()).unwrap_or(false)
    }

    fn had_keys(&self, uuid: &str) -> bool {
        self.seen.get(uuid).map(|k| !k.is_empty()).unwrap_or(false)
    }

    /// The PCs a message to `to` is locked for: all of theirs, this one, and the player's others while there's room.
    fn pcs(&self, to: &str) -> Vec<Key> {
        let none = Vec::new();
        let mut list: Vec<&String> = self.on.get(to).unwrap_or(&none).iter().collect();
        list.push(&self.public);
        list.extend(self.on.get(&self.me).unwrap_or(&none));
        let mut done = BTreeSet::new();
        list.into_iter().filter(|k| done.insert((*k).clone())).filter_map(|k| key_from_hex(k)).take(MAX_PCS).collect()
    }

    fn sender_known(&self, from: &str, sealed: &str) -> bool {
        let Some((sender, ..)) = header(sealed) else { return true };
        let sender = hex(&sender);
        (from == self.me && sender == self.public) || self.seen.get(from).map(|k| k.contains(&sender)).unwrap_or(false)
    }

    /// The text of a sealed message, if it's really from `from` and for this PC.
    fn read(&mut self, id: u64, from: &str, to: &str, sealed: &str) -> Option<String> {
        if !self.sender_known(from, sealed) {
            return None;
        }
        let (_, salt, _) = header(sealed)?;
        let text = open(&self.secret, from, to, sealed)?;
        (*self.salts.entry(salt).or_insert(id) == id).then_some(text)
    }
}

/// Encrypted messages for the signed-in account.
pub struct Sealed {
    dir: PathBuf,
    mine: tokio::sync::Mutex<Option<Mine>>,
}

impl Sealed {
    pub fn new(root: &Path) -> Self {
        Self { dir: root.join("message-keys"), mine: Default::default() }
    }

    fn ready<'a>(&self, slot: &'a mut Option<Mine>, account: &Account) -> Result<&'a mut Mine> {
        let me = dashed(&account.uuid);
        if slot.as_ref().map(|m| m.me != me).unwrap_or(true) {
            let mine = Mine::load(&self.dir, &me).map_err(|e| LauncherError::msg(format!("Can't use this PC's message key: {e}")))?;
            *slot = Some(mine);
        }
        Ok(slot.as_mut().expect("set above"))
    }

    /// Tells the server this PC's key and asks for the keys of `who`. An older server has none: everyone's list is empty.
    async fn refresh(mine: &mut Mine, social: &Social, http: &reqwest::Client, account: &Account, who: BTreeSet<String>) -> Result<()> {
        let tell = mine.told.map(|t| t.elapsed() > REFRESH).unwrap_or(true);
        let ask = async {
            if tell {
                social.call(http, account, &format!("/keys/add?key={}", mine.public), None).await?;
            }
            let mut all = serde_json::json!({ "keys": {} });
            let of: Vec<String> = who.iter().cloned().collect();
            for part in of.chunks(100) {
                let v = social.call(http, account, &format!("/keys/list?of={}", part.join(",")), None).await?;
                for (k, list) in v.get("keys").and_then(Value::as_object).into_iter().flatten() {
                    all["keys"][k] = list.clone();
                }
            }
            Ok(all)
        };
        let answer = match ask.await {
            Ok(all) => {
                if tell {
                    mine.told = Some(Instant::now());
                }
                all
            }
            Err(e) if LauncherError::to_string(&e) == NEEDS_UPDATE => Value::Null,
            Err(e) => return Err(e),
        };
        mine.take(&who, &answer);
        Ok(())
    }

    /// Opens the sealed messages in a `/social/poll` answer. Each message gets `sealed` (whether it came encrypted), and
    /// the answer gets `encrypted` (friends whose chats are) and `newKeys` (players with a PC that wasn't there before).
    pub async fn open_poll(&self, social: &Social, http: &reqwest::Client, account: &Account, poll: &mut Value) -> Result<()> {
        let mut slot = self.mine.lock().await;
        let mine = match self.ready(&mut slot, account) {
            Ok(mine) => mine,
            Err(e) => {
                // Friends and plain messages still work without the key.
                log::warn!("messages: {e}");
                for m in messages(poll).filter(|m| text(m).starts_with(MARK)) {
                    m["text"] = CANT_OPEN.into();
                }
                return Ok(());
            }
        };
        let me = mine.me.clone();
        let mut who: BTreeSet<String> = poll
            .get("friends")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|f| f.get("uuid")?.as_str().map(dashed)).collect())
            .unwrap_or_default();
        who.insert(me);
        let friends = who.clone();
        let stranger = messages(poll).any(|m| text(m).starts_with(MARK) && !mine.sender_known(&field(m, "from"), text(m)));
        let due = mine.checked.map(|t| t.elapsed() > REFRESH).unwrap_or(true) || mine.asked != who;
        if due || stranger {
            match Self::refresh(mine, social, http, account, who.clone()).await {
                Ok(()) => {
                    mine.checked = Some(Instant::now());
                    mine.asked = who;
                }
                // Try the whole poll again: these would otherwise be shown as unreadable for good.
                Err(e) if stranger => return Err(e),
                Err(e) => log::warn!("messages: couldn't get the friends' keys: {e}"),
            }
        }
        for m in messages(poll) {
            let sealed = text(m).starts_with(MARK);
            if sealed {
                let id = m.get("id").and_then(Value::as_u64).unwrap_or(0);
                let opened = mine.read(id, &field(m, "from"), &field(m, "to"), &text(m).to_string());
                m["text"] = opened.unwrap_or_else(|| CANT_OPEN.into()).into();
            }
            m["sealed"] = sealed.into();
        }
        poll["encrypted"] = friends.iter().filter(|f| mine.encrypted(f)).cloned().collect::<Vec<_>>().into();
        poll["newKeys"] = std::mem::take(&mut mine.news).into_iter().collect::<Vec<_>>().into();
        Ok(())
    }

    /// What to send for `text`: sealed when the friend can read that. A friend who could before and can't now gets it
    /// unencrypted only when the player sends the same text again.
    pub async fn for_friend(&self, social: &Social, http: &reqwest::Client, account: &Account, to: &str, text: String) -> Result<String> {
        let to = dashed(to);
        let mut slot = self.mine.lock().await;
        let mine = self.ready(&mut slot, account)?;
        Self::refresh(mine, social, http, account, [mine.me.clone(), to.clone()].into()).await?;
        if mine.encrypted(&to) {
            mine.held = None;
            return seal(&mine.secret, &mine.me, &to, &text, &mine.pcs(&to)).ok_or_else(|| LauncherError::msg("Couldn't encrypt the message."));
        }
        if !mine.had_keys(&to) {
            return Ok(text);
        }
        if mine.confirmed(&to, &text) {
            return Ok(text);
        }
        Err(LauncherError::msg("Not sent: their Orbit can't read encrypted messages right now. Send it again to send it unencrypted."))
    }

    // ---- groups; `commands::party` does the talking to Party Chat's server

    /// This PC's key, when it's time to tell Party Chat's server (again).
    pub async fn key_for_party(&self, account: &Account) -> Result<Option<String>> {
        let mut slot = self.mine.lock().await;
        let mine = self.ready(&mut slot, account)?;
        Ok(mine.told_party.map(|t| t.elapsed() > REFRESH).unwrap_or(true).then(|| mine.public.clone()))
    }

    pub async fn told_party(&self, account: &Account) -> Result<()> {
        self.ready(&mut *self.mine.lock().await, account)?.told_party = Some(Instant::now());
        Ok(())
    }

    /// Takes a `/groups/keys` answer (Null: the server has none).
    pub async fn take_group(&self, account: &Account, group: &str, answer: &Value) -> Result<()> {
        self.ready(&mut *self.mine.lock().await, account)?.take_group(group, answer);
        Ok(())
    }

    /// Whether a group's messages are encrypted; None when its keys have to be asked for (again).
    pub async fn group_encrypted(&self, account: &Account, group: &str, members: &[String]) -> Result<Option<bool>> {
        let mut slot = self.mine.lock().await;
        let mine = self.ready(&mut slot, account)?;
        let members: BTreeSet<String> = members.iter().map(|m| dashed(m)).collect();
        Ok(mine
            .groups
            .get(group)
            .filter(|g| g.checked.elapsed() < REFRESH && (g.on.is_empty() || g.on.keys().eq(members.iter())))
            .map(Group::encrypted))
    }

    /// Whether a `/groups/messages` answer has messages from a PC that isn't known yet.
    pub async fn group_has_strangers(&self, account: &Account, answer: &mut Value) -> Result<bool> {
        let mut slot = self.mine.lock().await;
        let mine = self.ready(&mut slot, account)?;
        Ok(messages(answer).any(|m| text(m).starts_with(MARK) && !mine.sender_known(&field(m, "from"), text(m))))
    }

    /// Opens the sealed messages in a `/groups/messages` answer; each one gets `sealed` (whether it came encrypted).
    pub async fn open_group(&self, account: &Account, group: &str, answer: &mut Value) {
        let mut slot = self.mine.lock().await;
        let mut mine = self.ready(&mut slot, account).ok();
        for m in messages(answer) {
            let sealed = text(m).starts_with(MARK);
            if sealed {
                let id = m.get("id").and_then(Value::as_u64).unwrap_or(0);
                let opened = mine.as_mut().and_then(|k| k.read(id, &field(m, "from"), &group_place(group), &text(m).to_string()));
                m["text"] = opened.unwrap_or_else(|| CANT_OPEN.into()).into();
            }
            m["sealed"] = sealed.into();
        }
    }

    /// What to send to a group for `text`; `shown` is who the player sees in it. Ask for its keys right before.
    pub async fn for_group(&self, account: &Account, group: &str, shown: &[String], text: String) -> Result<String> {
        let shown = shown.iter().map(|m| dashed(m)).collect();
        self.ready(&mut *self.mine.lock().await, account)?.for_group(group, &shown, text)
    }

    /// The code everyone in a group sees the same, or None when it isn't encrypted.
    pub async fn group_code(&self, account: &Account, group: &str) -> Result<Option<String>> {
        let mut slot = self.mine.lock().await;
        let mine = self.ready(&mut slot, account)?;
        Ok(mine.groups.get(group).filter(|g| g.encrypted()).map(|g| safety_code(g.on.iter().map(|(u, k)| (u.as_str(), k.as_slice())).collect())))
    }

    /// Players with a PC that wasn't there before; each is given once.
    pub async fn new_keys(&self, account: &Account) -> Result<Vec<String>> {
        Ok(std::mem::take(&mut self.ready(&mut *self.mine.lock().await, account)?.news).into_iter().collect())
    }

    /// The code to compare with a friend, or None when the chat isn't encrypted.
    pub async fn safety_code(&self, account: &Account, friend: &str) -> Result<Option<String>> {
        let friend = dashed(friend);
        let mut slot = self.mine.lock().await;
        let mine = self.ready(&mut slot, account)?;
        let (Some(mine_on), Some(theirs)) = (mine.on.get(&mine.me), mine.on.get(&friend)) else { return Ok(None) };
        Ok((!mine_on.is_empty() && !theirs.is_empty()).then(|| safety_code(vec![(&mine.me, mine_on), (&friend, theirs)])))
    }
}

fn messages(poll: &mut Value) -> impl Iterator<Item = &mut Value> {
    poll.get_mut("messages").and_then(Value::as_array_mut).into_iter().flatten().filter(|m| m.is_object())
}

fn text(message: &Value) -> &str {
    message.get("text").and_then(Value::as_str).unwrap_or("")
}

fn field(message: &Value, name: &str) -> String {
    message.get(name).and_then(Value::as_str).unwrap_or("").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const A: &str = "00000000-0000-4000-8000-00000000000a";
    const B: &str = "00000000-0000-4000-8000-00000000000b";

    fn secret(n: u8) -> StaticSecret {
        StaticSecret::from([n; 32])
    }

    fn public(n: u8) -> Key {
        PublicKey::from(&secret(n)).to_bytes()
    }

    fn sample() -> String {
        seal_with(&secret(1), A, B, "Hallo 🙂 [gif:abc]", &[public(2), public(3), public(1)], &[7; 32], &[9; 32]).unwrap()
    }

    #[test]
    fn the_sample_matches_orbit_client() {
        // SealedMessagesTest.java has the same two values.
        assert_eq!(hex(&Sha256::digest(sample())), SAMPLE_SHA256);
        assert_eq!(safety_code(vec![(B, &[hex(&public(2)), hex(&public(3))]), (A, &[hex(&public(1))])]), SAMPLE_CODE);
    }

    #[test]
    fn every_pc_it_was_locked_for_can_open_it_and_no_other() {
        for n in 1..=3 {
            assert_eq!(open(&secret(n), A, B, &sample()).as_deref(), Some("Hallo 🙂 [gif:abc]"));
        }
        assert_eq!(open(&secret(4), A, B, &sample()), None);
        assert_eq!(open(&secret(2), B, A, &sample()), None, "the other way round");
        let long = "🙂".repeat(256);
        let pcs: Vec<Key> = (1..=16).map(public).collect();
        let sealed = seal(&secret(1), A, B, &long, &pcs).unwrap();
        assert!(sealed.len() < 4000, "fits what the server takes: {}", sealed.len());
        assert_eq!(open(&secret(16), A, B, &sealed), Some(long));
    }

    #[test]
    fn any_change_is_noticed() {
        let bytes = BASE64.decode(&sample()[5..]).unwrap();
        for i in 0..bytes.len() {
            let mut changed = bytes.clone();
            changed[i] ^= 1;
            let opened = open(&secret(2), A, B, &format!("{MARK}{}", BASE64.encode(changed)));
            // The other PCs' wraps aren't this PC's business.
            let others = i >= HEAD + WRAP && i < HEAD + 3 * WRAP;
            assert_eq!(opened.is_some(), others, "byte {i}");
        }
        for junk in ["e2e1:", "e2e1:AAAA", "e2e1:%%%", "hello"] {
            assert_eq!(open(&secret(2), A, B, junk), None);
        }
        for end in 0..bytes.len() {
            assert_eq!(open(&secret(2), A, B, &format!("{MARK}{}", BASE64.encode(&bytes[..end]))), None);
        }
    }

    #[test]
    fn a_key_that_gives_a_known_secret_is_refused() {
        assert_eq!(seal(&secret(1), A, B, "x", &[[0; 32]]), None);
    }

    #[test]
    fn new_keys_are_reported_once_and_a_message_must_be_from_its_sender() {
        let dir = std::env::temp_dir().join(format!("orbit-sealed-{}", uuid::Uuid::new_v4()));
        let mut mine = Mine::load(&dir, B).unwrap();
        assert_eq!(Mine::load(&dir, B).unwrap().public, mine.public, "the key is kept");
        let me = key_from_hex(&mine.public).unwrap();
        let who: BTreeSet<String> = [A.to_string(), B.to_string()].into();
        let list = |keys: &[u8]| json!({ "keys": { A: keys.iter().map(|n| json!({ "key": hex(&public(*n)), "on": true })).collect::<Vec<_>>() } });
        let from_1 = seal(&secret(1), A, B, "hi", &[me]).unwrap();
        assert_eq!(mine.read(1, A, B, &from_1), None, "not one of A's keys yet");
        mine.take(&who, &list(&[1]));
        assert!(mine.news.is_empty(), "the first key isn't news");
        assert_eq!(mine.read(1, A, B, &from_1).as_deref(), Some("hi"));
        assert_eq!(mine.read(1, A, B, &from_1).as_deref(), Some("hi"), "polled again from the start");
        assert_eq!(mine.read(2, A, B, &from_1), None, "the same message again under another number");
        let from_5 = seal(&secret(5), A, B, "I'm A", &[me]).unwrap();
        assert_eq!(mine.read(3, A, B, &from_5), None, "someone else saying they're A");
        mine.take(&who, &list(&[1, 6]));
        assert_eq!(mine.news.iter().cloned().collect::<Vec<_>>(), [A]);
        let mut again = Mine::load(&dir, B).unwrap();
        again.take(&who, &list(&[1, 6]));
        assert!(again.news.is_empty(), "remembered after a restart");
        again.take(&who, &json!({}));
        assert!(!again.encrypted(A) && again.had_keys(A));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_group_message_is_for_exactly_who_is_shown_and_never_quietly_plain() {
        const C: &str = "00000000-0000-4000-8000-00000000000c";
        const G: &str = "0123456789abcdef";
        let dir = std::env::temp_dir().join(format!("orbit-sealed-{}", uuid::Uuid::new_v4()));
        let mut mine = Mine::load(&dir, B).unwrap();
        let me = mine.public.clone();
        let answer = |members: &[&str], c_has_key: bool| {
            let key = |k: String| json!([{ "key": k, "on": true }]);
            json!({ "members": members, "keys": { A: key(hex(&public(1))), B: key(me.clone()), C: if c_has_key { key(hex(&public(3))) } else { json!([]) } } })
        };
        let set = |m: &[&str]| m.iter().map(|m| m.to_string()).collect::<BTreeSet<_>>();
        mine.take_group(G, &answer(&[A, B], true));
        let sealed = mine.for_group(G, &set(&[A, B]), "hi".into()).unwrap();
        let place = group_place(G);
        assert_eq!(open(&secret(1), B, &place, &sealed).as_deref(), Some("hi"));
        assert_eq!(open(&secret(3), B, &place, &sealed), None, "C has a key but isn't in the group");
        assert_eq!(open(&secret(1), B, A, &sealed), None, "not passed off as a friend message");
        mine.take_group(G, &answer(&[A, B, C], true));
        assert!(mine.for_group(G, &set(&[A, B]), "hi".into()).is_err(), "the server says there's someone the player doesn't see");
        assert!(mine.for_group(G, &set(&[A, B, C]), "hi".into()).unwrap().starts_with(MARK));
        // C's Orbit is too old: held back once, also after a restart.
        mine.take_group(G, &answer(&[A, B, C], false));
        let mut mine = Mine::load(&dir, B).unwrap();
        mine.take_group(G, &answer(&[A, B, C], false));
        let everyone = set(&[A, B, C]);
        assert!(mine.for_group(G, &everyone, "one".into()).is_err());
        assert!(mine.for_group(G, &everyone, "two".into()).is_err(), "another text isn't a yes");
        assert_eq!(mine.for_group(G, &everyone, "two".into()).unwrap(), "two");
        assert_eq!(mine.for_group(G, &everyone, "three".into()).unwrap(), "three", "not asked again");
        // The server saying it knows nothing about keys is held back too.
        mine.take_group(G, &answer(&[A, B, C], true));
        mine.take_group(G, &Value::Null);
        assert!(mine.for_group(G, &everyone, "x".into()).is_err());
        // The biggest message a group can have fits what the server takes.
        let pcs: Vec<Key> = (1..=33).map(public).collect();
        let sealed = seal(&secret(1), A, &place, &"\u{800}".repeat(500), &pcs).unwrap();
        assert!(sealed.len() < 6000, "{}", sealed.len());
        std::fs::remove_dir_all(dir).unwrap();
    }

    const SAMPLE_SHA256: &str = "9efa4fc2be36aaf77779712b9fb41180da97b00c7ca92254bcfa18afcc4fe165";
    const SAMPLE_CODE: &str = "11730 08988 42252 32435 73303 79742";

    /// Talks to a test copy of the friends server: `ORBIT_SOCIAL_SERVER`, `ORBIT_SOCIAL_TOKEN`, `ORBIT_TEST_ME`,
    /// `ORBIT_TEST_DIR`, and `ORBIT_TEST_DO` = `send <uuid> <text>`, `poll` or `code <uuid>`. Prints one `>>` line.
    /// orbit-cosmetics-patch/locks/test/test_e2e.py runs it against Orbit Client's side.
    #[tokio::test]
    #[ignore]
    async fn against_a_test_server() {
        let env = |name: &str| std::env::var(name).unwrap();
        let account: Account = serde_json::from_value(json!({
            "kind": "microsoft", "uuid": env("ORBIT_TEST_ME"), "username": "Test", "accessToken": "", "refreshToken": "", "expiresAt": 0
        }))
        .unwrap();
        let (http, social, sealed) = (reqwest::Client::new(), Social::default(), Sealed::new(Path::new(&env("ORBIT_TEST_DIR"))));
        let what = env("ORBIT_TEST_DO");
        let poll = |since: u64| {
            let (http, social, sealed, account) = (&http, &social, &sealed, &account);
            async move {
                let mut v = social.call(http, account, &format!("/social/poll?since={since}&presence=0&e2e=1"), None).await?;
                sealed.open_poll(social, http, account, &mut v).await?;
                Ok::<Value, LauncherError>(v)
            }
        };
        let out = match what.splitn(3, ' ').collect::<Vec<_>>()[..] {
            ["send", to, text] => match sealed.for_friend(&social, &http, &account, to, text.into()).await {
                Ok(body) => social.call(&http, &account, &format!("/messages/send?to={to}"), Some(body)).await.map(|v| v.to_string()),
                Err(e) => Err(e),
            },
            ["poll"] => poll(0).await.map(|v| v.to_string()),
            ["code", friend] => {
                poll(0).await.unwrap();
                sealed.safety_code(&account, friend).await.map(|c| json!(c).to_string())
            }
            _ => panic!("unknown: {what}"),
        };
        println!(">>{}", out.unwrap_or_else(|e| json!({ "error": e.to_string() }).to_string()));
    }
}
