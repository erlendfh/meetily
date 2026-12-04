//! Acoustic echo cancellation for the microphone track.
//!
//! `EchoCanceller` wraps WebRTC AEC3 (macOS only). The far-end reference is the system-audio
//! stream; the mic stream is the signal to clean. Both must be mono f32 at the same sample rate
//! and sample-aligned (the same wall-clock span), so AEC3 only has to estimate the acoustic path
//! delay itself.

pub mod labs;
pub mod offline;
pub mod playback;

/// Echo statistics from the last processed frame. `None` until AEC3 has converged enough to
/// report a value.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct EchoStats {
    pub erle_db: Option<f64>,
    pub delay_ms: Option<i32>,
}

#[cfg(target_os = "macos")]
pub struct EchoCanceller {
    processor: webrtc_audio_processing::Processor,
    /// Samples per 10 ms frame at the configured rate.
    frame_len: usize,
}

#[cfg(target_os = "macos")]
impl EchoCanceller {
    pub fn new(sample_rate: u32) -> anyhow::Result<Self> {
        use webrtc_audio_processing::{config::EchoCanceller as Aec, Config, Processor};
        if !matches!(sample_rate, 16_000 | 32_000 | 48_000) {
            anyhow::bail!("unsupported echo cancellation sample rate: {sample_rate}");
        }
        let processor = Processor::new(sample_rate)
            .map_err(|e| anyhow::anyhow!("failed to create AEC3 processor: {e:?}"))?;
        // Only AEC3. No fixed stream delay: AEC3 estimates the path delay itself.
        processor.set_config(Config {
            echo_canceller: Some(Aec::Full { stream_delay_ms: None }),
            ..Config::default()
        });
        let frame_len = processor.num_samples_per_frame();
        Ok(Self { processor, frame_len })
    }

    /// Cancels `far_end` from `mic`. Both are mono f32 and sample-aligned. Whole 10 ms frames are
    /// processed (render first, then capture); a trailing partial frame is copied through.
    /// Output length always equals `mic.len()`.
    pub fn process(&mut self, mic: &[f32], far_end: &[f32]) -> Vec<f32> {
        debug_assert_eq!(mic.len(), far_end.len());
        if mic.len() != far_end.len() {
            return mic.to_vec();
        }
        let mut out = mic.to_vec();
        for (m, f) in out
            .chunks_exact_mut(self.frame_len)
            .zip(far_end.chunks_exact(self.frame_len))
        {
            if self.processor.analyze_render_frame([f]).is_err() {
                continue;
            }
            // Processed in place; a failed frame is left as captured.
            let _ = self.processor.process_capture_frame([m]);
        }
        out
    }

