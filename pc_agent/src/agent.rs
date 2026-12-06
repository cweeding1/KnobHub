//! The agent: links the knob to this PC over USB serial.
//!
//! Sends one JSON line per message to the knob:
//!   stats   CPU/GPU load, RAM/VRAM, network, temperatures,
//!           whether the PC is locked                        (every second)
//!   mixer   master + per-app volume                          (on change)
//!   voice   current Discord voice channel and its members    (on change)
//!   notify  a Discord notification                           (as they arrive)
//!   avatar  a Discord member's picture                       (once per member)
//! and receives volume/mute/leave and Discord mute/deafen commands back.
//!
//! It also takes screenshots of the knob's screen for `knobhub screenshot`.
//!
//! It finds the knob by its USB ID and reconnects whenever it's plugged back
//! in. Stop it before flashing new firmware: it holds the COM port open.
use std::collections::HashSet;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use windows::core::w;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Threading::CreateMutexW;

use crate::avatars::{self, Avatars};
use crate::discord::{DiscordVoice, Snapshot};
use crate::gpu::GpuStats;
use crate::link::Link;
use crate::mixer::{Entry, Mixer};
use crate::ovl::{wait_any, Event};
use crate::stats::{self, SysStats};
use crate::{error, info, lock, paths, shots, temps, warn};

const GB: f64 = 1024.0 * 1024.0 * 1024.0;
const STATS_EVERY: Duration = Duration::from_secs(1);
/// Resend the mixer and the voice channel this often even without changes.
const RESEND_AFTER: Duration = Duration::from_secs(3);
/// The gap between avatars, which are large, to keep the link responsive.
const AVATAR_GAP: Duration = Duration::from_millis(100);
const MAX_VOICE_USERS: usize = 16;

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

/// Whether a 0/1 or true/false field in a command from the knob is on.
fn is_on(value: &Value) -> bool {
    value.as_bool().unwrap_or_else(|| value.as_f64().is_some_and(|n| n != 0.0))
}

fn first_chars(text: &str, max: usize) -> &str {
    text.char_indices().nth(max).map_or(text, |(end, _)| &text[..end])
}

fn mixer_message(entries: &[Entry]) -> Value {
    let sessions: Vec<Value> =
        entries.iter().map(|e| json!({"id": e.id, "n": e.name, "v": e.volume, "m": e.muted as u8})).collect();
    json!({"t": "mixer", "s": sessions})
}

fn voice_message(voice: &Snapshot) -> Value {
    let mut msg = json!({"t": "voice", "st": voice.status, "sm": voice.self_mute as u8, "sd": voice.self_deaf as u8});
    if let Some(channel) = &voice.channel {
        let users: Vec<Value> = channel
            .users
            .iter()
            .take(MAX_VOICE_USERS)
            .map(|u| json!({"id": u.id, "n": u.name, "s": u.speaking as u8, "m": u.muted as u8, "d": u.deaf as u8}))
            .collect();
        msg["ch"] = json!(channel.name);
        msg["g"] = json!(channel.guild);
        msg["u"] = json!(users);
    }
    msg
}

