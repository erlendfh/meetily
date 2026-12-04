//! Echo-cancelled playback file (`audio.mp4`) for saved meetings.
//!
//! On speakers the mic hears the remote voice, so a mix of the raw mic and the call audio plays
//! that voice twice. Live recordings with echo cancellation already mix the cleaned mic;
//! retranscription with the setting on rebuilds older meetings' `audio.mp4` here from the raw
//! `mic.mp4` and `system.mp4`, which are never modified.
//!
//! `metadata.json` key [`PLAYBACK_FLAG`] = `true` means `audio.mp4` already mixes a cleaned mic.
//! It is separate from `echo_cancellation`, which describes the transcript and follows the
//! setting on every retranscription. Turning the setting off never reverts playback.

use std::path::Path;

use anyhow::{anyhow, Result};

use super::offline::cancel_echo_samples;
use crate::audio::audio_processing::audio_to_mono;
use crate::audio::decoder::decode_audio_file;
use crate::audio::pipeline::{ProfessionalAudioMixer, MIX_WINDOW_MS};

pub const PLAYBACK_FLAG: &str = "playback_echo_cancelled";

/// Whether `audio.mp4` already mixes an echo-cancelled mic. Missing, unreadable or non-bool
/// means `false` (raw mix).
pub fn playback_echo_cancelled(folder: &Path) -> bool {
    std::fs::read_to_string(folder.join("metadata.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|value| value.get(PLAYBACK_FLAG).and_then(|flag| flag.as_bool()))
        .unwrap_or(false)
}

/// Rebuild only with the setting on, both source tracks and an `audio.mp4` present, and
/// playback not already cleaned. Older single-file meetings have no tracks to rebuild from.
pub fn playback_rebuild_needed(folder: &Path, echo_cancellation_on: bool) -> bool {
    echo_cancellation_on
        && ["mic.mp4", "system.mp4", "audio.mp4"].iter().all(|name| folder.join(name).is_file())
        && !playback_echo_cancelled(folder)
}

/// The live playback mix with the mic echo-cancelled: same canceller, same mixer, same window
/// length (the mixer ducks per window). Output length is the longer track, as live.
pub fn mix_cleaned_playback(mic: &[f32], system: &[f32], sample_rate: u32) -> Result<Vec<f32>> {
    let cleaned = cancel_echo_samples(mic, system, sample_rate)?;
    let window = ((sample_rate as f32 * MIX_WINDOW_MS / 1000.0) as usize).max(1);
    let mut mixer = ProfessionalAudioMixer::new(sample_rate);
    let total = cleaned.len().max(system.len());
    let mut mixed = Vec::with_capacity(total);
    let slice = |samples: &[f32], start: usize| -> Vec<f32> {
        samples.get(start..(start + window).min(samples.len())).unwrap_or(&[]).to_vec()
    };
    for start in (0..total).step_by(window) {
        mixed.extend(mixer.mix_window(&slice(&cleaned, start), &slice(system, start)));
    }
    Ok(mixed)
}

fn decode_mono(path: &Path) -> Result<(Vec<f32>, u32)> {
    let decoded = decode_audio_file(path)?;
    let samples = if decoded.channels > 1 {
        audio_to_mono(&decoded.samples, decoded.channels)
    } else {
        decoded.samples
    };
    Ok((samples, decoded.sample_rate))
}

/// Replaces `folder/audio.mp4` with an echo-cancelled mix of `mic.mp4` and `system.mp4` at their
/// native rate. Encodes to a temp file in the folder and renames it over `audio.mp4`, so a
/// failure leaves the old file in place. Does not touch metadata; the caller sets the flag.
pub fn rebuild_playback(folder: &Path) -> Result<()> {
    let (mic, mic_rate) = decode_mono(&folder.join("mic.mp4"))?;
    let (system, system_rate) = decode_mono(&folder.join("system.mp4"))?;
    if mic_rate != system_rate {
        return Err(anyhow!(
            "Cannot remove echo from playback: microphone ({mic_rate} Hz) and call audio ({system_rate} Hz) sample rates differ."
        ));
    }
    let mixed = mix_cleaned_playback(&mic, &system, mic_rate)?;
    let bytes: Vec<u8> = mixed.iter().flat_map(|sample| sample.to_le_bytes()).collect();
    let temp = folder.join(".audio.echo-cancelled.tmp.mp4");
    let _ = std::fs::remove_file(&temp);
    if let Err(error) = crate::audio::encode::encode_single_audio(&bytes, mic_rate, 1, &temp) {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    std::fs::rename(&temp, folder.join("audio.mp4"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_flag(folder: &Path, json: &str) {
        std::fs::write(folder.join("metadata.json"), json).unwrap();
    }

    #[test]
    fn rebuild_needed_only_when_on_tracks_present_and_not_done() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["mic.mp4", "system.mp4", "audio.mp4"] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        assert!(playback_rebuild_needed(dir.path(), true), "missing metadata means raw playback");
        assert!(!playback_rebuild_needed(dir.path(), false), "setting off never rebuilds");
        write_flag(dir.path(), r#"{"echo_cancellation": true}"#);
        assert!(playback_rebuild_needed(dir.path(), true), "transcript flag says nothing about playback");
        write_flag(dir.path(), r#"{"playback_echo_cancelled": false}"#);
        assert!(playback_rebuild_needed(dir.path(), true));
        write_flag(dir.path(), r#"{"playback_echo_cancelled": true}"#);
        assert!(!playback_rebuild_needed(dir.path(), true), "already cleaned");
        write_flag(dir.path(), "{}");
        std::fs::remove_file(dir.path().join("system.mp4")).unwrap();
        assert!(!playback_rebuild_needed(dir.path(), true), "no call audio to cancel against");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn cleaned_playback_mix_has_less_echo_than_raw_mix() {
        const RATE: usize = 48_000;
        let mut state = 9876u64;
        // Remote speech in bursts; the mic hears it 20 ms later at half level.
        let system: Vec<f32> = (0..RATE * 8)
            .map(|i| {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let noise = ((state >> 33) as f32 / (1u64 << 31) as f32) * 2.0 - 1.0;
                if (i * 4 / RATE) % 2 == 0 { noise * 0.4 } else { 0.0 }
            })
            .collect();
        let delay = RATE / 50;
        let mic: Vec<f32> = (0..system.len())
            .map(|i| if i >= delay { system[i - delay] * 0.5 } else { 0.0 })
            .collect();

        let cleaned_mix = mix_cleaned_playback(&mic, &system, RATE as u32).unwrap();
        let window = RATE / 20;
        let mut mixer = ProfessionalAudioMixer::new(RATE as u32);
        let raw_mix: Vec<f32> = mic
            .chunks(window)
            .zip(system.chunks(window))
            .flat_map(|(m, s)| mixer.mix_window(m, s))
            .collect();
        assert_eq!(cleaned_mix.len(), raw_mix.len());

        // The mic's share of the mix is what the canceller removes. Subtract the system share
        // with the gain the mixer used in each window (0.65 when the mic window is quiet).
        let mic_share = |mix: &[f32], gain_mic: &[f32]| -> f64 {
            let mut energy = 0.0;
            for (start, chunk) in (RATE * 4..mix.len()).step_by(window).map(|s| (s, &mix[s..(s + window).min(mix.len())])) {
                let m = &gain_mic[start..start + chunk.len()];
                let rms = (m.iter().map(|x| x * x).sum::<f32>() / m.len() as f32).sqrt();
                let gain = if rms > 0.012 { 0.50 } else { 0.65 };
                for (i, v) in chunk.iter().enumerate() {
                    energy += ((v - system[start + i] * gain) as f64).powi(2);
                }
            }
            energy
        };
        let cleaned = cancel_echo_samples(&mic, &system, RATE as u32).unwrap();
        let reduction_db = 10.0 * (mic_share(&raw_mix, &mic) / mic_share(&cleaned_mix, &cleaned).max(1e-12)).log10();
        assert!(reduction_db >= 10.0, "playback echo reduced only {reduction_db:.1} dB");
    }

    /// Real-recording check of decode → cancel → mix → AAC encode. Copies `mic.mp4`,
    /// `system.mp4` and `audio.mp4` from MEETING_DIR into a temp folder (the meeting itself is
    /// never written) and, if PLAYBACK_OUT is set, copies the rebuilt file there for listening.
    /// Run: MEETING_DIR=... PLAYBACK_OUT=/path/out.mp4 cargo test -p meetily --lib \
    ///      rebuild_playback_on_meeting_copy -- --ignored --nocapture
    #[test]
    #[ignore]
    fn rebuild_playback_on_meeting_copy() {
        let source = std::path::PathBuf::from(std::env::var("MEETING_DIR").expect("MEETING_DIR"));
        let dir = tempfile::tempdir().unwrap();
        for name in ["mic.mp4", "system.mp4", "audio.mp4"] {
            std::fs::copy(source.join(name), dir.path().join(name)).unwrap();
        }
        let before = decode_mono(&dir.path().join("audio.mp4")).unwrap();
        rebuild_playback(dir.path()).unwrap();
        let after = decode_mono(&dir.path().join("audio.mp4")).unwrap();
        let seconds = |(s, r): &(Vec<f32>, u32)| s.len() as f64 / *r as f64;
        println!("before {:.2}s @ {} Hz, after {:.2}s @ {} Hz", seconds(&before), before.1, seconds(&after), after.1);
        assert_eq!(after.1, before.1);
        assert!((seconds(&after) - seconds(&before)).abs() < 0.2, "duration changed");
        assert!(!dir.path().join(".audio.echo-cancelled.tmp.mp4").exists());
        if let Ok(out) = std::env::var("PLAYBACK_OUT") {
            std::fs::copy(dir.path().join("audio.mp4"), out).unwrap();
        }
    }
}
