//! The sound side of a Party Chat call: your microphone to Opus frames, and your friends' frames to the
//! speakers. Also the ringtone. Knows nothing about the call itself (that's `friends::party`).
//!
//! Microphone: echo of the speakers out (WebRTC's AEC3), level evened out, RNNoise if it's on, and then only
//! what's loud enough to be a voice is encoded and sent. The numbers match the web launcher and Orbit Client:
//! 48 kHz mono, 20 ms frames, 24 kbit/s with error correction.
//! Speakers: every friend has a decoder and a short buffer (60 ms) that evens out uneven arrival.
//!
//! The devices belong to one thread per call. Their callbacks only move samples.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};

const RATE: u32 = 48_000;
/// 10 ms, what the echo canceller and RNNoise work in.
const TEN_MS: usize = 480;
/// One Opus frame, 20 ms.
const FRAME: usize = 960;
/// Quieter than this isn't a voice.
const ACTIVATION_DB: f32 = -48.0;
/// Keep sending this long after the voice drops, so word endings aren't cut.
const HANGOVER: Duration = Duration::from_millis(300);
/// How much of a friend's voice waits before it plays, and the most that may pile up.
const CUSHION: usize = 2880;
const TOO_FAR_BEHIND: usize = 19_200;
/// Someone counts as talking for this long after their last frame.
const SPEAKING: Duration = Duration::from_millis(250);

#[derive(Clone, Debug, PartialEq)]
pub struct VoicePrefs {
    /// Device ids; `None` is whatever Windows uses.
    pub input: Option<String>,
    pub output: Option<String>,
    pub noise: bool,
}

impl Default for VoicePrefs {
    fn default() -> Self {
        VoicePrefs { input: None, output: None, noise: true }
    }
}

// ---------------------------------------------------------------- devices

#[derive(Default, Clone, Debug)]
pub struct Devices {
    /// (id, name)
    pub inputs: Vec<(String, String)>,
    pub outputs: Vec<(String, String)>,
    pub default_input: String,
    pub default_output: String,
}

fn name_of(device: &cpal::Device) -> String {
    device.description().map(|d| d.name().to_string()).unwrap_or_else(|_| "Unknown device".into())
}

/// The microphones and speakers plugged in now. Can take a moment: not for the UI thread.
pub fn devices() -> Devices {
    let host = cpal::default_host();
    let list = |found: Vec<cpal::Device>| found.iter().filter_map(|d| Some((d.id().ok()?.to_string(), name_of(d)))).collect();
    Devices {
        inputs: list(host.input_devices().map(|d| d.collect()).unwrap_or_default()),
        outputs: list(host.output_devices().map(|d| d.collect()).unwrap_or_default()),
        default_input: host.default_input_device().map(|d| name_of(&d)).unwrap_or_default(),
        default_output: host.default_output_device().map(|d| name_of(&d)).unwrap_or_default(),
    }
}

/// The chosen device, or Windows' default one if it isn't plugged in.
fn pick(id: &Option<String>, input: bool) -> Option<cpal::Device> {
    let host = cpal::default_host();
    id.as_ref()
        .and_then(|id| host.device_by_id(&id.parse().ok()?))
        .or_else(|| if input { host.default_input_device() } else { host.default_output_device() })
}

// ---------------------------------------------------------------- sample rates

/// Straight-line resampling, block after block. Plenty for speech between 44.1, 48 and 96 kHz.
struct Resampler {
    step: f64,
    at: f64,
    last: f32,
}

impl Resampler {
    fn new(from: u32, to: u32) -> Self {
        Resampler { step: from as f64 / to as f64, at: 0.0, last: 0.0 }
    }

    fn run(&mut self, input: &[f32], mut out: impl FnMut(f32)) {
        if self.step == 1.0 {
            input.iter().for_each(|s| out(*s));
            return;
        }
        // Position 0 is the last sample of the block before, 1 the first of this one.
        while self.at < input.len() as f64 {
            let i = self.at as usize;
            let before = if i == 0 { self.last } else { input[i - 1] };
            out(before + (input[i] - before) * (self.at - i as f64) as f32);
            self.at += self.step;
        }
        self.at -= input.len() as f64;
        if let Some(s) = input.last() {
            self.last = *s;
        }
    }
}

