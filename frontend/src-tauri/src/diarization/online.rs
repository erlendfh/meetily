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
    /// Last speaker heard on the system/remote path only — short remote
    /// fragments should not inherit the local user's cluster.
    last_system_speaker: Option<usize>,
    /// Last speaker heard on the mic path.
    last_mic_speaker: Option<usize>,
    /// The local user ("You"), owned by `resolve_user_anchor`. Once
    /// `anchor_confirmed` it never changes, so the live "You" label cannot flip
    /// mid-call.
    user_anchor: Option<usize>,
    /// False while a voiceprint-seeded anchor (speaker 0) still awaits the
    /// first embedded mic turn.
    anchor_confirmed: bool,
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
    let (user_anchor, anchor_confirmed) = resolve_user_anchor(None, false, 0, false, has_enrolled);
    *guard = Some(OnlineDiarizer {
        models,
        centroids: enrolled.into_iter().collect(),
        counts: if has_enrolled { vec![4.0] } else { Vec::new() },
        last_system_speaker: None,
        last_mic_speaker: has_enrolled.then_some(0),
        user_anchor,
        anchor_confirmed,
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
/// Returns `None` when live diarization isn't running, or for a segment too
/// short/unembeddable to label before any voice has been heard on its path, so
/// callers can fall back to their capture-track label ("You" / "Guest").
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
        // Never borrow the other path's speaker: a remote fragment must not
        // inherit the user's (or an in-room voice's) cluster.
        let index = if mic_dominant {
            d.last_mic_speaker?
        } else {
            d.last_system_speaker?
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
    // If the system path skipped the only (anchor) centroid, best_sim stays
    // -inf and the threshold check below creates a remote cluster instead of
    // contaminating the user's centroid.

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
    (d.user_anchor, d.anchor_confirmed) = resolve_user_anchor(
        d.user_anchor,
        d.anchor_confirmed,
        speaker,
        mic_dominant,
        d.voiceprint_seeded,
    );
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

/// Decide which speaker is the local user ("You") on this recording. Returns
/// `(anchor, confirmed)`; called once at `start()` and after every embedded
/// assignment (short or failed segments never reach it).
///
/// The anchor is deliberately stable rather than smart: once confirmed it never
/// moves, so a live "You" label cannot flip mid-call. The post-call pass
/// relabels with the whole recording.
///
/// - Without a voiceprint, the first speaker assigned on the mic path becomes
///   the anchor, confirmed at once.
/// - With an enrolled voiceprint, `start()` seeds speaker 0 as a provisional
///   anchor. The first embedded mic turn decides it: if it matched speaker 0
///   the anchor is confirmed; otherwise (a different microphone or room can
///   make the user's voice miss the voiceprint) the anchor moves to that turn's
///   speaker and is then fixed. Without this the solo user would read
///   "Speaker N" for the whole call.
///
/// The system path never sets or confirms it, and the model's speaker number
/// alone is not identity.
fn resolve_user_anchor(
    current: Option<usize>,
    confirmed: bool,
    speaker: usize,
    mic: bool,
    voiceprint_seeded: bool,
) -> (Option<usize>, bool) {
    if confirmed {
        return (current, true);
    }
    if mic {
        return (Some(speaker), true);
    }
    if voiceprint_seeded {
        return (current.or(Some(0)), false);
    }
    (current, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Replays (speaker, is_mic) embedded assignments from a fresh `start()`.
    fn replay(voiceprint_seeded: bool, turns: &[(usize, bool)]) -> Vec<(Option<usize>, bool)> {
        let mut state = resolve_user_anchor(None, false, 0, false, voiceprint_seeded);
        let mut out = vec![state];
        for &(speaker, mic) in turns {
            state = resolve_user_anchor(state.0, state.1, speaker, mic, voiceprint_seeded);
            out.push(state);
        }
        out
    }

    #[test]
    fn voiceprint_seeds_a_provisional_anchor_zero() {
        assert_eq!(replay(true, &[]), vec![(Some(0), false)]);
        // System turns neither confirm nor move it.
        assert_eq!(replay(true, &[(2, false)]).last(), Some(&(Some(0), false)));
    }

    #[test]
    fn seeded_anchor_is_confirmed_when_first_mic_turn_matches_zero() {
        assert_eq!(replay(true, &[(0, true)]).last(), Some(&(Some(0), true)));
    }

    #[test]
    fn seeded_anchor_moves_to_first_mic_speaker_when_it_is_new() {
        // Solo user on a different mic: the voiceprint missed, so the first mic
        // voice (speaker 3) is the user, not "Speaker 4" all call.
        assert_eq!(replay(true, &[(1, false), (3, true)]).last(), Some(&(Some(3), true)));
    }

    #[test]
    fn later_mic_turns_never_move_a_confirmed_anchor() {
        assert_eq!(replay(true, &[(0, true), (3, true), (4, true)]).last(), Some(&(Some(0), true)));
        assert_eq!(replay(true, &[(3, true), (0, true), (5, true)]).last(), Some(&(Some(3), true)));
    }

    #[test]
    fn first_mic_speaker_becomes_anchor_without_voiceprint() {
        let states = replay(false, &[(2, false), (2, true), (4, true)]);
        assert_eq!(states, vec![(None, false), (None, false), (Some(2), true), (Some(2), true)]);
    }
}
