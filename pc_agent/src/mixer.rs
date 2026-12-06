//! The volume mixer: the master volume, and each app playing through the default output.
use std::collections::hash_map::{Entry as Slot, HashMap};
use std::ffi::c_void;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows::core::{w, Interface, Result, HSTRING, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, STILL_ACTIVE};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eMultimedia, eRender, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, ISimpleAudioVolume,
    MMDeviceEnumerator,
};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

const MAX_NAME: usize = 24; // longer file descriptions don't fit the knob's screen

/// One line of the mixer: `id` is "master" or the app's program name.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: String,
    pub name: String,
    pub volume: i64,
    pub muted: bool,
}

/// A program with an audio session. Its handle stays open while it runs, so
/// that its name is looked up once and not on every reading.
struct Process {
    handle: HANDLE,
    exe: String,
    path: String,
}

impl Process {
    fn open(pid: u32) -> Option<Process> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let mut process = Process { handle, exe: String::new(), path: String::new() };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        unsafe { QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.ok()?;
        process.path = String::from_utf16_lossy(&buf[..len as usize]);
        process.exe = Path::new(&process.path).file_name()?.to_string_lossy().to_lowercase();
        process.running().then_some(process)
    }

    fn running(&self) -> bool {
        let mut code = 0;
        unsafe { GetExitCodeProcess(self.handle, &mut code) }.is_ok() && code == STILL_ACTIVE.0 as u32
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

pub struct Mixer {
    devices: IMMDeviceEnumerator,
    processes: HashMap<u32, Process>,
    names: HashMap<String, String>,
}

impl Mixer {
    /// Must be created on the thread that uses it.
    pub fn new() -> Result<Mixer> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            let devices = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            Ok(Mixer { devices, processes: HashMap::new(), names: HashMap::new() })
        }
    }

    fn master(&self) -> Result<IAudioEndpointVolume> {
        unsafe { self.devices.GetDefaultAudioEndpoint(eRender, eMultimedia)?.Activate(CLSCTX_ALL, None) }
    }

    /// The default output's audio sessions that belong to a running program,
    /// each with the program's process id and name, in Windows' order.
    fn sessions(&mut self) -> Result<Vec<(u32, String, ISimpleAudioVolume)>> {
        let mut out = Vec::new();
        unsafe {
            let manager: IAudioSessionManager2 =
                self.devices.GetDefaultAudioEndpoint(eRender, eMultimedia)?.Activate(CLSCTX_ALL, None)?;
            let sessions = manager.GetSessionEnumerator()?;
            for i in 0..sessions.GetCount()? {
                let Ok(session) = sessions.GetSession(i) else { continue };
                // Process 0 is the system sounds session.
                let Some(pid) =
                    session.cast::<IAudioSessionControl2>().and_then(|s| s.GetProcessId()).ok().filter(|p| *p != 0)
                else {
                    continue;
                };
                if self.processes.get(&pid).is_some_and(|process| !process.running()) {
                    self.processes.remove(&pid);
                }
                let exe = match self.processes.entry(pid) {
                    Slot::Occupied(known) => known.get().exe.clone(),
                    Slot::Vacant(new) => match Process::open(pid) {
                        Some(process) => new.insert(process).exe.clone(),
                        None => continue,
                    },
                };
                if let Ok(volume) = session.cast::<ISimpleAudioVolume>() {
                    out.push((pid, exe, volume));
                }
            }
        }
        self.processes.retain(|pid, _| out.iter().any(|(session_pid, ..)| session_pid == pid));
        Ok(out)
    }

    /// The name to show for a program: its file description, such as
    /// "Spotify" or "Google Chrome", or failing that its file name.
    fn friendly_name(&mut self, exe: &str, pid: u32) -> String {
        if let Some(name) = self.names.get(exe) {
            return name.clone();
        }
        let name = self
            .processes
            .get(&pid)
            .and_then(|process| file_description(&process.path))
            .filter(|description| !description.is_empty() && description.chars().count() <= MAX_NAME)
            .unwrap_or_else(|| title_case(Path::new(exe).file_stem().and_then(|stem| stem.to_str()).unwrap_or(exe)));
        self.names.insert(exe.to_string(), name.clone());
        name
    }

    /// The mixer as the knob shows it: master first, then the apps by name.
    pub fn snapshot(&mut self) -> Result<Vec<Entry>> {
        let master = self.master()?;
        let (volume, muted) = unsafe { (master.GetMasterVolumeLevelScalar()?, master.GetMute()?.as_bool()) };
        let mut entries = vec![Entry { id: "master".into(), name: "Master".into(), volume: percent(volume), muted }];
        let mut apps: Vec<Entry> = Vec::new();
        for (pid, exe, session) in self.sessions()? {
            // A program can have several sessions. The first speaks for all of them.
            if apps.iter().any(|app| app.id == exe) {
                continue;
            }
            let (Ok(volume), Ok(muted)) = (unsafe { session.GetMasterVolume() }, unsafe { session.GetMute() }) else {
                continue;
            };
            let name = self.friendly_name(&exe, pid);
            apps.push(Entry { id: exe, name, volume: percent(volume), muted: muted.as_bool() });
        }
        apps.sort_by_key(|app| app.name.to_lowercase());
        entries.extend(apps);
        Ok(entries)
    }