// ---------------------------------------------------------------- friends' voices

struct Friend {
    decoder: opus_pure::OpusDecoder,
    seq: Option<u16>,
    heard: Instant,
    queue: VecDeque<f32>,
    playing: bool,
    /// When the queue began filling, so a short word doesn't wait for more that never comes.
    waiting: Instant,
}

#[derive(Default)]
struct Mixer {
    friends: HashMap<u32, Friend>,
}

/// A sample that can't hurt anyone's ears, whatever was sent.
fn safe(s: &f32) -> f32 {
    if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 }
}

impl Mixer {
    fn hear(&mut self, slot: u32, seq: u16, opus: &[u8], now: Instant) {
        if !self.friends.contains_key(&slot) {
            let Ok(decoder) = opus_pure::OpusDecoder::new(RATE as i32, 1) else { return };
            self.friends.insert(slot, Friend { decoder, seq: None, heard: now, queue: VecDeque::new(), playing: false, waiting: now });
        }
        let Some(f) = self.friends.get_mut(&slot) else { return };
        let mut pcm = [0f32; FRAME * 6];
        if let Some(last) = f.seq {
            let ahead = seq.wrapping_sub(last) as i16;
            // Late or twice: its place has been played. Far back means they started over.
            if (-100..=0).contains(&ahead) && now - f.heard < Duration::from_secs(2) {
                return;
            }
            // A few went missing: the frame just before this one is partly in this packet, the rest is guessed.
            if (2..=4).contains(&ahead) && now - f.heard < Duration::from_millis(300) {
                for _ in 0..ahead - 2 {
                    if let Ok(n) = f.decoder.decode(&[], FRAME, &mut pcm) {
                        f.queue.extend(&pcm[..n]);
                    }
                }
                if let Ok(n) = f.decoder.decode_fec(opus, FRAME, &mut pcm) {
                    f.queue.extend(pcm[..n].iter().map(safe));
                }
            }
        }
        f.seq = Some(seq);
        f.heard = now;
        if f.queue.is_empty() {
            f.waiting = now;
        }
        if let Ok(n) = f.decoder.decode(opus, FRAME * 6, &mut pcm) {
            f.queue.extend(pcm[..n].iter().map(safe));
        }
        if f.queue.len() > TOO_FAR_BEHIND {
            let extra = f.queue.len() - CUSHION;
            f.queue.drain(..extra);
        }
    }

    /// The next stretch of everyone together.
    fn mix(&mut self, out: &mut [f32], now: Instant) {
        out.fill(0.0);
        for f in self.friends.values_mut() {
            if !f.playing {
                f.playing = f.queue.len() >= CUSHION || (!f.queue.is_empty() && now - f.waiting > Duration::from_millis(80));
            }
            if !f.playing {
                continue;
            }
            for s in out.iter_mut() {
                match f.queue.pop_front() {
                    Some(v) => *s += v,
                    None => {
                        f.playing = false;
                        break;
                    }
                }
            }
        }
        // Several people at once: bend the peaks instead of clipping them.
        for s in out.iter_mut() {
            if s.abs() > 0.8 {
                *s = s.signum() * (0.8 + 0.2 * ((s.abs() - 0.8) / 0.2).tanh());
            }
        }
    }
}

// ---------------------------------------------------------------- your voice

/// Microphone samples (48 kHz mono, any length) in, Opus frames out.
struct Voice {
    echo: Option<aec3::pipelines::linear::LinearPipeline>,
    denoise: Box<nnnoiseless::DenoiseState<'static>>,
    encoder: opus_pure::OpusEncoder,
    raw: Vec<f32>,
    clean: Vec<f32>,
    until: Option<Instant>,
    seq: u16,
}

