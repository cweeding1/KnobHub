//! A small client for the Discord desktop app's local RPC interface.
//!
//! Tracks the voice channel you're in, who is in it and who is speaking, your
//! own mute and deafen state, and forwards message notifications. It uses
//! your own Discord developer application (see `discord.json`); the first run
//! asks you to approve it inside Discord.
use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::http::Client;
use crate::ovl::{wait_any, Event, OvFile};
use crate::{info, warn};

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;
const SCOPES: [&str; 4] = ["rpc", "rpc.voice.read", "rpc.voice.write", "rpc.notifications.read"];
const REDIRECT_URI: &str = "http://127.0.0.1";
const TOKEN_URL: &str = "https://discord.com/api/oauth2/token";
const VOICE_EVENTS: [&str; 5] =
    ["VOICE_STATE_CREATE", "VOICE_STATE_UPDATE", "VOICE_STATE_DELETE", "SPEAKING_START", "SPEAKING_STOP"];
const MAX_FRAME: usize = 16 * 1024 * 1024;
const DISCORD_PIPES: &str = r"\\.\pipe\discord-ipc-";

#[derive(Clone, Debug, PartialEq)]
pub struct User {
    pub id: String,
    /// The hash of their picture, or None for one of Discord's default pictures.
    pub avatar: Option<String>,
    pub name: String,
    pub muted: bool,
    pub deaf: bool,
    pub speaking: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Channel {
    pub name: String,
    pub guild: String,
    pub users: Vec<User>,
}

/// What the knob's Discord screen needs. `version` goes up with every change.
#[derive(Clone, Debug)]
pub struct Snapshot {
    /// starting | no_config | no_discord | approve | denied | error | ok
    pub status: &'static str,
    pub channel: Option<Channel>,
    pub self_mute: bool,
    pub self_deaf: bool,
    pub version: u64,
}

struct Shared {
    state: Mutex<Snapshot>,
    /// Tells the agent's main loop that something changed.
    changed: Arc<Event>,
    /// Tells the session thread that a command is waiting.
    command: Event,
}

/// A command for Discord, with what to log once it's done.
struct Command {
    cmd: &'static str,
    args: Value,
    done: &'static str,
}

/// The connection to Discord. It runs on its own thread.
pub struct DiscordVoice {
    shared: Arc<Shared>,
    commands: Sender<Command>,
}

impl DiscordVoice {
    /// `dir` holds `discord.json` and the saved token. Notifications arrive
    /// on `notify` as (title, body). `changed` is set whenever there's news.
    pub fn start(dir: PathBuf, notify: Sender<(String, String)>, changed: Arc<Event>) -> io::Result<DiscordVoice> {
        Self::start_on(DISCORD_PIPES, dir, notify, changed)
    }

    /// `pipes` is the start of the pipe's name, which ends in a number from 0 to 9.
    fn start_on(
        pipes: &str,
        dir: PathBuf,
        notify: Sender<(String, String)>,
        changed: Arc<Event>,
    ) -> io::Result<DiscordVoice> {
        let state = Snapshot { status: "starting", channel: None, self_mute: false, self_deaf: false, version: 0 };
        let shared = Arc::new(Shared { state: Mutex::new(state), changed, command: Event::new()? });
        let (commands, queue) = mpsc::channel();
        let mut session = Session {
            shared: shared.clone(),
            commands: queue,
            notify,
            dir,
            pipes: pipes.to_string(),
            pipe: None,
            channel_id: None,
            deferred: VecDeque::new(),
            nonce: 0,
        };
        std::thread::spawn(move || loop {
            if let Err(e) = session.run() {
                warn!("discord", "discord session ended: {e}");
                let status = session.shared.state.lock().unwrap().status;
                if matches!(status, "ok" | "approve" | "starting") {
                    session.update(|state| (state.status, state.channel) = ("error", None));
                }
                std::thread::sleep(Duration::from_secs(5));
            }
        });
        Ok(DiscordVoice { shared, commands })
    }

    pub fn version(&self) -> u64 {
        self.shared.state.lock().unwrap().version
    }

    /// The current state, with the channel's members sorted by name.
    pub fn snapshot(&self) -> Snapshot {
        let mut snapshot = self.shared.state.lock().unwrap().clone();
        if let Some(channel) = &mut snapshot.channel {
            channel.users.sort_by_key(|user| user.name.to_lowercase());
        }
        snapshot
    }