/// Runs the agent. Only returns if another copy is already running.
pub fn run() {
    let dir = paths::data_dir();
    crate::log::init(&dir.join("pc_agent.log"), std::env::var_os("KNOBHUB_DEBUG").is_some());
    std::panic::set_hook(Box::new(|panic| error!("agent", "agent crashed: {panic}")));

    // Two agents would fight over the knob's port.
    let single = unsafe { CreateMutexW(None, true, w!("KnobHubAgent")) };
    if single.is_err() || unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return warn!("agent", "another KnobHub agent is already running; this one is stopping");
    }
    info!("agent", "KnobHub agent {} started", env!("CARGO_PKG_VERSION"));

    // Set by the other threads when they have something for this one.
    let wake = Arc::new(Event::new().expect("creating an event"));
    let (notify, notifications) = mpsc::channel();
    let discord = DiscordVoice::start(dir.clone(), notify, wake.clone()).expect("creating an event");
    let avatars = Avatars::start(wake.clone());
    let shot_requests = shots::start(wake.clone());
    let temperatures = temps::start();
    lock::start();

    let mut link = Link::new();
    let mut system = SysStats::new();
    let mut gpu = GpuStats::new();
    let mut mixer = Mixer::new().map_err(|e| warn!("agent", "mixer unavailable: {e}")).ok();
    let host = stats::hostname();

    let mut next_stats = Instant::now();
    let mut next_avatar = Instant::now();
    let mut last_mixer: Option<Vec<Entry>> = None;
    let mut last_voice: Option<u64> = None;
    let (mut mixer_sent, mut voice_sent) = (Instant::now(), Instant::now());
    let mut mixer_failing = false;
    // What the knob has. It forgets them when it restarts.
    let mut sent_avatars: HashSet<avatars::Key> = HashSet::new();
    let mut avatars_waiting = false;

    loop {
        // Sleep until the knob says something, another thread has news, or
        // the next reading is due.
        let mut due = next_stats;
        if avatars_waiting {
            due = due.min(next_avatar);
        }
        let mut events = vec![wake.0];
        events.extend(link.read_event());
        wait_any(&events, due.saturating_duration_since(Instant::now()).as_millis() as u32);
        let now = Instant::now();
        let mut mixer_dirty = false;

        for cmd in link.commands() {
            let name = cmd["cmd"].as_str().unwrap_or("");
            let done = match (name, &mut mixer) {
                ("vol", Some(mixer)) => match (cmd["id"].as_str(), cmd["v"].as_f64()) {
                    (Some(id), Some(volume)) => mixer.set_volume(id, volume).map_err(|e| e.to_string()),
                    _ => Err("it has no id or volume".into()),
                },
                ("mute", Some(mixer)) => match cmd["id"].as_str() {
                    Some(id) => mixer.set_mute(id, is_on(&cmd["m"])).map_err(|e| e.to_string()),
                    None => Err("it has no id".into()),
                },
                _ => Ok(()),
            };
            if let Err(e) = done {
                warn!("agent", "command {cmd} failed: {e}");
            }
            match name {
                "leave" => discord.leave(),
                "dmute" => discord.set_mute(is_on(&cmd["m"])),
                "ddeaf" => discord.set_deaf(is_on(&cmd["d"])),
                _ => {}
            }
            mixer_dirty = true;
        }

        // These two are answered even with no knob: a notification is old news by the
        // time one is plugged in, and a screenshot request is waiting for its reply.
        for (title, body) in notifications.try_iter() {
            link.send(&json!({"t": "notify", "title": first_chars(&title, 80), "body": first_chars(&body, 200)}));
        }

        for request in shot_requests.try_iter() {
            let saved = link
                .capture()
                .ok_or("no screenshot from the knob, or it arrived damaged (is it plugged in?)".to_string());
            let saved = saved.and_then(|(width, height, frame)| {
                shots::save(&dir.join("screenshots"), width, height, &frame, &request.name)
                    .map_err(|e| format!("couldn't save it: {e}"))
            });
            let answer = match saved {
                Ok(path) => {
                    info!("agent", "saved screenshot {}", path.display());
                    format!("saved {}", path.display())
                }
                Err(e) => {
                    warn!("agent", "screenshot {} failed: {e}", request.name);
                    format!("error: {e}")
                }
            };
            let _ = request.reply.send(answer);
        }

        if !link.connected() {
            // Nothing to measure for. Look for the knob again in a second.
            next_stats = now + STATS_EVERY;
            continue;
        }
        if link.take_fresh() {
            // A knob that has just been plugged in, or restarted, has nothing yet.
            system.reset();
            (last_mixer, last_voice) = (None, None);
            sent_avatars.clear();
            next_stats = now + STATS_EVERY;
            mixer_dirty = true;
        }

        if now >= next_stats {
            next_stats = now + STATS_EVERY;
            let (ram_used, ram_total) = stats::memory();
            let (gpu_load, vram_used) = gpu.sample();
            let (cpu_temp, gpu_temp) = temperatures.get();
            let (down, up) = system.net_speed();
            link.send(&json!({
                "t": "stats", "host": host,
                "cpu": round1(system.cpu_percent()), "gpu": round1(gpu_load),
                "ram": [round1(ram_used as f64 / GB), round1(ram_total as f64 / GB)],
                "vram": [round1(vram_used as f64 / GB), round1(gpu.vram_total as f64 / GB)],
                "down": down, "up": up,
                "ct": cpu_temp, "gt": gpu_temp, "lk": lock::is_locked() as u8,
            }));
            mixer_dirty = true; // also re-read the mixer once a second
        }

        if let (true, Some(mixer)) = (mixer_dirty, &mut mixer) {
            let entries = match mixer.snapshot() {
                Ok(entries) => {
                    mixer_failing = false;
                    Some(entries)
                }
                Err(e) => {
                    // Once per failure, not once a second: there may simply be no sound device.
                    if !std::mem::replace(&mut mixer_failing, true) {
                        warn!("agent", "mixer read failed: {e}");
                    }
                    last_mixer.clone()
                }
            };
            if let Some(entries) = entries {
                let changed = last_mixer.as_ref() != Some(&entries);
                if (changed || now.duration_since(mixer_sent) >= RESEND_AFTER) && link.send(&mixer_message(&entries)) {
                    (last_mixer, mixer_sent) = (Some(entries), now);
                }
            }
        }

        let voice = discord.snapshot();
        if (last_voice != Some(voice.version) || now.duration_since(voice_sent) >= RESEND_AFTER)
            && link.send(&voice_message(&voice))
        {
            (last_voice, voice_sent) = (Some(voice.version), now);
        }

        // Send each member's avatar once it has downloaded, one at a time.
        avatars_waiting = false;
        for user in voice.channel.iter().flat_map(|channel| channel.users.iter().take(MAX_VOICE_USERS)) {
            let key = (user.id.clone(), user.avatar.clone());
            if sent_avatars.contains(&key) {
                continue;
            }
            let Some(px) = avatars.get(&key) else { continue };
            if now < next_avatar {
                avatars_waiting = true;
                break;
            }
            if link.send(&json!({"t": "avatar", "id": user.id, "px": &*px})) {
                sent_avatars.insert(key);
                info!("agent", "sent avatar for {}", user.name);
                next_avatar = now + AVATAR_GAP;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discord::{Channel, User};

    #[test]
    fn builds_the_messages_the_knob_expects() {
        let entries = [Entry { id: "master".into(), name: "Master".into(), volume: 70, muted: false }];
        assert_eq!(
            mixer_message(&entries).to_string(),
            r#"{"s":[{"id":"master","m":0,"n":"Master","v":70}],"t":"mixer"}"#
        );

        let user =
            User { id: "42".into(), avatar: None, name: "Birdie".into(), muted: true, deaf: false, speaking: true };
        let channel = Channel { name: "General".into(), guild: "Weekend Crew".into(), users: vec![user; 20] };
        let mut voice =
            Snapshot { status: "ok", channel: Some(channel), self_mute: false, self_deaf: true, version: 3 };
        let msg = voice_message(&voice);
        assert_eq!(
            (msg["ch"].as_str(), msg["g"].as_str(), msg["sd"].as_u64()),
            (Some("General"), Some("Weekend Crew"), Some(1))
        );
        assert_eq!(msg["u"].as_array().unwrap().len(), MAX_VOICE_USERS);
        assert_eq!(msg["u"][0].to_string(), r#"{"d":0,"id":"42","m":1,"n":"Birdie","s":1}"#);

        voice.channel = None;
        assert_eq!(voice_message(&voice).to_string(), r#"{"sd":1,"sm":0,"st":"ok","t":"voice"}"#);
    }

    #[test]
    fn reads_fields_from_the_knob() {
        assert!(is_on(&json!(1)) && is_on(&json!(true)) && !is_on(&json!(0)) && !is_on(&json!(null)));
        assert_eq!(first_chars("héllo", 2), "hé");
        assert_eq!(first_chars("hi", 80), "hi");
        assert_eq!(round1(21.26), 21.3);
    }
}