impl Voice {
    fn new() -> Result<Self, String> {
        let format = aec3::nodes::audio::AudioFormat::ten_ms(RATE, 1);
        let echo = aec3::pipelines::linear::builder(format, format)
            .enable_noise_suppression(false)
            .build()
            .map_err(|e| log::warn!("voice: no echo cancelling: {e:?}"))
            .ok();
        let mut encoder = opus_pure::OpusEncoder::new(RATE as i32, 1, opus_pure::Application::Voip).map_err(|e| e.to_string())?;
        encoder.bitrate_bps = 24_000;
        encoder.use_inband_fec = true;
        encoder.packet_loss_perc = 5;
        Ok(Voice { echo, denoise: nnnoiseless::DenoiseState::new(), encoder, raw: Vec::new(), clean: Vec::new(), until: None, seq: 0 })
    }

    /// 10 ms of what the speakers are playing, so it can be taken out of the microphone.
    fn speakers(&mut self, played: &[f32]) {
        if let Some(echo) = &mut self.echo {
            let _ = echo.handle_render_frame(played);
        }
    }

    fn microphone(&mut self, samples: &[f32], noise: bool, silent: bool, now: Instant, mut send: impl FnMut(u16, Vec<u8>)) {
        self.raw.extend(samples.iter().map(|s| if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 }));
        let mut at = 0;
        while self.raw.len() - at >= TEN_MS {
            let block = &self.raw[at..at + TEN_MS];
            let mut out = [0f32; TEN_MS];
            let done = self.echo.as_mut().is_some_and(|echo| echo.process_capture_frame(block, &mut out).unwrap_or(false));
            if !done {
                out.copy_from_slice(block);
            }
            if noise {
                let loud = out.map(|s| s * 32768.0);
                let mut quiet = [0f32; TEN_MS];
                self.denoise.process_frame(&mut quiet, &loud);
                out = quiet.map(|s| (s / 32768.0).clamp(-1.0, 1.0));
            }
            self.clean.extend_from_slice(&out);
            at += TEN_MS;
        }
        self.raw.drain(..at);
        while self.clean.len() >= FRAME {
            let frame: Vec<f32> = self.clean.drain(..FRAME).collect();
            let rms = (frame.iter().map(|s| s * s).sum::<f32>() / FRAME as f32).sqrt();
            let db = if rms > 0.0 { 20.0 * rms.log10() } else { -100.0 };
            if db >= ACTIVATION_DB {
                self.until = Some(now + HANGOVER);
            }
            if silent || self.until.is_none_or(|t| now >= t) {
                continue;
            }
            let mut packet = [0u8; 1275];
            match self.encoder.encode(&frame, FRAME, &mut packet) {
                Ok(n) if n > 0 => {
                    self.seq = self.seq.wrapping_add(1);
                    send(self.seq, packet[..n].to_vec());
                }
                Ok(_) => {}
                Err(e) => log::warn!("voice: encoding failed: {e}"),
            }
        }
    }
}

// ---------------------------------------------------------------- a call

enum Msg {
    Mic(Vec<f32>),
    Played(Vec<f32>),
    Prefs(VoicePrefs),
    /// A device went away or changed.
    Lost,
    Stop,
}

#[derive(Default)]
struct Shared {
    muted: AtomicBool,
    deafened: AtomicBool,
    sent: Mutex<Option<Instant>>,
    problem: Mutex<String>,
    mixer: Mutex<Mixer>,
}

/// A running call's audio. Dropping it lets go of the microphone and the speakers.
pub struct Call {
    shared: Arc<Shared>,
    tx: Sender<Msg>,
}

impl Call {
    /// Opens the devices (on their own thread). `send` gets each encoded frame of your voice, in order.
    pub fn start(prefs: VoicePrefs, muted: bool, deafened: bool, send: impl Fn(u16, Vec<u8>) + Send + 'static) -> Call {
        let shared = Arc::new(Shared::default());
        shared.muted.store(muted, Relaxed);
        shared.deafened.store(deafened, Relaxed);
        let (tx, rx) = channel();
        let (shared2, tx2) = (shared.clone(), tx.clone());
        let started = std::thread::Builder::new().name("party voice".into()).spawn(move || run(prefs, shared2, tx2, rx, send));
        if let Err(e) = started {
            log::error!("voice: {e}");
        }
        Call { shared, tx }
    }