    // The session thread owns the pipe, so commands are queued for it.
    fn queue(&self, cmd: &'static str, args: Value, done: &'static str) {
        let _ = self.commands.send(Command { cmd, args, done });
        self.shared.command.set();
    }

    /// Leaves the current voice channel.
    pub fn leave(&self) {
        self.queue("SELECT_VOICE_CHANNEL", json!({"channel_id": null, "force": true}), "left voice channel");
    }

    pub fn set_mute(&self, muted: bool) {
        // Unmuting also undeafens, like clicking the mic in Discord.
        let args = if muted { json!({"mute": true}) } else { json!({"mute": false, "deaf": false}) };
        self.queue("SET_VOICE_SETTINGS", args, if muted { "muted" } else { "unmuted" });
    }

    pub fn set_deaf(&self, deaf: bool) {
        self.queue("SET_VOICE_SETTINGS", json!({"deaf": deaf}), if deaf { "deafened" } else { "undeafened" });
    }
}

#[derive(Debug)]
enum Error {
    /// Discord answered a command with an error.
    Rpc(String),
    /// The connection or something around it failed.
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Rpc(message) | Error::Other(message) => f.write_str(message),
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Error {
        Error::Other(e.to_string())
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Error {
        Error::Other(e.to_string())
    }
}

/// Discord's pipe. Each message is an 8-byte header (opcode, length) and then JSON.
struct Pipe {
    file: OvFile,
    inbox: Vec<u8>,
}

impl Pipe {
    fn connect(pipes: &str) -> Option<Pipe> {
        let file = (0..10).find_map(|i| OvFile::open(&format!("{pipes}{i}")).ok())?;
        Some(Pipe { file, inbox: Vec::new() })
    }

    fn send(&mut self, op: u32, payload: &Value) -> Result<(), Error> {
        let data = payload.to_string();
        let mut frame = Vec::with_capacity(8 + data.len());
        frame.extend_from_slice(&op.to_le_bytes());
        frame.extend_from_slice(&(data.len() as u32).to_le_bytes());
        frame.extend_from_slice(data.as_bytes());
        Ok(self.file.write_all(&frame, 5000)?)
    }

    /// Takes one whole message out of what has been read so far.
    fn take_frame(&mut self) -> Result<Option<Value>, Error> {
        let Some(header) = self.inbox.get(..8) else { return Ok(None) };
        let op = u32::from_le_bytes(header[..4].try_into().unwrap());
        let len = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
        if len > MAX_FRAME {
            return Err(Error::Other("oversized message from Discord".into()));
        }
        let Some(body) = self.inbox.get(8..8 + len) else { return Ok(None) };
        let payload: Value = serde_json::from_slice(body)?;
        self.inbox.drain(..8 + len);
        if op == OP_CLOSE {
            return Err(Error::Other(payload["message"].as_str().unwrap_or("closed by Discord").to_string()));
        }
        Ok(Some(payload))
    }

    /// The next message, if all of it has arrived. If not, the file's read
    /// event is signalled when more has.
    fn try_recv(&mut self) -> Result<Option<Value>, Error> {
        loop {
            if let Some(frame) = self.take_frame()? {
                return Ok(Some(frame));
            }
            match self.file.read()? {
                Some([]) => return Err(Error::Other("pipe closed".into())),
                Some(data) => self.inbox.extend_from_slice(data),
                None => return Ok(None),
            }
        }
    }