    pub fn set_volume(&mut self, id: &str, percent: f64) -> Result<()> {
        let level = (percent.clamp(0.0, 100.0) / 100.0) as f32;
        if id == "master" {
            return unsafe { self.master()?.SetMasterVolumeLevelScalar(level, null()) };
        }
        for (_, exe, session) in self.sessions()? {
            if exe == id {
                unsafe { session.SetMasterVolume(level, null())? };
            }
        }
        Ok(())
    }

    pub fn set_mute(&mut self, id: &str, muted: bool) -> Result<()> {
        if id == "master" {
            return unsafe { self.master()?.SetMute(muted, null()) };
        }
        for (_, exe, session) in self.sessions()? {
            if exe == id {
                unsafe { session.SetMute(muted, null())? };
            }
        }
        Ok(())
    }
}

/// A volume level (0..1) as a whole percentage.
fn percent(level: f32) -> i64 {
    (level as f64 * 100.0).round_ties_even() as i64
}

/// "steamwebhelper" -> "Steamwebhelper", "vlc-player" -> "Vlc-Player".
fn title_case(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_word = false;
    for c in text.chars() {
        if c.is_alphabetic() {
            out.extend(if in_word { c.to_lowercase().collect::<Vec<_>>() } else { c.to_uppercase().collect() });
        } else {
            out.push(c);
        }
        in_word = c.is_alphabetic();
    }
    out
}

/// The "File description" from a program's version information.
fn file_description(path: &str) -> Option<String> {
    let path = HSTRING::from(path);
    unsafe {
        let size = GetFileVersionInfoSizeW(&path, None);
        if size == 0 {
            return None;
        }
        // u16s, so that the text inside is aligned.
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        GetFileVersionInfoW(&path, None, size, buf.as_mut_ptr() as *mut c_void).ok()?;
        let info = buf.as_ptr() as *const c_void;

        // The description is stored per language. Take the first one listed.
        let (mut value, mut len) = (null_mut::<c_void>(), 0u32);
        if !VerQueryValueW(info, w!(r"\VarFileInfo\Translation"), &mut value, &mut len).as_bool() || len < 4 {
            return None;
        }
        let (language, code_page) = (*(value as *const u16), *(value as *const u16).add(1));
        let key = HSTRING::from(format!(r"\StringFileInfo\{language:04X}{code_page:04X}\FileDescription"));
        if !VerQueryValueW(info, &key, &mut value, &mut len).as_bool() {
            return None;
        }
        // The text is somewhere inside `buf`.
        let start = (value as usize).checked_sub(info as usize)? / 2;
        Some(until_nul(buf.get(start..)?, len as usize))
    }
}

/// The text at the start of `units`: up to the first NUL, and no more than
/// `max` units. Some programs (Spotify is one) give their description's
/// length in bytes, which reaches into whatever comes after it.
fn until_nul(units: &[u16], max: usize) -> String {
    let units = &units[..max.min(units.len())];
    String::from_utf16_lossy(units.split(|unit| *unit == 0).next().unwrap_or(&[]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_like_the_knob_expects() {
        assert_eq!(percent(0.7), 70);
        assert_eq!(percent(0.0), 0);
        assert_eq!(percent(1.0), 100);
        assert_eq!(percent(0.505), 50); // as an f32 this is just under 50.5
    }

    #[test]
    fn title_cases_file_names() {
        assert_eq!(title_case("steamwebhelper"), "Steamwebhelper");
        assert_eq!(title_case("vlc-player"), "Vlc-Player");
        assert_eq!(title_case("my_app2go"), "My_App2Go");
    }

    #[test]
    fn reads_this_pc() {
        let mut mixer = Mixer::new().unwrap();
        let entries = mixer.snapshot().unwrap();
        assert_eq!(entries[0].id, "master");
        assert!((0..=100).contains(&entries[0].volume));
        // Setting each volume and mute to what it already is changes nothing
        // audible, but goes through everything a command from the knob does.
        for entry in &entries {
            mixer.set_volume(&entry.id, entry.volume as f64).unwrap();
            mixer.set_mute(&entry.id, entry.muted).unwrap();
        }
        let after = mixer.snapshot().unwrap();
        for entry in &entries {
            // An app may have stopped playing meanwhile. Those still there are unchanged.
            if let Some(same) = after.iter().find(|other| other.id == entry.id) {
                assert_eq!(same, entry);
            }
        }
        // A program that isn't playing anything is nothing to change, and no error.
        mixer.set_volume("no-such-program.exe", 50.0).unwrap();
    }

    #[test]
    fn stops_at_the_end_of_the_text() {
        let units: Vec<u16> = "Spotify\08\u{18}\u{1}FileV".encode_utf16().collect();
        assert_eq!(until_nul(&units, 16), "Spotify"); // a length given in bytes
        assert_eq!(until_nul(&units, 8), "Spotify");
        assert_eq!(until_nul(&units, 4), "Spot");
        assert_eq!(until_nul(&units[..7], 100), "Spotify");
        assert_eq!(until_nul(&[], 4), "");
    }

    #[test]
    fn reads_file_descriptions() {
        let system = std::env::var("SystemRoot").unwrap();
        assert_eq!(file_description(&format!(r"{system}\System32\notepad.exe")).as_deref(), Some("Notepad"));
        assert_eq!(file_description(r"C:\no\such\file.exe"), None);
    }
}
