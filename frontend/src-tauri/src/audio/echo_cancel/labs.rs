//! Opt-in switch for microphone echo cancellation (macOS only for now).
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

static ENABLED: OnceLock<AtomicBool> = OnceLock::new();

fn path() -> std::path::PathBuf {
    crate::paths::install_data_root().join("echo_cancellation_enabled.txt")
}

fn flag() -> &'static AtomicBool {
    ENABLED.get_or_init(|| {
        let saved = std::fs::read_to_string(path()).map(|value| value.trim() == "true").unwrap_or(false);
        AtomicBool::new(saved)
    })
}

/// Read when a recording or retranscription starts; changing it never affects one in progress.
pub fn enabled() -> bool { cfg!(target_os = "macos") && flag().load(Ordering::Relaxed) }

fn save(value: bool) -> Result<(), String> {
    let file = path();
    if let Some(parent) = file.parent() { std::fs::create_dir_all(parent).map_err(|error| error.to_string())?; }
    std::fs::write(file, if value { "true" } else { "false" }).map_err(|error| error.to_string())?;
    flag().store(value, Ordering::Relaxed);
    Ok(())
}

#[tauri::command]
pub fn get_echo_cancellation_enabled() -> bool { enabled() }

#[tauri::command]
pub fn set_echo_cancellation_enabled(value: bool) -> Result<(), String> {
    if value && !cfg!(target_os = "macos") { return Err("Echo cancellation is macOS-only for now".into()); }
    save(value)
}

/// Test-only: sets the cached value without touching the settings file.
#[cfg(test)]
pub(crate) fn set_for_test(value: bool) { flag().store(value, Ordering::Relaxed); }