    /// A friend's frame, straight from the relay.
    pub fn hear(&self, slot: u32, seq: u16, opus: &[u8]) {
        if let Ok(mut m) = self.shared.mixer.lock() {
            m.hear(slot, seq, opus, Instant::now());
        }
    }

    pub fn set_muted(&self, on: bool) {
        self.shared.muted.store(on, Relaxed);
    }

    pub fn set_deafened(&self, on: bool) {
        self.shared.deafened.store(on, Relaxed);
    }

    /// Other devices, or noise suppression on or off: works during the call.
    pub fn set_prefs(&self, prefs: VoicePrefs) {
        let _ = self.tx.send(Msg::Prefs(prefs));
    }

    /// Your voice is going out right now.
    pub fn talking(&self) -> bool {
        self.shared.sent.lock().is_ok_and(|s| s.is_some_and(|t| t.elapsed() < SPEAKING))
    }

    /// This friend is being heard right now.
    pub fn hearing(&self, slot: u32) -> bool {
        self.shared.mixer.lock().is_ok_and(|m| m.friends.get(&slot).is_some_and(|f| f.heard.elapsed() < SPEAKING))
    }

    /// What's wrong with the devices, or nothing.
    pub fn problem(&self) -> String {
        self.shared.problem.lock().map(|p| p.clone()).unwrap_or_default()
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Stop);
    }
}

