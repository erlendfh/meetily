//! Online (streaming) speaker diarization for live transcription.
//!
//! The offline pipeline in this module's parent sees the whole recording and can
//! cluster globally. During a live meeting we instead get one VAD speech segment
//! at a time and must label it immediately, so this keeps a running set of
//! speaker centroids: each incoming segment is embedded, compared against the
//! speakers seen so far, and either assigned to the closest one (updating its
//! centroid) or promoted to a new speaker.
//!
//! Online assignment is necessarily less accurate than the offline pass — it has
//! no view of the future and cannot revise past decisions. The "Speakers" action
//! on a finished meeting re-runs the full offline pipeline and supersedes these
//! labels.

use anyhow::{anyhow, Result};
use std::sync::Mutex;

use super::models::DiarizationModels;

/// Shortest segment worth embedding. Anything briefer is dominated by onset
/// artefacts and produces an unreliable speaker vector.
const MIN_SEGMENT_SAMPLES: usize = 16_000; // 1.0 s at 16 kHz

/// Cosine distance beyond which a segment is considered a new speaker.
///
/// Lower = easier to split voices (better distinction between remote people).
/// Higher = more merging (fewer false "Speaker N"s). The system path skips the
/// user's anchor centroid, so a lower threshold cannot mislabel the user.
const ONLINE_THRESHOLD_SYSTEM: f32 = 0.38;
/// Mic path: a slightly looser merge so mic bleed doesn't spawn extra speakers,
/// while still letting a different in-room voice become its own speaker.
const ONLINE_THRESHOLD_MIC: f32 = 0.50;

/// Upper bound on live speakers, so pathological audio can't spawn dozens.
const MAX_LIVE_SPEAKERS: usize = 12;

struct OnlineDiarizer {
    models: DiarizationModels,
    /// Running mean embedding per speaker (kept length-normalized).
    centroids: Vec<Vec<f32>>,
    /// How many segments contributed to each centroid.
    counts: Vec<f32>,
    /// Last speaker assigned on any path (legacy fallback).
    last_speaker: usize,
    /// Last speaker heard on the system/remote path only — short remote
    /// fragments should not inherit the local user's cluster.
    last_system_speaker: Option<usize>,
    /// Last speaker heard on the mic path.
    last_mic_speaker: Option<usize>,
    /// The local user ("You"). Set once by `resolve_user_anchor` and never
    /// changed, so the live "You" label cannot flip mid-call.
    user_anchor: Option<usize>,
    /// Whether speaker 0 was seeded from the enrolled voiceprint.
    voiceprint_seeded: bool,
    profiles: Vec<super::voice_profiles::VoiceProfile>,
    /// Set from a verified vector match, never from a meeting-local channel number.
    names: Vec<Option<String>>,
}

static ONLINE: Mutex<Option<OnlineDiarizer>> = Mutex::new(None);

/// Whether live speaker identification is currently active.
pub fn is_active() -> bool {
    super::live_nemotron::active() || ONLINE.lock().map(|g| g.is_some()).unwrap_or(false)
}