    /// Waits for the next message.
    fn recv(&mut self) -> Result<Value, Error> {
        loop {
            if let Some(frame) = self.try_recv()? {
                return Ok(frame);
            }
            wait_any(&[self.file.read_event()], u32::MAX);
        }
    }
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// A config value as text, whether it was written as a string or a number.
fn text(value: &Value) -> String {
    value.as_str().map_or_else(|| value.as_u64().map(|n| n.to_string()).unwrap_or_default(), str::to_string)
}

/// A member, from one of Discord's voice states.
fn user_from(state: &Value, speaking: bool) -> Option<User> {
    let (user, voice) = (&state["user"], &state["voice_state"]);
    let flag = |value: &Value| value.as_bool().unwrap_or(false);
    let name = [&state["nick"], &user["global_name"], &user["username"]]
        .iter()
        .find_map(|name| name.as_str().filter(|name| !name.is_empty()))
        .unwrap_or("?");
    Some(User {
        id: user["id"].as_str().filter(|id| !id.is_empty())?.to_string(),
        avatar: user["avatar"].as_str().filter(|hash| !hash.is_empty()).map(str::to_string),
        name: name.to_string(),
        muted: flag(&voice["mute"]) || flag(&voice["self_mute"]) || flag(&state["mute"]),
        deaf: flag(&voice["deaf"]) || flag(&voice["self_deaf"]),
        speaking,
    })
}

/// Whether a saved token covers every permission the agent asks for. One
/// from before a permission was added has to be approved again.
fn has_scopes(token: &Value) -> bool {
    let granted: Vec<&str> = token["scope"].as_str().unwrap_or("").split_whitespace().collect();
    SCOPES.iter().all(|scope| granted.contains(scope))
}

/// One connection to Discord, from the handshake until it drops.
struct Session {
    shared: Arc<Shared>,
    commands: Receiver<Command>,
    notify: Sender<(String, String)>,
    dir: PathBuf,
    pipes: String,
    pipe: Option<Pipe>,
    channel_id: Option<String>,
    /// Events that arrived while a command was waiting for its reply.
    deferred: VecDeque<Value>,
    nonce: u64,
}

impl Session {
    /// Changes the shared state and tells the agent's main loop, unless nothing changed.
    fn update(&self, change: impl FnOnce(&mut Snapshot)) {
        let mut state = self.shared.state.lock().unwrap();
        let before = (state.status, state.channel.clone(), state.self_mute, state.self_deaf);
        change(&mut state);
        if before != (state.status, state.channel.clone(), state.self_mute, state.self_deaf) {
            state.version += 1;
            drop(state);
            self.shared.changed.set();
        }
    }

    fn pipe(&mut self) -> Result<&mut Pipe, Error> {
        self.pipe.as_mut().ok_or_else(|| Error::Other("not connected".into()))
    }

    /// Sends a command and waits for its reply. Events that arrive meanwhile are kept for afterwards.
    fn call(&mut self, cmd: &str, args: Value, evt: Option<&str>) -> Result<Value, Error> {
        self.nonce += 1;
        let nonce = format!("knob-{}", self.nonce);
        let mut msg = json!({"cmd": cmd, "args": args, "nonce": nonce});
        if let Some(evt) = evt {
            msg["evt"] = json!(evt);
        }
        self.pipe()?.send(OP_FRAME, &msg)?;
        loop {
            let mut reply = self.pipe()?.recv()?;
            if reply["nonce"] != nonce.as_str() {
                self.deferred.push_back(reply);
            } else if reply["evt"] == "ERROR" {
                return Err(Error::Rpc(reply["data"]["message"].as_str().unwrap_or("unknown error").to_string()));
            } else {
                return Ok(reply["data"].take());
            }
        }
    }

    /// Like `call`, but an error from Discord itself is passed back and not treated as fatal.
    fn try_call(&mut self, cmd: &str, args: Value, evt: Option<&str>) -> Result<Result<Value, String>, Error> {
        match self.call(cmd, args, evt) {
            Ok(data) => Ok(Ok(data)),
            Err(Error::Rpc(message)) => Ok(Err(message)),
            Err(e) => Err(e),
        }
    }

    fn handle_event(&mut self, msg: &Value) -> Result<(), Error> {
        let data = &msg["data"];
        match msg["evt"].as_str().unwrap_or("") {
            "VOICE_CHANNEL_SELECT" => self.follow_channel(data["channel_id"].as_str().map(str::to_string))?,
            "VOICE_STATE_CREATE" | "VOICE_STATE_UPDATE" => self.upsert_user(data),
            "VOICE_STATE_DELETE" => {
                let id = data["user"]["id"].as_str();
                self.update(|state| {
                    if let Some(channel) = &mut state.channel {
                        channel.users.retain(|user| Some(user.id.as_str()) != id);
                    }
                });
            }
            "SPEAKING_START" => self.set_speaking(data["user_id"].as_str(), true),
            "SPEAKING_STOP" => self.set_speaking(data["user_id"].as_str(), false),
            "VOICE_SETTINGS_UPDATE" => self.set_self(data),
            "NOTIFICATION_CREATE" => {
                let part = |key: &str, fallback: &str| {
                    data[key].as_str().filter(|s| !s.is_empty()).unwrap_or(fallback).to_string()
                };
                let _ = self.notify.send((part("title", "Discord"), part("body", "")));
                self.shared.changed.set();
            }
            _ => {}
        }
        Ok(())
    }