fn run(mut prefs: VoicePrefs, shared: Arc<Shared>, tx: Sender<Msg>, rx: Receiver<Msg>, send: impl Fn(u16, Vec<u8>)) {
    let mut voice = match Voice::new() {
        Ok(v) => v,
        Err(e) => {
            log::error!("voice: {e}");
            if let Ok(mut p) = shared.problem.lock() {
                *p = "Your microphone can't be used. You can still listen.".into();
            }
            return;
        }
    };
    let mut streams = open(&prefs, &shared, &tx);
    let mut reopen: Option<Instant> = None;
    loop {
        // A lost device gets a moment to come back or for Windows to pick another.
        if reopen.is_some_and(|t| Instant::now() >= t) {
            reopen = None;
            drop(streams);
            streams = open(&prefs, &shared, &tx);
        }
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Msg::Mic(samples)) => {
                let silent = shared.muted.load(Relaxed) || shared.deafened.load(Relaxed);
                voice.microphone(&samples, prefs.noise, silent, Instant::now(), |seq, frame| {
                    if let Ok(mut s) = shared.sent.lock() {
                        *s = Some(Instant::now());
                    }
                    send(seq, frame);
                });
            }
            Ok(Msg::Played(samples)) => voice.speakers(&samples),
            Ok(Msg::Prefs(next)) => {
                let devices = next.input != prefs.input || next.output != prefs.output;
                prefs = next;
                if devices {
                    drop(streams);
                    streams = open(&prefs, &shared, &tx);
                }
            }
            Ok(Msg::Lost) => reopen = Some(reopen.unwrap_or_else(|| Instant::now() + Duration::from_millis(700))),
            Err(RecvTimeoutError::Timeout) => {}
            Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

type Streams = (Option<cpal::Stream>, Option<cpal::Stream>);

/// Debug builds: ORBIT_VOICE_TEST=<folder> uses its mic.raw (48 kHz mono f32) as the microphone and writes what the
/// speakers would play to out.raw, so calls can be tested without anyone's real devices.
#[cfg(debug_assertions)]
fn test_devices(shared: &Arc<Shared>, tx: &Sender<Msg>) -> bool {
    use std::io::Write;
    let Some(dir) = std::env::var_os("ORBIT_VOICE_TEST").map(std::path::PathBuf::from) else { return false };
    let floats = |b: Vec<u8>| -> Vec<f32> { b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect() };
    let mic = floats(std::fs::read(dir.join("mic.raw")).unwrap_or_default());
    let Ok(mut out) = std::fs::File::create(dir.join("out.raw")) else { return false };
    let (shared, tx) = (shared.clone(), tx.clone());
    std::thread::spawn(move || {
        let t0 = Instant::now();
        for i in 0u64.. {
            std::thread::sleep(Duration::from_millis(10 * i).saturating_sub(t0.elapsed()));
            let mut block = [0f32; TEN_MS];
            if let Ok(mut m) = shared.mixer.lock() {
                m.mix(&mut block, Instant::now());
            }
            if shared.deafened.load(Relaxed) {
                block.fill(0.0);
            }
            let bytes: Vec<u8> = block.iter().flat_map(|s| s.to_le_bytes()).collect();
            let _ = out.write_all(&bytes);
            let at = i as usize * TEN_MS % (mic.len() / TEN_MS * TEN_MS).max(1);
            let said = mic.get(at..at + TEN_MS).map(<[f32]>::to_vec).unwrap_or_else(|| vec![0.0; TEN_MS]);
            // Ends with the call.
            if tx.send(Msg::Played(block.to_vec())).and_then(|_| tx.send(Msg::Mic(said))).is_err() {
                return log::info!("voice: test devices closed");
            }
        }
    });
    true
}

fn open(prefs: &VoicePrefs, shared: &Arc<Shared>, tx: &Sender<Msg>) -> Streams {
    #[cfg(debug_assertions)]
    if test_devices(shared, tx) {
        return (None, None);
    }
    let speakers = open_speakers(prefs, shared, tx).map_err(|e| log::warn!("voice: speakers: {e}")).ok();
    let microphone = open_microphone(prefs, tx).map_err(|e| log::warn!("voice: microphone: {e}")).ok();
    if let Ok(mut p) = shared.problem.lock() {
        *p = match (&microphone, &speakers) {
            (None, None) => "No microphone or speakers found.",
            (None, _) => "No microphone, or Windows is blocking it. You can still listen.",
            (_, None) => "No speakers found. Your friends can still hear you.",
            _ => "",
        }
        .into();
    }
    (microphone, speakers)
}

fn on_error(tx: &Sender<Msg>, what: &'static str) -> impl FnMut(cpal::Error) + Send + 'static {
    let tx = tx.clone();
    move |e| {
        use cpal::ErrorKind::*;
        log::warn!("voice: {what}: {e}");
        if matches!(e.kind(), DeviceNotAvailable | StreamInvalidated | DeviceBusy) {
            let _ = tx.send(Msg::Lost);
        }
    }
}

fn open_microphone(prefs: &VoicePrefs, tx: &Sender<Msg>) -> Result<cpal::Stream, String> {
    fn build<T: SizedSample>(device: &cpal::Device, config: cpal::StreamConfig, tx: &Sender<Msg>) -> Result<cpal::Stream, cpal::Error>
    where
        f32: FromSample<T>,
    {
        let channels = config.channels.max(1) as usize;
        let mut resampler = Resampler::new(config.sample_rate, RATE);
        let (tx2, mut mono) = (tx.clone(), Vec::new());
        device.build_input_stream(
            config,
            move |data: &[T], _: &_| {
                mono.clear();
                mono.extend(data.chunks_exact(channels).map(|c| c.iter().map(|s| f32::from_sample_(*s)).sum::<f32>() / channels as f32));
                let mut out = Vec::with_capacity(mono.len() * 2);
                resampler.run(&mono, |s| out.push(s));
                let _ = tx2.send(Msg::Mic(out));
            },
            on_error(tx, "microphone"),
            None,
        )
    }
    let device = pick(&prefs.input, true).ok_or("none")?;
    let found = device.default_input_config().map_err(|e| e.to_string())?;
    let config = found.config();
    log::info!("voice: microphone {} ({} Hz, {} ch)", name_of(&device), config.sample_rate, config.channels);
    let stream = match found.sample_format() {
        SampleFormat::I16 => build::<i16>(&device, config, tx),
        SampleFormat::I32 => build::<i32>(&device, config, tx),
        SampleFormat::U8 => build::<u8>(&device, config, tx),
        _ => build::<f32>(&device, config, tx),
    }
    .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(stream)
}

/// Plays whatever `fill` writes, 10 ms of 48 kHz mono at a time.
fn play(device: &cpal::Device, fill: impl FnMut(&mut [f32; TEN_MS]) + Send + 'static, failed: impl FnMut(cpal::Error) + Send + 'static) -> Result<cpal::Stream, String> {
    fn build<T: SizedSample + FromSample<f32>>(
        device: &cpal::Device,
        config: cpal::StreamConfig,
        mut fill: impl FnMut(&mut [f32; TEN_MS]) + Send + 'static,
        failed: impl FnMut(cpal::Error) + Send + 'static,
    ) -> Result<cpal::Stream, cpal::Error> {
        let channels = config.channels.max(1) as usize;
        let mut resampler = Resampler::new(RATE, config.sample_rate);
        let mut ready: VecDeque<f32> = VecDeque::new();
        device.build_output_stream(
            config,
            move |data: &mut [T], _: &_| {
                for frame in data.chunks_mut(channels) {
                    while ready.is_empty() {
                        let mut block = [0f32; TEN_MS];
                        fill(&mut block);
                        resampler.run(&block, |s| ready.push_back(s));
                    }
                    let s = ready.pop_front().unwrap_or(0.0);
                    // Voices come from the front left and right on surround sets.
                    for (i, out) in frame.iter_mut().enumerate() {
                        *out = T::from_sample_(if i < 2 { s } else { 0.0 });
                    }
                }
            },
            failed,
            None,
        )
    }
    let found = device.default_output_config().map_err(|e| e.to_string())?;
    let config = found.config();
    log::info!("voice: speakers {} ({} Hz, {} ch)", name_of(device), config.sample_rate, config.channels);
    let stream = match found.sample_format() {
        SampleFormat::I16 => build::<i16>(device, config, fill, failed),
        SampleFormat::I32 => build::<i32>(device, config, fill, failed),
        _ => build::<f32>(device, config, fill, failed),
    }
    .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(stream)
}

fn open_speakers(prefs: &VoicePrefs, shared: &Arc<Shared>, tx: &Sender<Msg>) -> Result<cpal::Stream, String> {
    let device = pick(&prefs.output, false).ok_or("none")?;
    let (shared, played) = (shared.clone(), tx.clone());
    play(
        &device,
        move |block| {
            match shared.mixer.lock() {
                Ok(mut m) => m.mix(block, Instant::now()),
                Err(_) => block.fill(0.0),
            }
            if shared.deafened.load(Relaxed) {
                block.fill(0.0);
            }
            let _ = played.send(Msg::Played(block.to_vec()));
        },
        on_error(tx, "speakers"),
    )
}

// ---------------------------------------------------------------- the ringtone

/// Rings (over and over) until dropped.
pub struct Ring {
    _stop: Sender<()>,
}

impl Ring {
    pub fn start(output: Option<String>, ogg: &'static [u8]) -> Ring {
        let (stop, stopped) = channel::<()>();
        #[cfg(debug_assertions)]
        if std::env::var_os("ORBIT_VOICE_TEST").is_some() {
            log::info!("voice: ringing");
            std::thread::spawn(move || {
                let _ = stopped.recv();
                log::info!("voice: stopped ringing");
            });
            return Ring { _stop: stop };
        }
        let _ = std::thread::Builder::new().name("ringtone".into()).spawn(move || {
            let tune = match decode_ogg(ogg) {
                Ok(t) if !t.is_empty() => t,
                Ok(_) => return,
                Err(e) => return log::warn!("voice: ringtone: {e}"),
            };
            let Some(device) = pick(&output, false) else { return };
            let mut at = 0;
            let stream = play(
                &device,
                move |block| {
                    for s in block.iter_mut() {
                        *s = tune[at] * 0.7;
                        at = (at + 1) % tune.len();
                    }
                },
                |e| log::warn!("voice: ringtone: {e}"),
            );
            match stream {
                // Ends when the Ring is dropped.
                Ok(_stream) => _ = stopped.recv(),
                Err(e) => log::warn!("voice: ringtone: {e}"),
            }
        });
        Ring { _stop: stop }
    }
}

/// An Ogg Vorbis file as 48 kHz mono.
fn decode_ogg(bytes: &[u8]) -> Result<Vec<f32>, String> {
    let mut reader = lewton::inside_ogg::OggStreamReader::new(std::io::Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let channels = reader.ident_hdr.audio_channels.max(1) as usize;
    let mut resampler = Resampler::new(reader.ident_hdr.audio_sample_rate, RATE);
    let mut out = Vec::new();
    while let Some(packet) = reader.read_dec_packet_itl().map_err(|e| e.to_string())? {
        let mono: Vec<f32> = packet.chunks_exact(channels).map(|c| c.iter().map(|s| *s as f32 / 32768.0).sum::<f32>() / channels as f32).collect();
        resampler.run(&mono, |s| out.push(s));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_and_mute_send_nothing() {
        let loud: Vec<f32> = (0..48000).map(|i| (i as f32 * 0.03).sin() * 0.3).collect();
        for (samples, silent, any) in [(vec![0.0; 48000], false, false), (loud.clone(), true, false), (loud, false, true)] {
            let (mut v, mut n) = (Voice::new().unwrap(), 0);
            v.microphone(&samples, false, silent, Instant::now(), |_, _| n += 1);
            assert_eq!(n > 0, any);
        }
    }

    #[test]
    fn what_goes_in_comes_out() {
        let mut v = Voice::new().unwrap();
        let mut m = Mixer::default();
        let loud: Vec<f32> = (0..48000).map(|i| (i as f32 * 0.03).sin() * 0.3).collect();
        let (t0, mut out) = (Instant::now(), Vec::new());
        for (i, c) in loud.chunks(TEN_MS).enumerate() {
            let now = t0 + Duration::from_millis(10 * i as u64);
            // Every 9th frame gets lost on the way.
            v.microphone(c, false, false, now, |seq, f| if seq % 9 != 5 { m.hear(3, seq, &f, now) });
            let mut b = [0f32; TEN_MS];
            m.mix(&mut b, now);
            out.extend(b);
        }
        let rms = (out[24000..].iter().map(|s| s * s).sum::<f32>() / 24000.0).sqrt();
        assert!(rms > 0.03, "{rms}");
    }

    #[test]
    fn bad_input_is_harmless() {
        let mut v = Voice::new().unwrap();
        let odd: Vec<f32> = (0..48000 * 5).map(|i| match i % 7 { 0 => f32::NAN, 1 => f32::INFINITY, 2 => 50.0, 3 => -50.0, _ => ((i * 7919) % 200) as f32 / 100.0 - 1.0 }).collect();
        for c in odd.chunks(777) { v.speakers(&[1.0; TEN_MS]); v.microphone(c, true, false, Instant::now(), |_, _| {}); }
        let mut m = Mixer::default();
        let mut x = 1u32;
        for i in 0..20000u32 {
            let len = (i % 200) as usize;
            let junk: Vec<u8> = (0..len).map(|_| { x = x.wrapping_mul(1664525).wrapping_add(1013904223); (x >> 24) as u8 }).collect();
            m.hear(i % 9, (x >> 16) as u16, &junk, Instant::now());
            let mut b = [0f32; TEN_MS];
            m.mix(&mut b, Instant::now());
            assert!(b.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        }
    }

    #[test]
    fn rates_convert() {
        for (from, to) in [(44100, 48000), (48000, 44100), (96000, 48000), (16000, 48000)] {
            let tone: Vec<f32> = (0..from).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / from as f32).sin()).collect();
            let (mut r, mut out) = (Resampler::new(from, to), Vec::new());
            for c in tone.chunks(441) { r.run(c, |s| out.push(s)); }
            assert!((out.len() as i64 - to as i64).abs() <= 2, "{from}->{to}: {}", out.len());
            assert!(out.windows(2).all(|w| (w[0] - w[1]).abs() < 440.0 * 6.4 / to as f32), "{from}->{to} has a jump");
        }
        assert!(decode_ogg(include_bytes!("../../../../src/assets/sounds/ringtone.ogg")).unwrap().len() > 48000);
    }
}