/// Begin a live session with the selected engine, fixed for this recording.
/// Nemotron receives continuous system audio from the pipeline; Pyannote uses
/// the existing per-turn embedding path. Neither silently switches engines.
///
/// Safe to call when models are absent — it simply reports failure and the
/// caller falls back to capture-source labels.
pub fn start<R: tauri::Runtime>(app: tauri::AppHandle<R>) -> Result<()> {
    stop();
    if super::get_active_engine() == "nemotron" {
        super::live_nemotron::start(app)?;
        if let Err(error) = super::voice_profiles::start_live_matcher() {
            log::warn!("Named voice matching unavailable for this Nemotron session: {error}");
        }
        return Ok(());
    }
    if !super::pyannote_models_available() {
        return Err(anyhow!("diarization models not installed"));
    }
    let models = DiarizationModels::load(&super::diarization_model_dir())?;
    let mut guard = ONLINE
        .lock()
        .map_err(|_| anyhow!("online diarizer lock poisoned"))?;
    // Seed speaker 0 with the enrolled local-user voiceprint when one exists.
    // The mic path remains authoritative, but enrollment makes the identity
    // stable from the first utterance instead of relearning it every meeting.
    let enrolled = super::voiceprint::load()
        .map(|v| v.embedding)
        .filter(|e| !e.is_empty());
    let has_enrolled = enrolled.is_some();
    let profiles = match super::voice_profiles::load_for_matching() {
        Ok(profiles) => profiles,
        Err(error) => {
            log::warn!("Named voice profiles unavailable for this meeting: {error}");
            Vec::new()
        }
    };
    *guard = Some(OnlineDiarizer {
        models,
        centroids: enrolled.into_iter().collect(),
        counts: if has_enrolled { vec![4.0] } else { Vec::new() },
        last_speaker: 0,
        last_system_speaker: None,
        last_mic_speaker: has_enrolled.then_some(0),
        user_anchor: resolve_user_anchor(None, 0, false, has_enrolled),
        voiceprint_seeded: has_enrolled,
        profiles,
        names: if has_enrolled { vec![None] } else { Vec::new() },
    });
    log::info!(
        "🧑‍🤝‍🧑 Live speaker identification started (voiceprint={})",
        has_enrolled
    );
    Ok(())
}

/// End the session and release the model.
pub fn stop() {
    super::live_nemotron::stop();
    super::voice_profiles::stop_live_matcher();
    if let Ok(mut guard) = ONLINE.lock() {
        if let Some(d) = guard.take() {
            log::info!(
                "🧑‍🤝‍🧑 Live speaker identification stopped ({} speakers seen)",
                d.centroids.len()
            );
        }
    }
}

/// Outcome of labelling one live speech segment.
pub struct LiveSpeaker {
    /// Speaker index (0-based) within this recording session.
    pub index: usize,
    /// Whether this is the user's anchor speaker (see `resolve_user_anchor`).
    pub is_user: bool,
    pub profile_name: Option<String>,
}

fn live_speaker(d: &OnlineDiarizer, index: usize) -> LiveSpeaker {
    let is_user = d.user_anchor == Some(index);
    LiveSpeaker {
        index,
        is_user,
        // The anchor is "You" and never takes a profile name.
        profile_name: if is_user { None } else { d.names.get(index).cloned().flatten() },
    }
}