    pub fn stats(&self) -> EchoStats {
        let s = self.processor.get_stats();
        EchoStats {
            erle_db: s.echo_return_loss_enhancement,
            delay_ms: s.delay_ms.map(|d| d as i32),
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub struct EchoCanceller;

#[cfg(not(target_os = "macos"))]
impl EchoCanceller {
    pub fn new(_sample_rate: u32) -> anyhow::Result<Self> {
        Err(anyhow::anyhow!("echo cancellation is macOS-only"))
    }
    pub fn process(&mut self, mic: &[f32], _far_end: &[f32]) -> Vec<f32> {
        mic.to_vec()
    }
    pub fn stats(&self) -> EchoStats {
        EchoStats::default()
    }
}

/// Builds the canceller for one recording, or `None` when the lab switch is off or there is no
/// system audio to use as the far-end reference. Construction failure (unsupported rate or
/// platform) degrades to no cancellation rather than failing the recording.
pub fn canceller_for_recording(system_enabled: bool, sample_rate: u32) -> Option<EchoCanceller> {
    if !labs::enabled() || !system_enabled {
        return None;
    }
    match EchoCanceller::new(sample_rate) {
        Ok(canceller) => Some(canceller),
        Err(error) => {
            log::warn!("Echo cancellation unavailable, recording without it: {}", error);
            None
        }
    }
}

// The canceller moves into a tokio-spawned pipeline, so it must stay `Send` on every platform.
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<EchoCanceller>();
};

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    const SR: usize = 48_000;
    const SECS: usize = 8;
    /// AEC3 attenuates rather than erases near-end speech during double talk. An earlier Python
    /// spike (livekit AEC3, AEC-Challenge clips) measured near-end retention of -5.6 to -13.4 dB;
    /// the ignored Rust test `aec_challenge_double_talk_clips` (best-lag projection) measured
    /// -2.5 to -6.9 dB.
    const MAX_DOUBLE_TALK_LOSS_DB: f64 = 15.0;

    struct Lcg(u64);
    impl Lcg {
        fn next_f32(&mut self) -> f32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 33) as f32 / (1u64 << 31) as f32) * 2.0 - 1.0
        }
    }

    /// Seeded noise gated by a 4 Hz on/off envelope to mimic speech bursts.
    fn shaped_noise(seed: u64) -> Vec<f32> {
        let mut rng = Lcg(seed);
        (0..SR * SECS)
            .map(|i| {
                let on = (i * 4 / SR) % 2 == 0;
                if on { rng.next_f32() * 0.5 } else { 0.0 }
            })
            .collect()
    }

    /// Speech-like voiced signal: AEC3's suppressor is tuned for speech, so double-talk is judged on
    /// harmonics (f0 glide, -6 dB/octave, up to 4 kHz) gated by a 50% duty raised-cosine envelope.
    fn voiced(f0_start: f32, f0_end: f32, env_hz: f32, env_phase_cycles: f32) -> Vec<f32> {
        let n = SR * SECS;
        let mut phase = 0.0f64;
        (0..n)
            .map(|i| {
                let t = i as f32 / SR as f32;
                let f0 = f0_start + (f0_end - f0_start) * t / SECS as f32;
                phase += 2.0 * std::f64::consts::PI * f0 as f64 / SR as f64;
                let mut v = 0.0f32;
                let mut h = 1;
                while f0 * h as f32 <= 4000.0 {
                    v += (h as f64 * phase).sin() as f32 / h as f32;
                    h += 1;
                }
                // 50% duty: raised-cosine edges over 10% of the period on each side.
                let c = (t * env_hz + env_phase_cycles).rem_euclid(1.0);
                let edge = 0.1;
                let env = if c < edge {
                    0.5 - 0.5 * (std::f32::consts::PI * c / edge).cos()
                } else if c < 0.5 {
                    1.0
                } else if c < 0.5 + edge {
                    0.5 + 0.5 * (std::f32::consts::PI * (c - 0.5) / edge).cos()
                } else {
                    0.0
                };
                v * env * 0.2
            })
            .collect()
    }

    /// `far` delayed 60 ms, filtered by a 20 ms exponentially decaying FIR (amplitude
    /// exp(-t/5ms), first tap 1.0), scaled by 0.5.
    fn echo_of(far: &[f32]) -> Vec<f32> {
        let delay = SR * 60 / 1000;
        let taps: Vec<f32> = (0..SR * 20 / 1000)
            .map(|k| (-(k as f32) / (SR as f32 * 0.005)).exp())
            .collect();
        (0..far.len())
            .map(|n| {
                let mut acc = 0.0f32;
                for (k, t) in taps.iter().enumerate() {
                    if n >= delay + k {
                        acc += t * far[n - delay - k];
                    }
                }
                acc * 0.5
            })
            .collect()
    }

    fn energy(x: &[f32], from_s: f32, to_s: f32) -> f64 {
        let s = &x[(from_s * SR as f32) as usize..(to_s * SR as f32) as usize];
        s.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / s.len() as f64
    }

    fn run(ec: &mut EchoCanceller, mic: &[f32], far: &[f32]) -> Vec<f32> {
        let win = SR / 20; // 50 ms
        let mut out = Vec::with_capacity(mic.len());
        for (m, f) in mic.chunks(win).zip(far.chunks(win)) {
            out.extend(ec.process(m, f));
        }
        out
    }

    #[test]
    fn cancels_delayed_filtered_echo() {
        let far = shaped_noise(1);
        let mic = echo_of(&far);
        let mut ec = EchoCanceller::new(SR as u32).unwrap();
        let out = run(&mut ec, &mic, &far);
        let db = 10.0 * (energy(&mic, 5.0, 8.0) / energy(&out, 5.0, 8.0)).log10();
        println!("echo reduction over last 3 s: {db:.1} dB; stats {:?}", ec.stats());
        assert!(db >= 20.0, "echo reduction {db:.1} dB");
    }

    #[test]
    fn keeps_local_speech_during_double_talk() {
        let far = voiced(110.0, 140.0, 4.0, 0.0);
        // 3 Hz envelope offset by a quarter period.
        let local: Vec<f32> = voiced(200.0, 240.0, 3.0, 0.25).iter().map(|v| v * 0.3 / 0.2).collect();
        let mut mic = echo_of(&far);
        for i in 5 * SR..8 * SR {
            mic[i] += local[i];
        }
        let mut ec = EchoCanceller::new(SR as u32).unwrap();
        let out = run(&mut ec, &mic, &far);
        let loss_db = 10.0 * (energy(&local, 5.0, 8.0) / energy(&out, 5.0, 8.0)).log10();
        println!("double-talk local loss: {loss_db:.1} dB");
        assert!(
            loss_db <= MAX_DOUBLE_TALK_LOSS_DB,
            "local speech lost {loss_db:.1} dB"
        );
    }

    #[test]
    fn zero_far_end_passes_local_through() {
        let far = vec![0.0f32; SR * SECS];
        let mic: Vec<f32> = shaped_noise(2).iter().map(|v| v * 0.3).collect();
        let mut ec = EchoCanceller::new(SR as u32).unwrap();
        let out = run(&mut ec, &mic, &far);
        let db = 10.0 * (energy(&out, 5.0, 8.0) / energy(&mic, 5.0, 8.0)).log10();
        println!("zero far-end level change: {db:.2} dB");
        assert!(db.abs() <= 3.0, "level changed by {db:.2} dB");
    }

    #[test]
    fn partial_tail_is_passed_through() {
        let mic: Vec<f32> = shaped_noise(3)[..1000].to_vec();
        let far: Vec<f32> = shaped_noise(4)[..1000].to_vec();
        let mut ec = EchoCanceller::new(SR as u32).unwrap();
        let out = ec.process(&mic, &far);
        assert_eq!(out.len(), 1000);
        assert_eq!(&out[960..], &mic[960..]);
    }

    #[test]
    fn rejects_unsupported_rate() {
        assert!(EchoCanceller::new(44_100).is_err());
    }

    /// Real-speech check on Microsoft AEC-Challenge synthetic double-talk clips. Not run by
    /// default: the clips are not committed (dataset licenses vary). Fetch these ids
    /// [25, 43, 45, 111, 112, 134, 154, 162] into one directory, then set `AEC_CHALLENGE_DIR`:
    ///   https://media.githubusercontent.com/media/microsoft/AEC-Challenge/main/datasets/synthetic/<dir>/<prefix>_fileid_<id>.wav
    ///   with <dir>/<prefix> = farend_speech/farend_speech, nearend_speech/nearend_speech,
    ///   nearend_mic_signal/nearend_mic, echo_signal/echo
    ///   https://raw.githubusercontent.com/microsoft/AEC-Challenge/main/datasets/synthetic/meta.csv
    /// Run: AEC_CHALLENGE_DIR=<dir> cargo test -p meetily --lib echo_cancel -- --ignored --nocapture
    #[test]
    #[ignore]
    fn aec_challenge_double_talk_clips() {
        use std::path::Path;
        const SR16: usize = 16_000;
        let dir = std::env::var("AEC_CHALLENGE_DIR")
            .expect("set AEC_CHALLENGE_DIR to the directory holding the AEC-Challenge clips");
        let dir = Path::new(&dir);
        let meta = std::fs::read_to_string(dir.join("meta.csv")).expect("meta.csv");
        let mut lines = meta.lines();
        let header: Vec<&str> = lines.next().unwrap().split(',').collect();
        let id_col = header.iter().position(|c| *c == "fileid").unwrap();
        let scale_col = header.iter().position(|c| *c == "nearend_scale").unwrap();
        let scale_of = |id: u32| -> f32 {
            lines
                .clone()
                .map(|l| l.split(',').collect::<Vec<_>>())
                .find(|c| c[id_col] == id.to_string())
                .map(|c| c[scale_col].parse().unwrap())
                .expect("fileid in meta.csv")
        };
        let read = |name: String| {
            let (x, sr) = crate::diarization::dsp::read_wav(&dir.join(name)).unwrap();
            assert_eq!(sr as usize, SR16);
            x
        };
        let db = |x: f64| 10.0 * x.log10();

        for id in [25u32, 43, 45, 111, 112, 134, 154, 162] {
            let mic = read(format!("nearend_mic_fileid_{id}.wav"));
            let far = read(format!("farend_speech_fileid_{id}.wav"));
            let echo = read(format!("echo_fileid_{id}.wav"));
            let scale = scale_of(id);
            let near: Vec<f32> = read(format!("nearend_speech_fileid_{id}.wav"))
                .iter()
                .map(|v| v * scale)
                .collect();
            let n = mic.len().min(far.len()).min(echo.len()).min(near.len());

            let mut ec = EchoCanceller::new(SR16 as u32).unwrap();
            let mut out = Vec::with_capacity(n);
            for (m, f) in mic[..n].chunks(SR16 / 100).zip(far[..n].chunks(SR16 / 100)) {
                out.extend(ec.process(m, f));
            }

            // 20 ms frames after the first 2 s (AEC3 convergence).
            let fl = SR16 / 50;
            let frames: Vec<usize> = (2 * SR16 / fl..n / fl).collect();
            let en = |x: &[f32], k: usize| -> f64 {
                x[k * fl..(k + 1) * fl].iter().map(|v| (*v as f64).powi(2)).sum::<f64>()
            };
            let near_max = frames.iter().map(|&k| en(&near, k)).fold(0.0, f64::max);
            let echo_max = frames.iter().map(|&k| en(&echo, k)).fold(0.0, f64::max);
            let echo_only: Vec<usize> = frames
                .iter()
                .copied()
                .filter(|&k| en(&near, k) < near_max * 1e-4 && en(&echo, k) > echo_max * 1e-4)
                .collect();
            let dt: Vec<usize> = frames
                .iter()
                .copied()
                .filter(|&k| en(&near, k) > near_max * 1e-2 && en(&echo, k) > echo_max * 1e-2)
                .collect();
            assert!(!echo_only.is_empty() && !dt.is_empty(), "clip {id}: no echo-only/double-talk frames");

            let erle = db(echo_only.iter().map(|&k| en(&echo, k)).sum::<f64>()
                / echo_only.iter().map(|&k| en(&out, k)).sum::<f64>());

            // Best retention over output lags 0..32 ms (AEC3 output may be delayed).
            let nn: f64 = dt.iter().map(|&k| en(&near, k)).sum();
            let mut best = f64::MIN;
            for lag in 0..(SR16 * 32 / 1000) {
                let mut dot = 0.0f64;
                for &k in &dt {
                    for i in k * fl..(k + 1) * fl {
                        if i + lag < n {
                            dot += out[i + lag] as f64 * near[i] as f64;
                        }
                    }
                }
                best = best.max(20.0 * (dot / nn).abs().log10());
            }
            println!(
                "fileid {id}: ERLE {erle:.1} dB ({} echo-only frames), near-end retention {best:.1} dB ({} double-talk frames)",
                echo_only.len(),
                dt.len()
            );
            assert!(erle >= 9.0, "clip {id}: ERLE {erle:.1} dB");
            assert!(best >= -15.0, "clip {id}: retention {best:.1} dB");
        }
    }
}

#[cfg(test)]
mod recording_tests {
    use super::*;

    #[test]
    fn no_canceller_without_system_audio() {
        let previous = labs::enabled();
        labs::set_for_test(true);
        let without_system = canceller_for_recording(false, 48_000).is_none();
        let unsupported_rate = canceller_for_recording(true, 44_100).is_none();
        labs::set_for_test(previous);
        assert!(without_system);
        assert!(unsupported_rate);
    }
}