    fn upsert_user(&self, voice_state: &Value) {
        self.update(|state| {
            let Some(channel) = &mut state.channel else { return };
            let Some(mut user) = user_from(voice_state, false) else { return };
            match channel.users.iter_mut().find(|known| known.id == user.id) {
                Some(known) => {
                    user.speaking = known.speaking;
                    *known = user;
                }
                None => channel.users.push(user),
            }
        });
    }

    fn set_speaking(&self, id: Option<&str>, speaking: bool) {
        self.update(|state| {
            let users = state.channel.iter_mut().flat_map(|channel| &mut channel.users);
            for user in users.filter(|user| Some(user.id.as_str()) == id) {
                user.speaking = speaking;
            }
        });
    }

    fn set_self(&self, settings: &Value) {
        let flag = |key: &str| settings[key].as_bool().unwrap_or(false);
        self.update(|state| (state.self_mute, state.self_deaf) = (flag("mute"), flag("deaf")));
    }

    /// Starts following the voice channel you're now in, or none.
    fn follow_channel(&mut self, channel_id: Option<String>) -> Result<(), Error> {
        if let Some(old) = self.channel_id.take() {
            for evt in VOICE_EVENTS {
                let _ = self.try_call("UNSUBSCRIBE", json!({"channel_id": old}), Some(evt))?;
            }
        }
        let Some(id) = channel_id else {
            self.update(|state| state.channel = None);
            return Ok(());
        };

        let channel = self.call("GET_CHANNEL", json!({"channel_id": id}), None)?;
        let guild = match channel["guild_id"].as_str().filter(|id| !id.is_empty()) {
            Some(guild_id) => match self.try_call("GET_GUILD", json!({"guild_id": guild_id}), None)? {
                Ok(guild) => guild["name"].as_str().unwrap_or("").to_string(),
                Err(_) => String::new(),
            },
            None => "Direct call".to_string(),
        };
        let name = channel["name"].as_str().filter(|name| !name.is_empty()).unwrap_or("Voice").to_string();
        // News still waiting from the channel just left doesn't belong in this one.
        self.deferred.retain(|event| !event["evt"].as_str().is_some_and(|evt| VOICE_EVENTS.contains(&evt)));
        self.update(|state| state.channel = Some(Channel { name, guild, users: Vec::new() }));
        for voice_state in channel["voice_states"].as_array().into_iter().flatten() {
            self.upsert_user(voice_state);
        }
        for evt in VOICE_EVENTS {
            self.call("SUBSCRIBE", json!({"channel_id": id}), Some(evt))?;
        }
        self.channel_id = Some(id);
        Ok(())
    }

    // ---------- Signing in ----------

    fn token_file(&self) -> PathBuf {
        self.dir.join("discord_token.json")
    }

    /// Trades a code or a refresh token for an access token, and saves the result.
    fn token_request(&self, client_id: &str, client_secret: &str, fields: &[(&str, &str)]) -> Result<String, Error> {
        let mut form = vec![("client_id", client_id), ("client_secret", client_secret)];
        form.extend_from_slice(fields);
        let response = Client::new(15_000)?.post_form(TOKEN_URL, &[], &form)?;
        if response.status != 200 {
            return Err(Error::Other(format!(
                "Discord's token service answered {}: {:.200}",
                response.status,
                response.text()
            )));
        }
        let mut token: Value = serde_json::from_slice(&response.body)?;
        // An hour early, so that it's never used right as it runs out.
        token["expires_at"] = json!(now() + token["expires_in"].as_f64().unwrap_or(604800.0) - 3600.0);
        std::fs::write(self.token_file(), token.to_string())?;
        token["access_token"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| Error::Other("no access token in Discord's answer".into()))
    }