/// Assign a 16 kHz mono speech segment to a live speaker.
///
/// `mic_dominant` says which capture track the segment came from. Both tracks
/// are matched against the same centroids; the user's anchor centroid is skipped
/// on the system path so remote voices are not folded into "You".
///
/// Returns `None` when live diarization isn't running, or for a mic segment too
/// short/unembeddable to label before any mic voice has been heard, so callers
/// can fall back to their existing labelling.
pub fn assign_speaker(samples: &[f32], mic_dominant: bool) -> Option<LiveSpeaker> {
    let mut guard = ONLINE.lock().ok()?;
    let d = guard.as_mut()?;

    // Too short to characterise a voice, or embedding failed: stick with the last
    // speaker on the *same* source path. Such segments never set the anchor.
    let embedding = if samples.len() < MIN_SEGMENT_SAMPLES {
        None
    } else {
        match d.models.embed(samples) {
            Ok(e) => Some(e),
            Err(e) => {
                log::debug!("Live diarization: embedding failed ({})", e);
                None
            }
        }
    };
    let Some(embedding) = embedding else {
        let index = if mic_dominant {
            d.last_mic_speaker?
        } else {
            d.last_system_speaker.unwrap_or(d.last_speaker)
        };
        return Some(live_speaker(d, index));
    };

    // Closest known speaker by cosine similarity (embeddings are unit-length).
    let user_idx = d.user_anchor;
    let mut best = 0usize;
    let mut best_sim = f32::NEG_INFINITY;
    for (i, c) in d.centroids.iter().enumerate() {
        // On the system path, skip the user's anchor so remote voices don't get
        // folded into the user.
        if !mic_dominant && user_idx == Some(i) {
            continue;
        }
        let sim: f32 = embedding.iter().zip(c).map(|(a, b)| a * b).sum();
        if sim > best_sim {
            best_sim = sim;
            best = i;
        }
    }
    // If system audio skipped the only (anchor) centroid, deliberately create a
    // remote cluster instead of contaminating the user voiceprint centroid.
    if best_sim == f32::NEG_INFINITY && mic_dominant {
        for (i, c) in d.centroids.iter().enumerate() {
            let sim: f32 = embedding.iter().zip(c).map(|(a, b)| a * b).sum();
            if sim > best_sim {
                best_sim = sim;
                best = i;
            }
        }
    }

    let threshold = if mic_dominant {
        ONLINE_THRESHOLD_MIC
    } else {
        ONLINE_THRESHOLD_SYSTEM
    };

    let speaker = if d.centroids.is_empty() {
        d.centroids.push(embedding);
        d.counts.push(1.0);
        d.names.push(None);
        0
    } else if (1.0 - best_sim) <= threshold || d.centroids.len() >= MAX_LIVE_SPEAKERS {
        // Fold into the matched speaker as an incremental mean, then restore
        // unit length so later cosine comparisons stay valid.
        d.counts[best] += 1.0;
        let n = d.counts[best];
        for (c, e) in d.centroids[best].iter_mut().zip(&embedding) {
            *c += (e - *c) / n;
        }
        let norm = d.centroids[best].iter().map(|v| v * v).sum::<f32>().sqrt();
        if norm > 1e-8 {
            for v in d.centroids[best].iter_mut() {
                *v /= norm;
            }
        }
        best
    } else {
        d.centroids.push(embedding);
        d.counts.push(1.0);
        d.names.push(None);
        log::info!(
            "🧑‍🤝‍🧑 Live diarization: new speaker {} detected (path={})",
            d.centroids.len(),
            if mic_dominant { "mic" } else { "system" }
        );
        d.centroids.len() - 1
    };

    if mic_dominant {
        d.last_mic_speaker = Some(speaker);
    } else {
        d.last_system_speaker = Some(speaker);
    }
    d.last_speaker = speaker;
    d.user_anchor = resolve_user_anchor(d.user_anchor, speaker, mic_dominant, d.voiceprint_seeded);
    if d.user_anchor != Some(speaker) {
        d.names[speaker] = super::voice_profiles::best_match(&d.centroids[speaker], &d.profiles)
            .map(|profile| profile.name.clone());
    }

    log::debug!(
        "Live diarization: speaker {} (mic_active={}, {} segments), anchor={:?}",
        speaker + 1,
        mic_dominant,
        d.counts[speaker],
        d.user_anchor.map(|u| u + 1)
    );

    Some(live_speaker(d, speaker))
}

/// Decide which speaker is the local user ("You") on this recording.
///
/// The anchor is deliberately stable rather than smart: once set it never moves,
/// so a live "You" label cannot flip mid-call. The post-call pass relabels with
/// the whole recording. A voiceprint-seeded session anchors speaker 0 from
/// `start()`; otherwise the first speaker assigned on the mic path wins. The
/// system path never sets it, and the model's speaker number alone is not identity.
fn resolve_user_anchor(
    current: Option<usize>,
    speaker: usize,
    mic: bool,
    voiceprint_seeded: bool,
) -> Option<usize> {
    if current.is_some() {
        return current;
    }
    if voiceprint_seeded {
        return Some(0);
    }
    mic.then_some(speaker)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voiceprint_anchor_is_fixed() {
        assert_eq!(resolve_user_anchor(Some(0), 3, true, true), Some(0));
    }

    #[test]
    fn first_mic_speaker_becomes_anchor_without_voiceprint() {
        assert_eq!(resolve_user_anchor(None, 2, false, false), None);
        assert_eq!(resolve_user_anchor(None, 2, true, false), Some(2));
        assert_eq!(resolve_user_anchor(Some(2), 4, true, false), Some(2));
    }

    #[test]
    fn voiceprint_seeds_anchor_zero_even_if_unset() {
        assert_eq!(resolve_user_anchor(None, 3, true, true), Some(0));
        assert_eq!(resolve_user_anchor(None, 3, false, true), Some(0));
    }
}
