//! Offline echo cancellation for saved meetings.
//!
//! Recordings made with echo cancellation on store the *raw* mic track next to the system track
//! (the live path only feeds the transcriber), so speaker identification and voice learning
//! rebuild the cleaned mic here from the two saved files.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};

use super::EchoCanceller;
use crate::diarization::dsp::read_wav;

/// Whether the meeting was recorded with echo cancellation. The recorded flag decides, not the
/// current setting. Any read/parse error or a missing key means `false`. Parsed as plain JSON so
/// this does not depend on the metadata struct.
pub fn meeting_echo_cancellation(folder: &Path) -> bool {
    std::fs::read_to_string(folder.join("metadata.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|value| value.get("echo_cancellation").and_then(|flag| flag.as_bool()))
        .unwrap_or(false)
}

/// Cancels `system` from `mic`. The shorter input is zero-padded to the longer length (both
/// tracks start together, so a short tail is silence); the output is truncated to `mic.len()`.
/// A canceller construction failure is returned, never replaced by the raw mic.
pub fn cancel_echo_samples(mic: &[f32], system: &[f32], sample_rate: u32) -> Result<Vec<f32>> {
    let mut canceller = EchoCanceller::new(sample_rate)?;
    // Equal lengths are the normal case; only copy when one side needs padding.
    let mut cleaned = if mic.len() == system.len() {
        canceller.process(mic, system)
    } else {
        let len = mic.len().max(system.len());
        let mut mic_padded = mic.to_vec();
        mic_padded.resize(len, 0.0);
        let mut system_padded = system.to_vec();
        system_padded.resize(len, 0.0);
        canceller.process(&mic_padded, &system_padded)
    };
    cleaned.truncate(mic.len());
    Ok(cleaned)
}

/// Writes the echo-cancelled mic as a 16-bit mono WAV in the temp dir and returns its path.
/// The caller owns the file and must delete it on every exit path.
pub fn write_cleaned_mic_wav(mic_wav: &Path, system_wav: &Path) -> Result<PathBuf> {
    let (mic, mic_rate) = read_wav(mic_wav)?;
    let (system, system_rate) = read_wav(system_wav)?;
    if mic_rate != system_rate {
        return Err(anyhow!(
            "Cannot remove echo: microphone ({mic_rate} Hz) and call audio ({system_rate} Hz) sample rates differ."
        ));
    }
    let cleaned = cancel_echo_samples(&mic, &system, mic_rate)?;

    static TEMP_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let out = std::env::temp_dir().join(format!(
        "meetily-diarize-aec-{}-{}-{}.wav",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0),
        TEMP_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    if let Err(error) = write_pcm16_mono(&out, &cleaned, mic_rate) {
        let _ = std::fs::remove_file(&out);
        return Err(error);
    }
    Ok(out)
}

/// Picks the mic file for post-call analysis (Identify speakers, Learn voice). Inputs are WAVs.
/// Returns the raw mic when the meeting was not recorded with echo cancellation; otherwise a
/// cleaned temp WAV, flagged `true` so the caller deletes it on every exit path.
pub fn mic_for_post_call(folder: &Path, mic_wav: &Path, system_wav: Option<&Path>) -> Result<(PathBuf, bool)> {
    if !meeting_echo_cancellation(folder) {
        return Ok((mic_wav.to_path_buf(), false));
    }
    match system_wav {
        Some(system) => Ok((write_cleaned_mic_wav(mic_wav, system)?, true)),
        None => Err(anyhow!(
            "This meeting's microphone audio needs the call audio to remove echo, but system.mp4 is missing."
        )),
    }
}

pub(crate) fn write_pcm16_mono(path: &Path, samples: &[f32], sample_rate: u32) -> Result<()> {
    let data_len = (samples.len() * 2) as u32;
    let mut bytes = Vec::with_capacity(44 + samples.len() * 2);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
    bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    for &sample in samples {
        let value = (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    std::fs::write(path, bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_missing_or_unreadable_is_false() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!meeting_echo_cancellation(dir.path()));
        let meta = dir.path().join("metadata.json");
        std::fs::write(&meta, "{}").unwrap();
        assert!(!meeting_echo_cancellation(dir.path()));
        std::fs::write(&meta, "not json").unwrap();
        assert!(!meeting_echo_cancellation(dir.path()));
        std::fs::write(&meta, r#"{"echo_cancellation": true}"#).unwrap();
        assert!(meeting_echo_cancellation(dir.path()));
    }

    fn post_call_inputs(dir: &Path) -> (PathBuf, PathBuf) {
        let mic = dir.join("mic.wav");
        let system = dir.join("system.wav");
        write_pcm16_mono(&mic, &vec![0.1; 16_000], 16_000).unwrap();
        write_pcm16_mono(&system, &vec![0.2; 16_000], 16_000).unwrap();
        (mic, system)
    }

    fn file_count(dir: &Path) -> usize {
        std::fs::read_dir(dir).unwrap().count()
    }

    #[test]
    fn post_call_mic_is_raw_when_flag_off() {
        let dir = tempfile::tempdir().unwrap();
        let (mic, system) = post_call_inputs(dir.path());
        let before = file_count(dir.path());
        let (path, temp) = mic_for_post_call(dir.path(), &mic, Some(&system)).unwrap();
        assert_eq!(path, mic);
        assert!(!temp);
        assert_eq!(file_count(dir.path()), before);
    }

    #[test]
    fn post_call_mic_is_raw_for_flag_false() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("metadata.json"), r#"{"echo_cancellation": false}"#).unwrap();
        let (mic, system) = post_call_inputs(dir.path());
        let before = file_count(dir.path());
        let (path, temp) = mic_for_post_call(dir.path(), &mic, Some(&system)).unwrap();
        assert_eq!(path, mic);
        assert!(!temp);
        assert_eq!(file_count(dir.path()), before);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn post_call_mic_is_cleaned_when_flag_on() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("metadata.json"), r#"{"echo_cancellation": true}"#).unwrap();
        let (mic, system) = post_call_inputs(dir.path());
        let mic_bytes = std::fs::read(&mic).unwrap();
        let (path, temp) = mic_for_post_call(dir.path(), &mic, Some(&system)).unwrap();
        let exists = path.is_file();
        let (cleaned, _) = read_wav(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_ne!(path, mic);
        assert!(temp);
        assert!(exists);
        assert_eq!(cleaned.len(), 16_000);
        assert_eq!(std::fs::read(&mic).unwrap(), mic_bytes);
    }

    #[test]
    fn post_call_mic_errors_without_system_track() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("metadata.json"), r#"{"echo_cancellation": true}"#).unwrap();
        let (mic, _) = post_call_inputs(dir.path());
        let error = mic_for_post_call(dir.path(), &mic, None).unwrap_err();
        assert_eq!(
            error.to_string(),
            "This meeting's microphone audio needs the call audio to remove echo, but system.mp4 is missing."
        );
    }

    #[test]
    fn mismatched_rates_error() {
        let dir = tempfile::tempdir().unwrap();
        let mic = dir.path().join("mic.wav");
        let system = dir.path().join("system.wav");
        write_pcm16_mono(&mic, &vec![0.1; 1600], 16_000).unwrap();
        write_pcm16_mono(&system, &vec![0.1; 4800], 48_000).unwrap();
        assert!(write_cleaned_mic_wav(&mic, &system).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn cleaned_wav_round_trips() {
        const RATE: usize = 16_000;
        let mut state = 12345u64;
        let system: Vec<f32> = (0..RATE * 8)
            .map(|i| {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let noise = ((state >> 33) as f32 / (1u64 << 31) as f32) * 2.0 - 1.0;
                if (i * 4 / RATE) % 2 == 0 { noise * 0.5 } else { 0.0 }
            })
            .collect();
        let delay = RATE / 50; // 20 ms acoustic path
        let mic: Vec<f32> = (0..system.len())
            .map(|i| if i >= delay { system[i - delay] } else { 0.0 })
            .collect();

        let dir = tempfile::tempdir().unwrap();
        let mic_path = dir.path().join("mic.wav");
        let system_path = dir.path().join("system.wav");
        write_pcm16_mono(&mic_path, &mic, RATE as u32).unwrap();
        write_pcm16_mono(&system_path, &system, RATE as u32).unwrap();
        let mic_bytes = std::fs::read(&mic_path).unwrap();
        let system_bytes = std::fs::read(&system_path).unwrap();

        let cleaned_path = write_cleaned_mic_wav(&mic_path, &system_path).unwrap();
        let (cleaned, rate) = read_wav(&cleaned_path).unwrap();
        let _ = std::fs::remove_file(&cleaned_path);
        let (input, _) = read_wav(&mic_path).unwrap();

        assert_eq!(rate, RATE as u32);
        assert_eq!(cleaned.len(), input.len());
        let half = input.len() / 2;
        let energy = |s: &[f32]| s.iter().map(|x| (*x as f64).powi(2)).sum::<f64>();
        let reduction_db = 10.0 * (energy(&input[half..]) / energy(&cleaned[half..]).max(1e-12)).log10();
        assert!(reduction_db >= 10.0, "echo reduced only {reduction_db:.1} dB");
        assert_eq!(std::fs::read(&mic_path).unwrap(), mic_bytes);
        assert_eq!(std::fs::read(&system_path).unwrap(), system_bytes);
    }
}