    fn access_token(&mut self, client_id: &str, client_secret: &str) -> Result<String, Error> {
        let saved =
            std::fs::read_to_string(self.token_file()).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok());
        if saved.as_ref().is_some_and(|token| !has_scopes(token)) {
            info!("discord", "token is missing scopes, asking Discord again");
        }
        if let Some(token) = saved.filter(has_scopes) {
            if let Some(access) =
                token["access_token"].as_str().filter(|_| now() < token["expires_at"].as_f64().unwrap_or(0.0))
            {
                return Ok(access.to_string());
            }
            if let Some(refresh) = token["refresh_token"].as_str().filter(|refresh| !refresh.is_empty()) {
                let fields = [("grant_type", "refresh_token"), ("refresh_token", refresh)];
                match self.token_request(client_id, client_secret, &fields) {
                    Ok(access) => return Ok(access),
                    Err(e) => warn!("discord", "token refresh failed: {e}"),
                }
            }
        }
        // First run: Discord shows an approval prompt in the app.
        self.update(|state| state.status = "approve");
        // AUTHORIZE rejects a redirect_uri, but Discord still requires one to be
        // registered on the app, and the token exchange below must send it.
        let reply = self.call("AUTHORIZE", json!({"client_id": client_id, "scopes": SCOPES}), None)?;
        let code = reply["code"].as_str().ok_or_else(|| Error::Other("no code in Discord's answer".into()))?;
        let fields = [("grant_type", "authorization_code"), ("code", code), ("redirect_uri", REDIRECT_URI)];
        self.token_request(client_id, client_secret, &fields)
    }

    // ---------- The connection ----------

