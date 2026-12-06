//! Where the agent keeps its files.
use std::path::{Path, PathBuf};

/// The agent's folder. `discord.json`, the Discord token, the log and the
/// screenshots all live here. It's the folder the program is in, or the
/// project folder when the program runs from cargo's `target` folder.
pub fn data_dir() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    let dir = exe.parent().unwrap_or(Path::new("."));
    // <project>/target/release/knobhub-agent.exe
    match dir.parent().filter(|parent| parent.file_name().is_some_and(|name| name == "target")) {
        Some(target) => target.parent().unwrap_or(dir).to_path_buf(),
        None => dir.to_path_buf(),
    }
}
