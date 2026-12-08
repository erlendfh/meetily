const WINDOW_SAMPLES: usize = 480; // 30 ms at Whisper's 16 kHz mono input rate.
const MIN_MEAN_SQUARE: f64 = 1e-7; // -70 dBFS RMS, well below ordinary quiet speech.

/// Reject digital near-silence that VAD can admit and Whisper can turn into invented words.
/// A short word keeps the entire turn: never average its energy over surrounding pauses.
/// This runs on decoder input, not a capture callback, and does not alter the samples.
pub(super) fn has_transcribable_energy(samples: &[f32]) -> bool {
    samples.chunks(WINDOW_SAMPLES).any(|window| {
        let power: f64 = window
            .iter()
            .map(|&sample| {
                let sample = f64::from(sample);
                sample * sample
            })
            .sum();
        power >= MIN_MEAN_SQUARE * window.len() as f64
    })
}

#[cfg(test)]
mod tests {
    use super::has_transcribable_energy;

    #[test]
    fn rejects_empty_zero_and_nonzero_near_silence() {
        assert!(!has_transcribable_energy(&[]));
        for amplitude in [0.0, 1e-5, -1e-5] {
            assert!(!has_transcribable_energy(&vec![amplitude; 1_440]));
        }
    }

    #[test]
    fn floor_uses_window_rms_and_both_polarities() {
        for sign in [-1.0, 1.0] {
            assert!(!has_transcribable_energy(&vec![sign * 0.00030; 480]));
            assert!(has_transcribable_energy(&vec![sign * 0.00034; 480]));
        }
        let mut low_energy_peak = vec![0.0; 480];
        low_energy_peak[0] = 0.001;
        assert!(!has_transcribable_energy(&low_energy_peak));
    }

    #[test]
    fn brief_quiet_word_is_not_diluted_by_surrounding_silence() {
        let mut samples = vec![0.0; 320_000];
        // A 20 ms word crosses a 30 ms window boundary, within a 20 second turn.
        samples[160_200..160_520].fill(0.001);
        assert!(has_transcribable_energy(&samples));
    }

    #[test]
    fn checks_the_incomplete_final_window() {
        let mut samples = vec![0.0; 600];
        // Correct tail normalization passes; dividing its power by a full 480 would fail.
        samples[480..].fill(0.0004);
        assert!(has_transcribable_energy(&samples));
        samples[480..].fill(0.0001);
        assert!(!has_transcribable_energy(&samples));
        assert!(has_transcribable_energy(&[0.0004; 120]));
    }
}