    fn run(&mut self) -> Result<(), Error> {
        let config: Value = std::fs::read_to_string(self.dir.join("discord.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(Value::Null);
        let (client_id, client_secret) = (text(&config["client_id"]), text(&config["client_secret"]));
        if client_id.is_empty() || client_secret.is_empty() {
            self.update(|state| (state.status, state.channel) = ("no_config", None));
            std::thread::sleep(Duration::from_secs(30));
            return Ok(());
        }
        let Some(pipe) = Pipe::connect(&self.pipes) else {
            self.update(|state| (state.status, state.channel) = ("no_discord", None));
            std::thread::sleep(Duration::from_secs(5));
            return Ok(());
        };
        self.pipe = Some(pipe);
        let result = self.converse(&client_id, &client_secret);
        self.pipe = None;
        self.channel_id = None;
        self.deferred.clear();
        result
    }

    fn converse(&mut self, client_id: &str, client_secret: &str) -> Result<(), Error> {
        self.pipe()?.send(OP_HANDSHAKE, &json!({"v": 1, "client_id": client_id}))?;
        self.pipe()?.recv()?; // READY

        let signed_in = self
            .access_token(client_id, client_secret)
            .and_then(|token| self.call("AUTHENTICATE", json!({"access_token": token}), None));
        match signed_in {
            Ok(_) => {}
            Err(Error::Rpc(message)) => {
                let lower = message.to_lowercase();
                if lower.contains("denied") || lower.contains("cancel") {
                    self.update(|state| state.status = "denied");
                    std::thread::sleep(Duration::from_secs(60));
                    return Ok(());
                }
                warn!("discord", "authenticate failed ({message}), clearing token");
                let _ = std::fs::remove_file(self.token_file());
                return Err(Error::Rpc(message));
            }
            Err(e) => return Err(e),
        }

        self.update(|state| state.status = "ok");
        self.call("SUBSCRIBE", json!({}), Some("VOICE_CHANNEL_SELECT"))?;
        self.call("SUBSCRIBE", json!({}), Some("VOICE_SETTINGS_UPDATE"))?;
        let settings = self.call("GET_VOICE_SETTINGS", json!({}), None)?;
        self.set_self(&settings);
        if let Err(message) = self.try_call("SUBSCRIBE", json!({}), Some("NOTIFICATION_CREATE"))? {
            warn!("discord", "notifications unavailable: {message}");
        }
        let selected = self.call("GET_SELECTED_VOICE_CHANNEL", json!({}), None)?;
        self.follow_channel(selected["id"].as_str().map(str::to_string))?;
        // Taps from while Discord was unreachable are stale by now.
        while self.commands.try_recv().is_ok() {}

        loop {
            while let Ok(Command { cmd, args, done }) = self.commands.try_recv() {
                match self.try_call(cmd, args, None)? {
                    Ok(_) => info!("discord", "{done}"),
                    Err(message) => warn!("discord", "{cmd} failed: {message}"),
                }
            }
            let event = match self.deferred.pop_front() {
                Some(event) => Some(event),
                None => self.pipe()?.try_recv()?,
            };
            match event {
                Some(event) => self.handle_event(&event)?,
                None => {
                    // Nothing to do until Discord says something or a command is queued.
                    let read = self.pipe()?.file.read_event();
                    wait_any(&[read, self.shared.command.0], u32::MAX);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::windows::io::FromRawHandle;
    use std::time::Instant;

    use windows::core::HSTRING;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_TYPE_BYTE};

    fn read_frame(pipe: &mut File) -> Option<(u32, Value)> {
        let mut header = [0u8; 8];
        pipe.read_exact(&mut header).ok()?;
        let mut body = vec![0u8; u32::from_le_bytes(header[4..].try_into().unwrap()) as usize];
        pipe.read_exact(&mut body).ok()?;
        Some((u32::from_le_bytes(header[..4].try_into().unwrap()), serde_json::from_slice(&body).ok()?))
    }

    fn write_frame(pipe: &mut File, payload: Value) {
        let data = payload.to_string();
        let frame = [&OP_FRAME.to_le_bytes()[..], &(data.len() as u32).to_le_bytes()[..], data.as_bytes()].concat();
        // In two parts, as a message can arrive.
        let (first, rest) = frame.split_at(frame.len() / 2);
        pipe.write_all(first).unwrap();
        pipe.write_all(rest).unwrap();
    }

    fn event(evt: &str, data: Value) -> Value {
        json!({"cmd": "DISPATCH", "evt": evt, "nonce": null, "data": data})
    }

    fn member(id: &str, name: &str, voice_state: Value) -> Value {
        json!({"nick": name, "mute": false, "user": {"id": id, "username": name.to_lowercase(), "avatar": null}, "voice_state": voice_state})
    }

    /// Plays the Discord app's part on `pipe`: answers each command as Discord
    /// does, with news in between. Every command it's sent is noted in `seen`.
    fn fake_discord(mut pipe: File, seen: Sender<String>) {
        let (op, hello) = read_frame(&mut pipe).unwrap();
        assert_eq!((op, &hello["client_id"]), (OP_HANDSHAKE, &json!("1234")));
        write_frame(&mut pipe, event("READY", json!({"v": 1})));
        let mut unsubscribed = 0;
        while let Some((_, msg)) = read_frame(&mut pipe) {
            let (cmd, evt, args) = (msg["cmd"].as_str().unwrap(), msg["evt"].as_str().unwrap_or(""), &msg["args"]);
            let _ = seen.send(format!("{cmd} {evt} {args}"));
            let answer = |data: Value| json!({"cmd": cmd, "evt": null, "nonce": msg["nonce"], "data": data});
            match (cmd, evt) {
                ("AUTHENTICATE", _) => {
                    assert_eq!(args["access_token"], "token-1");
                    write_frame(&mut pipe, answer(json!({"user": {"id": "1"}})));
                }
                ("GET_VOICE_SETTINGS", _) => write_frame(&mut pipe, answer(json!({"mute": false, "deaf": true}))),
                ("GET_SELECTED_VOICE_CHANNEL", _) => write_frame(&mut pipe, answer(json!({"id": "c1"}))),
                ("GET_CHANNEL", _) if args["channel_id"] == "c1" => {
                    // News that gets in before the answer: a message, and a member of some other channel.
                    write_frame(&mut pipe, event("NOTIFICATION_CREATE", json!({"title": "Amy", "body": "on my way"})));
                    write_frame(&mut pipe, event("VOICE_STATE_UPDATE", member("99", "Stray", json!({}))));
                    let amy = json!({"user": {"id": "2", "username": "amy22", "global_name": "Amy", "avatar": "abc"}, "voice_state": {}});
                    let members = [member("1", "Zed", json!({"self_mute": true})), amy];
                    write_frame(
                        &mut pipe,
                        answer(json!({"id": "c1", "name": "General", "guild_id": "g1", "voice_states": members})),
                    );
                }
                ("GET_CHANNEL", _) => {
                    let members = [json!({"user": {"id": "7", "username": "sam"}})];
                    write_frame(
                        &mut pipe,
                        answer(json!({"id": "dm1", "name": "", "guild_id": null, "voice_states": members})),
                    );
                }
                ("GET_GUILD", _) => write_frame(&mut pipe, answer(json!({"id": "g1", "name": "Weekend Crew"}))),
                ("SUBSCRIBE", "SPEAKING_STOP") if args["channel_id"] == "c1" => {
                    write_frame(&mut pipe, answer(json!({"evt": evt})));
                    // The channel is being followed now: Amy talks, Zed deafens, Cy joins.
                    write_frame(&mut pipe, event("SPEAKING_START", json!({"user_id": "2"})));
                    write_frame(
                        &mut pipe,
                        event("VOICE_STATE_UPDATE", member("1", "Zed", json!({"self_mute": true, "self_deaf": true}))),
                    );
                    write_frame(&mut pipe, event("VOICE_STATE_CREATE", member("3", "Cy", json!({}))));
                }
                ("SET_VOICE_SETTINGS", _) if args["mute"] == true => {
                    write_frame(&mut pipe, answer(args.clone()));
                    write_frame(&mut pipe, event("VOICE_SETTINGS_UPDATE", json!({"mute": true, "deaf": false})));
                }
                ("SET_VOICE_SETTINGS", _) => {
                    write_frame(&mut pipe, answer(args.clone()));
                    write_frame(&mut pipe, event("VOICE_SETTINGS_UPDATE", json!({"mute": true, "deaf": true})));
                    // And a friend calls.
                    write_frame(&mut pipe, event("VOICE_CHANNEL_SELECT", json!({"channel_id": "dm1"})));
                }
                ("SELECT_VOICE_CHANNEL", _) => {
                    write_frame(&mut pipe, answer(Value::Null));
                    write_frame(&mut pipe, event("VOICE_STATE_DELETE", member("3", "Cy", json!({}))));
                    write_frame(&mut pipe, event("VOICE_CHANNEL_SELECT", json!({"channel_id": null})));
                }
                ("UNSUBSCRIBE", _) => {
                    unsubscribed += 1;
                    // Discord may refuse one. That mustn't matter.
                    let refusal = json!({"cmd": cmd, "evt": "ERROR", "nonce": msg["nonce"], "data": {"code": 4000, "message": "not subscribed"}});
                    write_frame(&mut pipe, if unsubscribed == 2 { refusal } else { answer(json!({"evt": evt})) });
                }
                _ => write_frame(&mut pipe, answer(json!({"evt": evt}))),
            }
        }
    }

    #[test]
    fn follows_a_voice_channel() {
        let dir = std::env::temp_dir().join(format!("knobhub-discord-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("discord.json"), r#"{"client_id": 1234, "client_secret": "s3cret"}"#).unwrap();
        let token = json!({"access_token": "token-1", "refresh_token": "r", "scope": SCOPES.join(" "), "expires_at": now() + 3600.0});
        std::fs::write(dir.join("discord_token.json"), token.to_string()).unwrap();

        // The stand-in for Discord listens on a pipe of its own, here number 3.
        let pipes = format!(r"\\.\pipe\knobhub-test-{}-", std::process::id());
        let name = HSTRING::from(format!("{pipes}3"));
        let pipe = unsafe { CreateNamedPipeW(&name, PIPE_ACCESS_DUPLEX, PIPE_TYPE_BYTE, 1, 65536, 65536, 0, None) };
        assert!(!pipe.is_invalid());
        let (pipe, (seen, commands)) = (pipe.0 as usize, mpsc::channel());
        std::thread::spawn(move || {
            // An error here means the client got in first, which is fine.
            let _ = unsafe { ConnectNamedPipe(HANDLE(pipe as _), None) };
            fake_discord(unsafe { File::from_raw_handle(pipe as _) }, seen);
        });

        let (notify, notifications) = mpsc::channel();
        let voice = DiscordVoice::start_on(&pipes, dir.clone(), notify, Arc::new(Event::new().unwrap())).unwrap();
        let wait_for = |what: &str, ready: &dyn Fn(&Snapshot) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let snapshot = voice.snapshot();
                if ready(&snapshot) {
                    return snapshot;
                }
                assert!(Instant::now() < deadline, "never saw {what}: {snapshot:?}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        // Already in a channel at the start, with news arriving while it's looked up.
        let state = wait_for("three members", &|s| s.channel.as_ref().is_some_and(|c| c.users.len() >= 3));
        assert_eq!((state.status, state.self_mute, state.self_deaf), ("ok", false, true));
        let channel = state.channel.unwrap();
        assert_eq!((channel.name.as_str(), channel.guild.as_str()), ("General", "Weekend Crew"));
        let amy = User {
            id: "2".into(),
            avatar: Some("abc".into()),
            name: "Amy".into(),
            muted: false,
            deaf: false,
            speaking: true,
        };
        let cy = User { id: "3".into(), avatar: None, name: "Cy".into(), muted: false, deaf: false, speaking: false };
        let zed = User { id: "1".into(), avatar: None, name: "Zed".into(), muted: true, deaf: true, speaking: false };
        assert_eq!(channel.users, [amy, cy, zed]); // by name, and nobody from another channel
        assert_eq!(
            notifications.recv_timeout(Duration::from_secs(5)).unwrap(),
            ("Amy".to_string(), "on my way".to_string())
        );

        // Mute from the knob.
        voice.set_mute(true);
        let state = wait_for("the mute", &|s| s.self_mute);
        assert!(!state.self_deaf);

        // Leave from the knob.
        voice.leave();
        wait_for("leaving", &|s| s.channel.is_none());

        // Deafen from the knob, and then a friend calls.
        voice.set_deaf(true);
        let state = wait_for("the call", &|s| s.channel.as_ref().is_some_and(|c| c.users.len() == 1));
        let channel = state.channel.unwrap();
        assert_eq!(
            (channel.name.as_str(), channel.guild.as_str(), channel.users[0].name.as_str()),
            ("Voice", "Direct call", "sam")
        );
        assert!(state.self_deaf);

        // What Discord was asked, in order.
        let follow =
            |verb: &str, channel: &str| VOICE_EVENTS.map(|evt| format!(r#"{verb} {evt} {{"channel_id":"{channel}"}}"#));
        let mut expected: Vec<String> = [
            r#"AUTHENTICATE  {"access_token":"token-1"}"#,
            "SUBSCRIBE VOICE_CHANNEL_SELECT {}",
            "SUBSCRIBE VOICE_SETTINGS_UPDATE {}",
            "GET_VOICE_SETTINGS  {}",
            "SUBSCRIBE NOTIFICATION_CREATE {}",
            "GET_SELECTED_VOICE_CHANNEL  {}",
            r#"GET_CHANNEL  {"channel_id":"c1"}"#,
            r#"GET_GUILD  {"guild_id":"g1"}"#,
        ]
        .map(String::from)
        .to_vec();
        expected.extend(follow("SUBSCRIBE", "c1"));
        expected.push(r#"SET_VOICE_SETTINGS  {"mute":true}"#.into());
        expected.push(r#"SELECT_VOICE_CHANNEL  {"channel_id":null,"force":true}"#.into());
        expected.extend(follow("UNSUBSCRIBE", "c1"));
        expected.push(r#"SET_VOICE_SETTINGS  {"deaf":true}"#.into());
        expected.push(r#"GET_CHANNEL  {"channel_id":"dm1"}"#.into());
        expected.extend(follow("SUBSCRIBE", "dm1"));
        let mut asked = Vec::new();
        while asked.len() < expected.len() {
            asked.push(commands.recv_timeout(Duration::from_secs(5)).expect("Discord was asked less than expected"));
        }
        assert_eq!(asked, expected);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_members() {
        let state = json!({
            "nick": "", "mute": false,
            "user": {"id": "42", "username": "birdie", "global_name": "Birdie", "avatar": "abc"},
            "voice_state": {"mute": false, "self_mute": true, "deaf": false, "self_deaf": false},
        });
        let user = user_from(&state, true).unwrap();
        assert_eq!((user.id.as_str(), user.name.as_str(), user.avatar.as_deref()), ("42", "Birdie", Some("abc")));
        assert_eq!((user.muted, user.deaf, user.speaking), (true, false, true));

        let nick = json!({"nick": "Bird", "user": {"id": "42", "username": "birdie", "avatar": null}, "voice_state": {"deaf": true}});
        let user = user_from(&nick, false).unwrap();
        assert_eq!((user.name.as_str(), user.avatar, user.deaf), ("Bird", None, true));
        assert!(user_from(&json!({"user": {}}), false).is_none());
    }

    #[test]
    fn checks_token_scopes() {
        assert!(has_scopes(&json!({"scope": "rpc.voice.write rpc rpc.notifications.read rpc.voice.read identify"})));
        assert!(!has_scopes(&json!({"scope": "rpc rpc.voice.read"})));
        assert!(!has_scopes(&json!({})));
    }

    #[test]
    fn reads_config_values() {
        assert_eq!(text(&json!("123")), "123");
        assert_eq!(text(&json!(123)), "123");
        assert_eq!(text(&Value::Null), "");
    }
}
