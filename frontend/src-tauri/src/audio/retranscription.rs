// Retranscription module - allows re-processing stored audio with different settings

use crate::audio::decoder::decode_audio_file;
use crate::audio::vad::get_speech_chunks_with_thresholds_and_progress;
use super::common::{create_transcript_segments, split_segment_at_silence, write_transcripts_json};
use super::constants::AUDIO_EXTENSIONS;
use crate::config::{DEFAULT_WHISPER_MODEL, DEFAULT_PARAKEET_MODEL};
use crate::database::models::DateTimeUtc;
use crate::database::repositories::voices;
use crate::diarization::source_tracks::SourceTrack;
use crate::database::repositories::vocabulary::VocabularyRepository;
use crate::parakeet_engine::ParakeetEngine;
use crate::state::AppState;
use crate::whisper_engine::WhisperEngine;
use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use log::{debug, error, info, warn};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// Global flag to track if retranscription is in progress
static RETRANSCRIPTION_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

/// Global flag to signal cancellation
static RETRANSCRIPTION_CANCELLED: AtomicBool = AtomicBool::new(false);
// Serialize cancellation with ownership changes so a stale UI cannot cancel
// the next meeting's retranscription after its own job has finished.
static RETRANSCRIPTION_MEETING: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// RAII guard for RETRANSCRIPTION_IN_PROGRESS flag
/// Ensures flag is cleared even if retranscription panics or returns early
struct RetranscriptionGuard;

impl RetranscriptionGuard {
    /// Create guard and set flag atomically
    fn acquire(meeting_id: &str) -> Result<Self, String> {
        let mut owner = RETRANSCRIPTION_MEETING.lock().unwrap();
        if RETRANSCRIPTION_IN_PROGRESS
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("Retranscription already in progress".to_string());
        }
        *owner = Some(meeting_id.to_owned());
        RETRANSCRIPTION_CANCELLED.store(false, Ordering::SeqCst);
        Ok(RetranscriptionGuard)
    }
}

impl Drop for RetranscriptionGuard {
    fn drop(&mut self) {
        let mut owner = RETRANSCRIPTION_MEETING.lock().unwrap();
        *owner = None;
        RETRANSCRIPTION_IN_PROGRESS.store(false, Ordering::SeqCst);
    }
}

/// VAD redemption time in milliseconds - bridges natural pauses in speech
/// Batch processing needs longer redemption (2000ms) than the live pipeline
/// because the entire file is processed at once and short redemption fragments
/// speech at every natural sentence/topic pause (500ms-2s)
const VAD_REDEMPTION_TIME_MS: u32 = 2000;

/// Progress update emitted during retranscription
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetranscriptionProgress {
    pub meeting_id: String,
    pub stage: String, // "decoding", "transcribing", "saving"
    pub progress_percentage: u32,
    pub message: String,
}

/// Result of retranscription
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetranscriptionResult {
    pub meeting_id: String,
    pub segments_count: usize,
    pub duration_seconds: f64,
    pub language: Option<String>,
}

/// Error during retranscription
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetranscriptionError {
    pub meeting_id: String,
    pub error: String,
}

/// Check if retranscription is currently in progress
pub fn is_retranscription_in_progress() -> bool {
    RETRANSCRIPTION_IN_PROGRESS.load(Ordering::SeqCst)
}

/// Cancel ongoing retranscription
pub fn cancel_retranscription() {
    RETRANSCRIPTION_CANCELLED.store(true, Ordering::SeqCst);
}

/// Start retranscription of a meeting's audio
async fn start_retranscription<R: Runtime>(
    _guard: RetranscriptionGuard,
    app: AppHandle<R>,
    meeting_id: String,
    meeting_folder_path: String,
    language: Option<String>,
    model: Option<String>,
    provider: Option<String>,
    vocabulary: Option<String>,
) -> Result<RetranscriptionResult> {
    let use_parakeet = provider.as_deref() == Some("parakeet");
    let batch_lease = super::common::acquire_stt_batch_lease().await;
    let result = run_retranscription(
        app.clone(),
        meeting_id.clone(),
        meeting_folder_path,
        language,
        model,
        provider,
        vocabulary,
    )
    .await;
    drop(batch_lease);

    // Unload the engine after the batch job (success, failure, or cancellation)
    super::common::unload_engine_after_batch(use_parakeet).await;

    // Guard will automatically clear flag on drop
    // No need for manual: RETRANSCRIPTION_IN_PROGRESS.store(false, Ordering::SeqCst);

    match &result {
        Ok(res) => {
            let _ = app.emit(
                "retranscription-complete",
                serde_json::json!({
                    "meeting_id": res.meeting_id,
                    "segments_count": res.segments_count,
                    "duration_seconds": res.duration_seconds,
                    "language": res.language
                }),
            );
        }
        Err(e) => {
            let _ = app.emit(
                "retranscription-error",
                RetranscriptionError {
                    meeting_id: meeting_id.clone(),
                    error: e.to_string(),
                },
            );
        }
    }

    result
}

/// Find audio file in meeting folder
/// Tries common names first, then scans for any file with an audio extension
fn find_audio_file(folder: &Path) -> Result<PathBuf> {
    let candidates = [
        "audio.mp4", "audio.m4a", "audio.wav", "audio.mp3",
        "audio.flac", "audio.ogg", "recording.mp4",
        "audio.mkv", "audio.webm", "audio.wma",
    ];

    for name in candidates {
        let path = folder.join(name);
        if path.exists() {
            return Ok(path);
        }
    }

    // Fallback: scan folder for any file with an audio extension
    if let Ok(entries) = std::fs::read_dir(folder) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(ext) = path.extension() {
                let ext = ext.to_string_lossy().to_lowercase();
                if AUDIO_EXTENSIONS.contains(&ext.as_str()) {
                    return Ok(path);
                }
            }
        }
    }

    Err(anyhow!("No audio file found in: {}", folder.display()))
}

struct RetranscriptionSource {
    path: PathBuf,
    label: &'static str,
    speaker_hint: Option<&'static str>,
    positive_threshold: f32,
    negative_threshold: f32,
    /// System track to cancel out of this source before transcription. Only the
    /// microphone source gets one, and only when echo cancellation was on at
    /// job start.
    echo_reference: Option<PathBuf>,
}

fn find_retranscription_sources(
    folder: &Path,
    fallback: &Path,
    echo_cancellation: bool,
) -> Vec<RetranscriptionSource> {
    let mic_path = folder.join("mic.mp4");
    let system_path = folder.join("system.mp4");
    let mut sources = Vec::new();

    if mic_path.is_file() && system_path.is_file() {
        sources.push(RetranscriptionSource {
            path: mic_path,
            label: "microphone",
            speaker_hint: Some("You"),
            positive_threshold: 0.20,
            negative_threshold: 0.10,
            echo_reference: echo_cancellation.then(|| system_path.clone()),
        });
        sources.push(RetranscriptionSource {
            path: system_path,
            label: "system audio",
            speaker_hint: Some("Guest"),
            positive_threshold: 0.50,
            negative_threshold: 0.35,
            echo_reference: None,
        });
    }
    if sources.is_empty() {
        sources.push(RetranscriptionSource {
            path: fallback.to_path_buf(),
            label: "mixed audio",
            speaker_hint: None,
            positive_threshold: 0.50,
            negative_threshold: 0.35,
            echo_reference: None,
        });
    }

    sources
}

fn is_manual_speaker_label(label: &str) -> bool {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return false;
    }
    let is_generated = trimmed.split(" + ").all(|part| {
        let p = part.trim();
        p.eq_ignore_ascii_case("guest")
            || p.eq_ignore_ascii_case("you")
            || p.eq_ignore_ascii_case("unknown")
            || (p.to_ascii_lowercase().starts_with("speaker ")
                && p[8..].trim().chars().all(|c| c.is_ascii_digit()))
    });
    !is_generated
}

/// Capture track behind a source's speaker hint: the "You" hint is only ever
/// given to `mic.mp4` and "Guest" to `system.mp4` (see
/// `find_retranscription_sources`); the mixed file has no hint and no track.
fn track_for_hint(hint: Option<&str>) -> Option<SourceTrack> {
    match hint {
        Some("You") => Some(SourceTrack::Mic),
        Some("Guest") => Some(SourceTrack::System),
        _ => None,
    }
}

/// Builds the new rows, each carrying its hint label and its capture track
/// (`source_type`) on the segment itself, so provenance cannot drift from the
/// row it belongs to. Errors on a length mismatch; callers run this before the
/// DELETE, so a bug here cannot drop rows.
fn create_source_labeled_segments(
    transcripts: &[(String, f64, f64)],
    speaker_hints: &[Option<&str>],
    recording_started_at: DateTime<Utc>,
) -> Result<Vec<crate::api::TranscriptSegment>> {
    if transcripts.len() != speaker_hints.len() {
        return Err(anyhow!(
            "Internal error: {} transcripts but {} speaker hints",
            transcripts.len(),
            speaker_hints.len()
        ));
    }
    let mut segments = create_transcript_segments(transcripts, recording_started_at)?;
    for (segment, speaker_hint) in segments.iter_mut().zip(speaker_hints) {
        segment.speaker = speaker_hint.map(str::to_string);
        segment.source_type = track_for_hint(*speaker_hint).map(|t| t.as_db().to_string());
    }
    Ok(segments)
}

/// A manually named row of the transcript being replaced. Times are seconds
/// from the recording start; `track` is the row's stored `source_type`
/// (None = unknown).
struct ManualNameRange {
    start: f64,
    end: f64,
    name: String,
    track: Option<SourceTrack>,
}

/// Name to carry onto a new segment `[start, end]` (seconds) on `track`, from
/// the old row it overlaps most (by more than 50 ms). Names stay on their
/// track: a mic segment only takes names from old mic rows, a system segment
/// from old system or unknown-source rows (pre-feature rows were system unless
/// they said "You"). A mixed-audio segment (no track) may take any name.
fn manual_name_for(
    track: Option<SourceTrack>,
    start: f64,
    end: f64,
    ranges: &[ManualNameRange],
) -> Option<String> {
    if end <= start {
        return None;
    }
    let mut best: Option<&ManualNameRange> = None;
    let mut best_overlap = 0.0f64;
    for range in ranges {
        let eligible = match track {
            Some(SourceTrack::Mic) => range.track == Some(SourceTrack::Mic),
            Some(SourceTrack::System) => range.track != Some(SourceTrack::Mic),
            None => true,
        };
        if !eligible {
            continue;
        }
        let overlap = (end.min(range.end) - start.max(range.start)).max(0.0);
        if overlap > best_overlap {
            best_overlap = overlap;
            best = Some(range);
        }
    }
    best.filter(|_| best_overlap > 0.05).map(|range| range.name.clone())
}

/// Renames new segments to the manual name that covered them before the
/// retranscribe. Labels only; `source_type` stays the capture track.
fn apply_manual_names(segments: &mut [crate::api::TranscriptSegment], ranges: &[ManualNameRange]) {
    if ranges.is_empty() {
        return;
    }
    for segment in segments.iter_mut() {
        let (Some(start), Some(end)) = (segment.audio_start_time, segment.audio_end_time) else {
            continue;
        };
        let track = segment.source_type.as_deref().and_then(SourceTrack::from_db);
        if let Some(name) = manual_name_for(track, start, end, ranges) {
            segment.speaker = Some(name);
        }
    }
}

/// Internal function to run retranscription
async fn run_retranscription<R: Runtime>(
    app: AppHandle<R>,
    meeting_id: String,
    meeting_folder_path: String,
    language: Option<String>,
    model: Option<String>,
    provider: Option<String>,
    vocabulary: Option<String>,
) -> Result<RetranscriptionResult> {
    let folder_path = PathBuf::from(&meeting_folder_path);
    let audio_path = find_audio_file(&folder_path)?;
    // Read once: the setting may change while the job runs, and the metadata
    // must describe the audio this job actually transcribed.
    let echo_cancellation = crate::audio::echo_cancel::labs::enabled();
    let sources = find_retranscription_sources(&folder_path, &audio_path, echo_cancellation);
    let mic_echo_cancelled = sources.iter().any(|s| s.echo_reference.is_some());

    // Determine which provider to use (default to whisper)
    let use_parakeet = provider.as_deref() == Some("parakeet");

    info!(
        "Starting retranscription for meeting {} with language {:?}, model {:?}, provider {:?}",
        meeting_id, language, model, provider
    );

    let source_count = sources.len();
    let mut duration_seconds = 0.0f64;
    let mut speech_segments = Vec::new();

    // Retained source tracks prevent one speaker from masking the other. Older
    // recordings fall back to the mixed playback file.
    for (source_index, source) in sources.into_iter().enumerate() {
        if RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst) {
            return Err(anyhow!("Retranscription cancelled"));
        }

        emit_progress(
            &app,
            &meeting_id,
            "decoding",
            (5.0 + (source_index as f32 / source_count as f32) * 20.0) as u32,
            &format!("Decoding {}...", source.label),
        );

        let path_for_decode = source.path.clone();
        let decoded = tokio::task::spawn_blocking(move || decode_audio_file(&path_for_decode))
            .await
            .map_err(|e| anyhow!("Decode task panicked: {}", e))??;
        duration_seconds = duration_seconds.max(decoded.duration_seconds);
        info!(
            "Decoded {}: {:.2}s, {}Hz, {} channels",
            source.label, decoded.duration_seconds, decoded.sample_rate, decoded.channels
        );

        let mut audio_samples = tokio::task::spawn_blocking(move || decoded.to_whisper_format())
            .await
            .map_err(|e| anyhow!("Resample task panicked: {}", e))?;

        if let Some(reference_path) = source.echo_reference.clone() {
            emit_progress(
                &app,
                &meeting_id,
                "decoding",
                (5.0 + (source_index as f32 / source_count as f32) * 20.0) as u32,
                "Removing echo from microphone...",
            );
            // Both tracks are 16 kHz mono after to_whisper_format. A failure
            // aborts the job: raw mic audio must not be transcribed as if it
            // were cleaned.
            let mic = std::mem::take(&mut audio_samples);
            audio_samples = tokio::task::spawn_blocking(move || -> Result<Vec<f32>> {
                let system = decode_audio_file(&reference_path)?.to_whisper_format();
                crate::audio::echo_cancel::offline::cancel_echo_samples(&mic, &system, 16000)
            })
            .await
            .map_err(|e| anyhow!("Echo cancellation task panicked: {}", e))?
            .map_err(|e| anyhow!("Echo cancellation failed: {}", e))?;
        }
        let app_for_vad = app.clone();
        let meeting_id_for_vad = meeting_id.clone();
        let source_label = source.label;
        let speaker_hint = source.speaker_hint;
        let positive_threshold = source.positive_threshold;
        let negative_threshold = source.negative_threshold;
        let source_progress_span = 20.0 / source_count as f32;
        let source_progress_start = 5.0
            + source_index as f32 * source_progress_span
            + source_progress_span / 2.0;
        let vad_progress_span = source_progress_span / 2.0;

        let mut source_segments = tokio::task::spawn_blocking(move || {
            get_speech_chunks_with_thresholds_and_progress(
                &audio_samples,
                VAD_REDEMPTION_TIME_MS,
                positive_threshold,
                negative_threshold,
                |vad_progress, segments_found| {
                    emit_progress(
                        &app_for_vad,
                        &meeting_id_for_vad,
                        "vad",
                        (source_progress_start
                            + vad_progress_span * vad_progress as f32 / 100.0)
                            as u32,
                        &format!(
                            "Detecting {} speech... {}% ({} found)",
                            source_label, vad_progress, segments_found
                        ),
                    );
                    !RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst)
                },
            )
        })
        .await
        .map_err(|e| anyhow!("VAD task panicked: {}", e))?
        .map_err(|e| anyhow!("VAD processing failed for {}: {}", source_label, e))?;

        info!("VAD detected {} {} segments", source_segments.len(), source_label);
        speech_segments.extend(
            source_segments
                .drain(..)
                .map(|segment| (segment, speaker_hint)),
        );
    }

    speech_segments.sort_by(|a, b| {
        a.0.start_timestamp_ms
            .partial_cmp(&b.0.start_timestamp_ms)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let total_segments = speech_segments.len();
    info!("VAD detected {} speech segments (redemption_time={}ms)", total_segments, VAD_REDEMPTION_TIME_MS);

    // Diagnostic: log segment duration distribution
    if !speech_segments.is_empty() {
        let durations_ms: Vec<f64> = speech_segments.iter()
            .map(|(s, _)| s.end_timestamp_ms - s.start_timestamp_ms)
            .collect();
        let total_speech_ms: f64 = durations_ms.iter().sum();
        let avg_duration = total_speech_ms / durations_ms.len() as f64;
        let min_duration = durations_ms.iter().cloned().fold(f64::INFINITY, f64::min);
        let max_duration = durations_ms.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        info!(
            "VAD segment stats: avg={:.0}ms, min={:.0}ms, max={:.0}ms, total_speech={:.1}s/{:.1}s ({:.0}%)",
            avg_duration, min_duration, max_duration,
            total_speech_ms / 1000.0, duration_seconds,
            (total_speech_ms / 1000.0 / duration_seconds) * 100.0
        );
        // Log first 10 segments for detailed inspection
        for (i, (seg, speaker_hint)) in speech_segments.iter().take(10).enumerate() {
            let dur = seg.end_timestamp_ms - seg.start_timestamp_ms;
            debug!("  Segment {}: {:.0}ms-{:.0}ms ({:.0}ms, {} samples, {:?})",
                i, seg.start_timestamp_ms, seg.end_timestamp_ms, dur, seg.samples.len(), speaker_hint);
        }
        if total_segments > 10 {
            debug!("  ... and {} more segments", total_segments - 10);
        }
    }

    if total_segments == 0 {
        warn!("No speech detected in audio");
        return Err(anyhow!("No speech detected in audio file"));
    }

    emit_progress(&app, &meeting_id, "transcribing", 25, "Loading transcription engine...");

    // Initialize the appropriate engine once (not per-segment)
    let whisper_engine = if !use_parakeet {
        Some(get_or_init_whisper(&app, model.as_deref()).await?)
    } else {
        None
    };
    let parakeet_engine = if use_parakeet {
        Some(get_or_init_parakeet(&app, model.as_deref()).await?)
    } else {
        None
    };

    // Split very long segments at silence boundaries for better transcription quality.
    // Hard cuts at arbitrary sample positions lose words at boundaries. Instead, scan
    // for the lowest-energy window near the target split point and cut there.
    const MAX_SEGMENT_SAMPLES: usize = 25 * 16000; // 25 seconds at 16kHz

    let mut processable_segments: Vec<(crate::audio::vad::SpeechSegment, Option<&'static str>)> = Vec::new();
    for (segment, speaker_hint) in &speech_segments {
        if segment.samples.len() > MAX_SEGMENT_SAMPLES {
            debug!(
                "Splitting large segment ({:.0}ms, {} samples) at silence boundaries",
                segment.end_timestamp_ms - segment.start_timestamp_ms,
                segment.samples.len()
            );

            let sub_segments = split_segment_at_silence(segment, MAX_SEGMENT_SAMPLES);
            debug!("Split into {} sub-segments", sub_segments.len());
            processable_segments.extend(
                sub_segments
                    .into_iter()
                    .map(|segment| (segment, *speaker_hint)),
            );
        } else {
            processable_segments.push((segment.clone(), *speaker_hint));
        }
    }

    let processable_count = processable_segments.len();
    info!("Processing {} segments (after splitting)", processable_count);

    // Process each speech segment with progress updates
    let mut all_transcripts: Vec<(String, f64, f64)> = Vec::new(); // (text, start_ms, end_ms)
    let mut speaker_hints: Vec<Option<&'static str>> = Vec::new();
    let mut total_confidence = 0.0f32;

    for (i, (segment, speaker_hint)) in processable_segments.iter().enumerate() {
        // Check for cancellation before each segment
        if RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst) {
            return Err(anyhow!("Retranscription cancelled"));
        }

        // Calculate progress (25% to 80% range for transcription)
        let progress = 25 + ((i as f32 / processable_count as f32) * 55.0) as u32;
        let segment_duration_sec = (segment.end_timestamp_ms - segment.start_timestamp_ms) / 1000.0;
        emit_progress(
            &app,
            &meeting_id,
            "transcribing",
            progress,
            &format!(
                "Transcribing segment {} of {} ({:.1}s)...",
                i + 1,
                processable_count,
                segment_duration_sec
            ),
        );

        // Skip very short segments (< 100ms of audio = 1600 samples at 16kHz)
        if segment.samples.len() < 1600 {
            debug!("Skipping short segment {} with {} samples", i, segment.samples.len());
            continue;
        }

        // Skip silent segments (RMS < 0.005 and peak < 0.01) to prevent Whisper silence hallucinations (e.g. "you", "thank you")
        let sum_sq: f32 = segment.samples.iter().map(|&x| x * x).sum();
        let rms = (sum_sq / segment.samples.len() as f32).sqrt();
        let peak = segment.samples.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
        if rms < 0.005 && peak < 0.01 {
            debug!("Skipping silent segment {} with RMS {:.5}, peak {:.5}", i, rms, peak);
            continue;
        }

        // Transcribe this segment
        let (text, conf) = if use_parakeet {
            let engine = parakeet_engine.as_ref().unwrap();
            let text = engine
                .transcribe_audio(segment.samples.clone(), vocabulary.as_deref())
                .await
                .map_err(|e| anyhow!("Parakeet transcription failed on segment {}: {}", i, e))?;
            (text, 0.9f32)
        } else {
            let engine = whisper_engine.as_ref().unwrap();
            let (text, conf, _) = engine
                .transcribe_audio_with_confidence(
                    segment.samples.clone(),
                    language.clone(),
                    vocabulary.as_deref(),
                )
                .await
                .map_err(|e| anyhow!("Whisper transcription failed on segment {}: {}", i, e))?;
            (text, conf)
        };

        // Skip empty transcripts
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            // Filter out known Whisper silence hallucinations if energy is low
            let lower = trimmed.to_lowercase();
            let is_hallucination = (lower == "you" || lower == "you." || lower == "thank you." || lower == "thank you" || lower == "thanks." || lower == "bye." || lower == "bye") && rms < 0.02;
            if is_hallucination {
                warn!("Dropping suspected silence hallucination on segment {}: '{}' (rms={:.5}, conf={:.2})", i + 1, trimmed, rms, conf);
                continue;
            }

            debug!(
                "Segment {}/{}: {:.1}s, conf={:.2}, text='{}'",
                i + 1, processable_count, segment_duration_sec, conf,
                if trimmed.len() > 80 { let mut end = 80; while !trimmed.is_char_boundary(end) { end -= 1; } &trimmed[..end] } else { trimmed }
            );
            all_transcripts.push((text, segment.start_timestamp_ms, segment.end_timestamp_ms));
            speaker_hints.push(*speaker_hint);
            total_confidence += conf;
        } else {
            debug!("Segment {}/{}: {:.1}s — empty transcription", i + 1, processable_count, segment_duration_sec);
        }
    }

    let transcribed_count = all_transcripts.len();
    let avg_confidence = if transcribed_count > 0 {
        total_confidence / transcribed_count as f32
    } else {
        0.0
    };

    info!(
        "Transcription complete: {} segments transcribed out of {}, avg confidence: {:.2}",
        transcribed_count, processable_count, avg_confidence
    );

    // Check for cancellation
    if RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst) {
        return Err(anyhow!("Retranscription cancelled"));
    }

    emit_progress(&app, &meeting_id, "saving", 80, "Saving transcripts...");

    // Save to database
    let app_state = app
        .try_state::<AppState>()
        .ok_or_else(|| anyhow!("App state not available"))?;

    // Wrap delete+insert+update in a transaction to prevent data loss
    let pool = app_state.db_manager.pool();
    let stored_recording_start: DateTimeUtc =
        sqlx::query_scalar("SELECT created_at FROM meetings WHERE id = ?")
            .bind(&meeting_id)
            .fetch_one(pool)
            .await
            .map_err(|e| anyhow!("Failed to load meeting recording start: {}", e))?;
    let recording_started_at = crate::api::recording_started_at_from_folder(&meeting_folder_path)
        .unwrap_or(stored_recording_start.0);

    // Load existing transcripts before deleting them to preserve any manually
    // assigned speaker names, with each row's capture track.
    let existing_transcripts: Vec<(Option<f64>, Option<f64>, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT audio_start_time, audio_end_time, speaker, source_type FROM transcripts WHERE meeting_id = ? ORDER BY audio_start_time ASC",
    )
    .bind(&meeting_id)
    .fetch_all(pool)
    .await
    .unwrap_or_default();

    let manual_ranges: Vec<ManualNameRange> = existing_transcripts
        .into_iter()
        .filter_map(|(s_opt, e_opt, spk_opt, source_type)| {
            let spk = spk_opt?;
            let (start, end) = (s_opt?, e_opt?);
            (is_manual_speaker_label(&spk) && end > start).then(|| ManualNameRange {
                start,
                end,
                name: spk,
                track: source_type.as_deref().and_then(SourceTrack::from_db),
            })
        })
        .collect();

    // Reconstructed timestamps must remain stable across repeated runs. Each
    // segment carries its capture track as `source_type`.
    let mut segments =
        create_source_labeled_segments(&all_transcripts, &speaker_hints, recording_started_at)?;
    apply_manual_names(&mut segments, &manual_ranges);

    let mut conn = pool.acquire().await.map_err(|e| anyhow!("DB error: {}", e))?;
    let mut tx = sqlx::Connection::begin(&mut *conn)
        .await
        .map_err(|e| anyhow!("Failed to start transaction: {}", e))?;

    if recording_started_at != stored_recording_start.0 {
        sqlx::query("UPDATE meetings SET created_at = ? WHERE id = ?")
            .bind(recording_started_at)
            .bind(&meeting_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| anyhow!("Failed to repair meeting recording start: {}", e))?;
    }

    replace_meeting_transcripts(&mut tx, &meeting_id, &segments).await?;

    tx.commit().await
        .map_err(|e| anyhow!("Failed to commit transaction: {}", e))?;

    info!(
        "Updated {} transcripts for meeting {} in transaction",
        segments.len(),
        meeting_id
    );

    // Write updated transcripts.json and metadata.json to the meeting folder
    emit_progress(&app, &meeting_id, "saving", 90, "Writing transcript files...");

    if let Err(e) = write_transcripts_json(&folder_path, &segments) {
        warn!("Failed to write transcripts.json: {}", e);
    }

    // Playback: with the setting on, replace a raw-mic audio.mp4 with the echo-cancelled mix.
    // Runs after the transcript is committed; a failure keeps the old file and flag and is
    // retried by the next retranscription (it always starts from the raw tracks).
    let mut playback_echo_cancelled = false;
    if !RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst)
        && crate::audio::echo_cancel::playback::playback_rebuild_needed(&folder_path, echo_cancellation)
    {
        emit_progress(&app, &meeting_id, "saving", 92, "Removing echo from playback audio...");
        let folder_for_rebuild = folder_path.clone();
        match tokio::task::spawn_blocking(move || {
            crate::audio::echo_cancel::playback::rebuild_playback(&folder_for_rebuild)
        })
        .await
        {
            Ok(Ok(())) => {
                playback_echo_cancelled = true;
                info!("Rebuilt echo-cancelled playback audio for meeting {}", meeting_id);
            }
            Ok(Err(e)) => warn!("Playback echo removal failed; audio.mp4 unchanged: {}", e),
            Err(e) => warn!("Playback echo removal task panicked; audio.mp4 unchanged: {}", e),
        }
    }

    // Find audio filename for metadata
    let audio_filename = audio_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("audio.mp4")
        .to_string();

    if let Err(e) = write_retranscription_metadata(
        &folder_path,
        &meeting_id,
        duration_seconds,
        &audio_filename,
        mic_echo_cancelled,
        playback_echo_cancelled,
    ) {
        warn!("Failed to update metadata.json: {}", e);
    }

    emit_progress(&app, &meeting_id, "complete", 100, "Retranscription complete");

    Ok(RetranscriptionResult {
        meeting_id,
        segments_count: segments.len(),
        duration_seconds,
        language,
    })
}

/// Swaps a meeting's lines for the regenerated ones inside the caller's
/// transaction, keeping the voice tables in step with them.
///
/// The slots reference the lines being replaced, so they go first. Voices stay:
/// person-linked ones keep their contact, and the rest are pruned afterwards if
/// no new line uses them.
pub(crate) async fn replace_meeting_transcripts(
    tx: &mut sqlx::SqliteConnection,
    meeting_id: &str,
    segments: &[crate::api::TranscriptSegment],
) -> Result<()> {
    voices::delete_line_voices(tx, meeting_id)
        .await
        .map_err(|e| anyhow!("Failed to delete existing speaker voices: {}", e))?;
    sqlx::query("DELETE FROM transcripts WHERE meeting_id = ?")
        .bind(meeting_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| anyhow!("Failed to delete existing transcripts: {}", e))?;

    for segment in segments {
        sqlx::query(
            "INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_start_time, audio_end_time, duration, speaker, source_type)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"
        )
        .bind(&segment.id)
        .bind(meeting_id)
        .bind(&segment.text)
        .bind(&segment.timestamp)
        .bind(segment.audio_start_time)
        .bind(segment.audio_end_time)
        .bind(segment.duration)
        .bind(&segment.speaker)
        .bind(&segment.source_type)
        .execute(&mut *tx)
        .await
        .map_err(|e| anyhow!("Failed to insert transcript: {}", e))?;
        voices::write_line_voices(tx, meeting_id, &segment.id, segment.speaker.as_deref())
            .await
            .map_err(|e| anyhow!("Failed to save speaker voices: {}", e))?;
    }
    voices::finish_rebuild(tx, meeting_id)
        .await
        .map_err(|e| anyhow!("Failed to update speaker voices: {}", e))
}

/// Emit progress event
fn emit_progress<R: Runtime>(
    app: &AppHandle<R>,
    meeting_id: &str,
    stage: &str,
    progress: u32,
    message: &str,
) {
    let _ = app.emit(
        "retranscription-progress",
        RetranscriptionProgress {
            meeting_id: meeting_id.to_string(),
            stage: stage.to_string(),
            progress_percentage: progress,
            message: message.to_string(),
        },
    );
}

/// Get or initialize the Whisper engine, auto-loading the model if needed
/// If `requested_model` is provided, ensures that specific model is loaded
async fn get_or_init_whisper<R: Runtime>(
    app: &AppHandle<R>,
    requested_model: Option<&str>,
) -> Result<Arc<WhisperEngine>> {
    use crate::whisper_engine::commands::WHISPER_ENGINE;

    let engine = {
        let guard = WHISPER_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().cloned()
    };

    match engine {
        Some(e) => {
            // Determine which model to use
            let target_model = match requested_model {
                Some(model) => model.to_string(),
                None => get_configured_whisper_model(app).await?,
            };

            // Check if the correct model is already loaded
            let current_model = e.get_current_model().await;
            let needs_load = match &current_model {
                Some(loaded) => loaded != &target_model,
                None => true,
            };

            if needs_load {
                info!(
                    "Loading Whisper model '{}' (current: {:?})",
                    target_model, current_model
                );

                // Discover available models first (populates the internal cache)
                info!("Discovering available Whisper models...");
                if let Err(discover_err) = e.discover_models().await {
                    warn!("Error during model discovery (continuing anyway): {}", discover_err);
                }

                match e.load_model(&target_model).await {
                    Ok(_) => {
                        info!("Whisper model '{}' loaded successfully", target_model);
                        Ok(e)
                    }
                    Err(load_err) => {
                        error!("Failed to load Whisper model '{}': {}", target_model, load_err);
                        Err(anyhow!("Failed to load Whisper model '{}': {}", target_model, load_err))
                    }
                }
            } else {
                info!("Whisper model '{}' already loaded", target_model);
                Ok(e)
            }
        }
        None => Err(anyhow!("Whisper engine not initialized")),
    }
}

/// Get the configured Whisper model name from the database
async fn get_configured_whisper_model<R: Runtime>(app: &AppHandle<R>) -> Result<String> {
    debug!("Getting configured Whisper model from database...");

    let app_state = app
        .try_state::<AppState>()
        .ok_or_else(|| {
            error!("App state not available");
            anyhow!("App state not available")
        })?;

    debug!("Querying transcript_settings table...");

    // Query the transcript settings from the database - get both provider and model
    let result: Option<(String, String)> = sqlx::query_as(
        "SELECT provider, model FROM transcript_settings WHERE id = '1'"
    )
    .fetch_optional(app_state.db_manager.pool())
    .await
    .map_err(|e| {
        error!("Failed to query transcript config: {}", e);
        anyhow!("Failed to query transcript config: {}", e)
    })?;

    match result {
        Some((provider, model)) => {
            info!("Found transcript config: provider={}, model={}", provider, model);

            // Check if provider is Whisper-based
            if provider == "localWhisper" || provider == "whisper" {
                Ok(model)
            } else {
                error!("Retranscription requires Whisper provider, but configured provider is: {}", provider);
                Err(anyhow!("Retranscription requires Whisper. Current provider '{}' does not support retranscription with language selection.", provider))
            }
        },
        None => {
            // Default to configured Whisper model if no config exists
            warn!("No transcript config found, using default model '{}'", DEFAULT_WHISPER_MODEL);
            Ok(DEFAULT_WHISPER_MODEL.to_string())
        }
    }
}

/// Get or initialize the Parakeet engine, auto-loading the model if needed
async fn get_or_init_parakeet<R: Runtime>(
    app: &AppHandle<R>,
    requested_model: Option<&str>,
) -> Result<Arc<ParakeetEngine>> {
    use crate::parakeet_engine::commands::PARAKEET_ENGINE;

    let engine = {
        let guard = PARAKEET_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().cloned()
    };

    match engine {
        Some(e) => {
            // Determine which model to use
            let target_model = match requested_model {
                Some(model) => model.to_string(),
                None => get_configured_parakeet_model(app).await?,
            };

            // Check if the correct model is already loaded
            let current_model = e.get_current_model().await;
            let needs_load = match &current_model {
                Some(loaded) => loaded != &target_model,
                None => true,
            };

            if needs_load {
                info!(
                    "Loading Parakeet model '{}' (current: {:?})",
                    target_model, current_model
                );

                // Discover available models first
                info!("Discovering available Parakeet models...");
                if let Err(discover_err) = e.discover_models().await {
                    warn!("Error during Parakeet model discovery (continuing anyway): {}", discover_err);
                }

                match e.load_model(&target_model).await {
                    Ok(_) => {
                        info!("Parakeet model '{}' loaded successfully", target_model);
                        Ok(e)
                    }
                    Err(load_err) => {
                        error!("Failed to load Parakeet model '{}': {}", target_model, load_err);
                        Err(anyhow!("Failed to load Parakeet model '{}': {}", target_model, load_err))
                    }
                }
            } else {
                info!("Parakeet model '{}' already loaded", target_model);
                Ok(e)
            }
        }
        None => Err(anyhow!("Parakeet engine not initialized")),
    }
}

/// Get the configured Parakeet model name from the database
async fn get_configured_parakeet_model<R: Runtime>(app: &AppHandle<R>) -> Result<String> {
    debug!("Getting configured Parakeet model from database...");

    let app_state = app
        .try_state::<AppState>()
        .ok_or_else(|| {
            error!("App state not available");
            anyhow!("App state not available")
        })?;

    // Query the transcript settings from the database
    let result: Option<(String, String)> = sqlx::query_as(
        "SELECT provider, model FROM transcript_settings WHERE id = '1'"
    )
    .fetch_optional(app_state.db_manager.pool())
    .await
    .map_err(|e| {
        error!("Failed to query transcript config: {}", e);
        anyhow!("Failed to query transcript config: {}", e)
    })?;

    match result {
        Some((provider, model)) => {
            info!("Found transcript config: provider={}, model={}", provider, model);

            if provider == "parakeet" {
                Ok(model)
            } else {
                // Default to configured Parakeet model
                warn!("Configured provider is not Parakeet, using default model");
                Ok(DEFAULT_PARAKEET_MODEL.to_string())
            }
        },
        None => {
            // Default to configured Parakeet model if no config exists
            warn!("No transcript config found, using default Parakeet model");
            Ok(DEFAULT_PARAKEET_MODEL.to_string())
        }
    }
}

/// Write or update metadata.json for retranscription (preserves existing fields, adds retranscribed_at)
/// `playback_echo_cancelled` only ever sets the playback flag; `false` leaves any existing value,
/// because this job did not touch `audio.mp4` (see echo_cancel::playback).
fn write_retranscription_metadata(
    folder: &Path,
    meeting_id: &str,
    duration_seconds: f64,
    audio_filename: &str,
    echo_cancellation: bool,
    playback_echo_cancelled: bool,
) -> Result<()> {
    let metadata_path = folder.join("metadata.json");
    let temp_path = folder.join(".metadata.json.tmp");
    let now = chrono::Utc::now().to_rfc3339();

    // Try to read existing metadata and update it
    let mut json = if metadata_path.exists() {
        let existing = std::fs::read_to_string(&metadata_path)?;
        let mut value: serde_json::Value = serde_json::from_str(&existing)?;
        if let Some(obj) = value.as_object_mut() {
            obj.insert("duration_seconds".to_string(), serde_json::json!(duration_seconds));
            obj.insert("retranscribed_at".to_string(), serde_json::json!(now));
            obj.insert("status".to_string(), serde_json::json!("completed"));
            obj.insert("transcript_file".to_string(), serde_json::json!("transcripts.json"));
            obj.remove("detected_summary_language");
            obj.insert("echo_cancellation".to_string(), serde_json::json!(echo_cancellation));
        }
        value
    } else {
        serde_json::json!({
            "version": "1.0",
            "meeting_id": meeting_id,
            "created_at": now,
            "completed_at": now,
            "retranscribed_at": now,
            "duration_seconds": duration_seconds,
            "audio_file": audio_filename,
            "transcript_file": "transcripts.json",
            "status": "completed",
            "source": "retranscription",
            "echo_cancellation": echo_cancellation
        })
    };
    if playback_echo_cancelled {
        if let Some(obj) = json.as_object_mut() {
            obj.insert(
                crate::audio::echo_cancel::playback::PLAYBACK_FLAG.to_string(),
                serde_json::json!(true),
            );
        }
    }

    let json_string = serde_json::to_string_pretty(&json)?;
    std::fs::write(&temp_path, &json_string)?;
    std::fs::rename(&temp_path, &metadata_path)?;

    info!("Wrote metadata.json to {}", metadata_path.display());
    Ok(())
}

// Tauri commands

/// Response when retranscription is started
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetranscriptionStarted {
    pub meeting_id: String,
    pub message: String,
}

// Start retranscription (Beta gated using configContext.betaFeatures)
#[tauri::command]
pub async fn start_retranscription_command<R: Runtime>(
    app: AppHandle<R>,
    meeting_id: String,
    meeting_folder_path: String,
    language: Option<String>,
    model: Option<String>,
    provider: Option<String>,
    vocabulary_terms: Option<String>,
    vocabulary_scope: Option<String>,
) -> Result<RetranscriptionStarted, String> {

    // Reserve before returning so duplicate requests and cancellation also see
    // jobs queued behind an offline diarization pass.
    let guard = RetranscriptionGuard::acquire(&meeting_id)?;

    let state = app
        .try_state::<AppState>()
        .ok_or_else(|| "Database not initialized".to_string())?;
    let pool = state.db_manager.pool();
    if let Some(terms) = vocabulary_terms
        .as_deref()
        .filter(|terms| !terms.trim().is_empty())
    {
        match vocabulary_scope.as_deref().unwrap_or("meeting") {
            "meeting" => {
                VocabularyRepository::add_meeting(pool, &meeting_id, terms).await?;
            }
            "global" => {
                VocabularyRepository::add_global(pool, terms).await?;
            }
            _ => return Err("Invalid vocabulary scope".to_string()),
        }
    }
    let vocabulary = VocabularyRepository::get_effective(pool, Some(&meeting_id))
        .await
        .map_err(|error| error.to_string())?;

    // Clone values for the spawned task
    let meeting_id_clone = meeting_id.clone();

    // Spawn the retranscription in a background task
    tauri::async_runtime::spawn(async move {
        let _operation_guard = crate::diarization::operation_guard().await;
        let result = start_retranscription(
            guard,
            app,
            meeting_id_clone,
            meeting_folder_path,
            language,
            model,
            provider,
            vocabulary,
        )
        .await;

        // Errors are already emitted as events in start_retranscription
        // so we just log here for debugging
        if let Err(e) = result {
            error!("Retranscription failed: {}", e);
        }
    });

    Ok(RetranscriptionStarted {
        meeting_id,
        message: "Retranscription started".to_string(),
    })
}

#[tauri::command]
pub async fn cancel_retranscription_command(meeting_id: Option<String>) -> Result<(), String> {
    let owner = RETRANSCRIPTION_MEETING.lock().unwrap();
    if let Some(expected) = meeting_id.as_deref() {
        if owner.as_deref() != Some(expected) {
            return Err("This meeting has no active retranscription".into());
        }
    }
    if !is_retranscription_in_progress() {
        return Err("No retranscription in progress".to_string());
    }
    cancel_retranscription();
    Ok(())
}

#[tauri::command]
pub async fn is_retranscription_in_progress_command(meeting_id: Option<String>) -> bool {
    match meeting_id {
        Some(expected) => RETRANSCRIPTION_MEETING.lock().unwrap().as_deref() == Some(expected.as_str()),
        None => is_retranscription_in_progress(),
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn stale_meeting_cancellation_cannot_cancel_another_job() {
        let guard = super::RetranscriptionGuard::acquire("meeting-b").unwrap();
        assert!(super::cancel_retranscription_command(Some("meeting-a".into())).await.is_err());
        assert!(!super::RETRANSCRIPTION_CANCELLED.load(std::sync::atomic::Ordering::SeqCst));
        super::cancel_retranscription_command(Some("meeting-b".into())).await.unwrap();
        assert!(super::RETRANSCRIPTION_CANCELLED.load(std::sync::atomic::Ordering::SeqCst));
        drop(guard);
        assert!(super::RETRANSCRIPTION_MEETING.lock().unwrap().is_none());
        super::RETRANSCRIPTION_CANCELLED.store(false, std::sync::atomic::Ordering::SeqCst);
    }
    use super::*;

    #[test]
    fn retranscription_repairs_duration_and_preserves_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata.json");
        std::fs::write(&path, serde_json::to_vec(&serde_json::json!({
            "meeting_id":"original", "duration_seconds":2.5,
            "audio_file":"voice.m4a", "summary_language":"fr",
            "detected_summary_language":"en", "custom_field":"keep"
        })).unwrap()).unwrap();
        write_retranscription_metadata(dir.path(), "ignored", 5.16, "voice.m4a", false, false).unwrap();
        let result: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(result["duration_seconds"], 5.16);
        assert_eq!(result["meeting_id"], "original");
        assert_eq!(result["summary_language"], "fr");
        assert_eq!(result["custom_field"], "keep");
        assert!(result.get("detected_summary_language").is_none());
    }

    fn test_recording_start() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-08-30T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn test_create_transcript_segments_empty() {
        let transcripts: Vec<(String, f64, f64)> = vec![];
        let segments = create_transcript_segments(&transcripts, test_recording_start()).unwrap();
        assert!(segments.is_empty());
    }

    #[test]
    fn test_create_transcript_segments_single() {
        let transcripts = vec![
            ("Hello world".to_string(), 0.0, 1500.0), // 0-1.5 seconds
        ];
        let segments = create_transcript_segments(&transcripts, test_recording_start()).unwrap();

        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].text, "Hello world");
        assert_eq!(segments[0].audio_start_time, Some(0.0));
        assert_eq!(segments[0].audio_end_time, Some(1.5));
        assert_eq!(segments[0].duration, Some(1.5));
        assert_eq!(segments[0].timestamp, "2026-08-30T12:00:00.000Z");
    }

    #[test]
    fn test_create_transcript_segments_multiple() {
        let transcripts = vec![
            ("First segment".to_string(), 0.0, 2000.0),      // 0-2 seconds
            ("Second segment".to_string(), 3000.0, 5000.0),  // 3-5 seconds
            ("Third segment".to_string(), 6500.0, 8000.0),   // 6.5-8 seconds
        ];
        let segments = create_transcript_segments(&transcripts, test_recording_start()).unwrap();

        assert_eq!(segments.len(), 3);

        // First segment
        assert_eq!(segments[0].text, "First segment");
        assert_eq!(segments[0].audio_start_time, Some(0.0));
        assert_eq!(segments[0].audio_end_time, Some(2.0));
        assert_eq!(segments[0].duration, Some(2.0));

        // Second segment
        assert_eq!(segments[1].text, "Second segment");
        assert_eq!(segments[1].audio_start_time, Some(3.0));
        assert_eq!(segments[1].audio_end_time, Some(5.0));
        assert_eq!(segments[1].duration, Some(2.0));

        // Third segment
        assert_eq!(segments[2].text, "Third segment");
        assert_eq!(segments[2].audio_start_time, Some(6.5));
        assert_eq!(segments[2].audio_end_time, Some(8.0));
        assert_eq!(segments[2].duration, Some(1.5));
        assert_eq!(segments[2].timestamp, "2026-08-30T12:00:06.500Z");
    }

    #[test]
    fn test_create_transcript_segments_trims_whitespace() {
        let transcripts = vec![
            ("  Hello with spaces  ".to_string(), 0.0, 1000.0),
        ];
        let segments = create_transcript_segments(&transcripts, test_recording_start()).unwrap();

        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].text, "Hello with spaces");
    }

    #[test]
    fn test_create_transcript_segments_generates_unique_ids() {
        let transcripts = vec![
            ("Segment one".to_string(), 0.0, 1000.0),
            ("Segment two".to_string(), 1000.0, 2000.0),
        ];
        let segments = create_transcript_segments(&transcripts, test_recording_start()).unwrap();

        assert_eq!(segments.len(), 2);
        assert_ne!(segments[0].id, segments[1].id);
        assert!(segments[0].id.starts_with("transcript-"));
        assert!(segments[1].id.starts_with("transcript-"));
    }

    #[test]
    fn test_cancellation_flag() {
        // Reset flag to known state
        RETRANSCRIPTION_CANCELLED.store(false, Ordering::SeqCst);
        RETRANSCRIPTION_IN_PROGRESS.store(false, Ordering::SeqCst);

        assert!(!is_retranscription_in_progress());

        // Test cancellation
        cancel_retranscription();
        assert!(RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst));

        // Reset for other tests
        RETRANSCRIPTION_CANCELLED.store(false, Ordering::SeqCst);
    }

    #[test]
    fn test_vad_redemption_time_constant() {
        // Batch processing uses 2000ms to bridge natural pauses in full-file VAD
        assert_eq!(VAD_REDEMPTION_TIME_MS, 2000);
    }

    #[test]
    fn test_find_audio_file_common_candidates() {
        let dir = tempfile::tempdir().unwrap();

        // No audio file → error
        assert!(find_audio_file(dir.path()).is_err());

        // Create audio.mp4 — should be found first
        std::fs::write(dir.path().join("audio.mp4"), b"fake").unwrap();
        let found = find_audio_file(dir.path()).unwrap();
        assert_eq!(found.file_name().unwrap(), "audio.mp4");
    }

    #[test]
    fn dual_track_sources_preserve_deterministic_speaker_hints() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("mic.mp4"), b"mic").unwrap();
        std::fs::write(dir.path().join("system.mp4"), b"system").unwrap();
        let fallback = dir.path().join("audio.mp4");
        let sources = find_retranscription_sources(dir.path(), &fallback, false);

        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].speaker_hint, Some("You"));
        assert_eq!(sources[1].speaker_hint, Some("Guest"));
    }

    #[test]
    fn echo_reference_only_for_mic_when_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let fallback = dir.path().join("audio.mp4");
        std::fs::write(dir.path().join("mic.mp4"), b"mic").unwrap();
        std::fs::write(dir.path().join("system.mp4"), b"system").unwrap();

        let on = find_retranscription_sources(dir.path(), &fallback, true);
        assert_eq!(on[0].echo_reference, Some(dir.path().join("system.mp4")));
        assert_eq!(on[1].echo_reference, None);

        let off = find_retranscription_sources(dir.path(), &fallback, false);
        assert!(off.iter().all(|s| s.echo_reference.is_none()));

        let only_mic = tempfile::tempdir().unwrap();
        std::fs::write(only_mic.path().join("mic.mp4"), b"mic").unwrap();
        let mixed = find_retranscription_sources(only_mic.path(), &fallback, true);
        assert_eq!(mixed.len(), 1);
        assert_eq!(mixed[0].echo_reference, None);
    }

    #[test]
    fn retranscription_metadata_records_echo_flag() {
        for flag in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("metadata.json");
            std::fs::write(&path, br#"{"meeting_id":"m","custom_field":"keep","echo_cancellation":false}"#).unwrap();
            write_retranscription_metadata(dir.path(), "x", 1.0, "a.mp4", flag, false).unwrap();
            let v: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            assert_eq!(v["echo_cancellation"], flag);
            assert_eq!(v["custom_field"], "keep");
        }
        let dir = tempfile::tempdir().unwrap();
        write_retranscription_metadata(dir.path(), "x", 1.0, "a.mp4", true, false).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.path().join("metadata.json")).unwrap()).unwrap();
        assert_eq!(v["echo_cancellation"], true);
        assert!(v.get("playback_echo_cancelled").is_none());
    }

    #[test]
    fn retranscription_metadata_sets_playback_flag_only_on_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata.json");
        std::fs::write(&path, br#"{"meeting_id":"m"}"#).unwrap();
        let read = || -> serde_json::Value { serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap() };
        write_retranscription_metadata(dir.path(), "x", 1.0, "audio.mp4", true, true).unwrap();
        assert_eq!(read()["playback_echo_cancelled"], true);
        // A later job with the setting off leaves the cleaned playback recorded as cleaned.
        write_retranscription_metadata(dir.path(), "x", 1.0, "audio.mp4", false, false).unwrap();
        assert_eq!(read()["playback_echo_cancelled"], true);
        assert_eq!(read()["echo_cancellation"], false);
    }

    #[test]
    fn mixed_source_has_no_speaker_hint() {
        let dir = tempfile::tempdir().unwrap();
        let fallback = dir.path().join("audio.mp4");
        let sources = find_retranscription_sources(dir.path(), &fallback, false);

        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].speaker_hint, None);
    }

    #[test]
    fn source_hints_stay_aligned_with_successful_transcripts() {
        let transcripts = vec![
            ("Hello one two three".to_string(), 14_970.0, 18_880.0),
            ("Remote speech".to_string(), 16_770.0, 26_980.0),
        ];
        let segments = create_source_labeled_segments(
            &transcripts,
            &[Some("You"), Some("Guest")],
            test_recording_start(),
        )
        .unwrap();

        assert_eq!(segments[0].speaker.as_deref(), Some("You"));
        assert_eq!(segments[1].speaker.as_deref(), Some("Guest"));
        assert_eq!(segments[0].audio_start_time, Some(14.97));
        assert_eq!(segments[0].timestamp, "2026-08-30T12:00:14.970Z");
    }

    #[test]
    fn speaker_hints_map_to_capture_tracks() {
        assert_eq!(track_for_hint(Some("You")), Some(SourceTrack::Mic));
        assert_eq!(track_for_hint(Some("Guest")), Some(SourceTrack::System));
        assert_eq!(track_for_hint(None), None);
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("mic.mp4"), b"mic").unwrap();
        std::fs::write(dir.path().join("system.mp4"), b"system").unwrap();
        let sources = find_retranscription_sources(dir.path(), &dir.path().join("audio.mp4"), false);
        let tracks: Vec<_> = sources.iter().map(|s| track_for_hint(s.speaker_hint)).collect();
        assert_eq!(tracks, vec![Some(SourceTrack::Mic), Some(SourceTrack::System)]);
    }

    #[test]
    fn labeled_segments_carry_their_track_and_reject_misaligned_hints() {
        let transcripts = vec![
            ("Local".to_string(), 0.0, 1_000.0),
            ("Remote".to_string(), 1_000.0, 2_000.0),
            ("Mixed".to_string(), 2_000.0, 3_000.0),
        ];
        let segments = create_source_labeled_segments(
            &transcripts,
            &[Some("You"), Some("Guest"), None],
            test_recording_start(),
        )
        .unwrap();
        let sources: Vec<_> = segments.iter().map(|s| s.source_type.as_deref()).collect();
        assert_eq!(sources, vec![Some("mic"), Some("system"), None]);

        // A length mismatch is an error before any row is deleted, not a silent drop.
        assert!(create_source_labeled_segments(&transcripts, &[Some("You")], test_recording_start()).is_err());
    }

    fn manual(start: f64, end: f64, name: &str, track: Option<SourceTrack>) -> ManualNameRange {
        ManualNameRange { start, end, name: name.to_string(), track }
    }

    #[test]
    fn manual_names_overlay_only_onto_the_same_track() {
        let ranges = vec![
            manual(0.0, 4.0, "Bob", Some(SourceTrack::Mic)),
            manual(0.0, 4.0, "Alice", Some(SourceTrack::System)),
            manual(10.0, 14.0, "Carol", None),
        ];
        // A mic segment takes only names from mic rows.
        assert_eq!(manual_name_for(Some(SourceTrack::Mic), 0.0, 4.0, &ranges).as_deref(), Some("Bob"));
        assert_eq!(manual_name_for(Some(SourceTrack::Mic), 10.0, 14.0, &ranges), None);
        // A system segment takes names from system or unknown-source rows.
        assert_eq!(manual_name_for(Some(SourceTrack::System), 0.0, 4.0, &ranges).as_deref(), Some("Alice"));
        assert_eq!(manual_name_for(Some(SourceTrack::System), 10.0, 14.0, &ranges).as_deref(), Some("Carol"));
        // A mixed-audio segment (no track) keeps the old any-range behaviour.
        assert_eq!(manual_name_for(None, 10.0, 14.0, &ranges).as_deref(), Some("Carol"));
        // Bad timing or a negligible overlap names nothing.
        assert_eq!(manual_name_for(Some(SourceTrack::Mic), 4.0, 4.0, &ranges), None);
        assert_eq!(manual_name_for(Some(SourceTrack::Mic), 3.98, 6.0, &ranges), None);
    }

    #[test]
    fn overlay_keeps_hint_labels_where_no_name_applies() {
        let transcripts = vec![
            ("Local".to_string(), 0.0, 4_000.0),
            ("Remote".to_string(), 0.0, 4_000.0),
        ];
        let mut segments = create_source_labeled_segments(
            &transcripts,
            &[Some("You"), Some("Guest")],
            test_recording_start(),
        )
        .unwrap();
        apply_manual_names(&mut segments, &[manual(0.0, 4.0, "Bob", Some(SourceTrack::Mic))]);
        let labels: Vec<_> = segments.iter().map(|s| s.speaker.as_deref()).collect();
        assert_eq!(labels, vec![Some("Bob"), Some("Guest")]);
        // Provenance is untouched by the overlay.
        assert_eq!(segments[0].source_type.as_deref(), Some("mic"));
    }

    #[test]
    fn retained_tracks_are_transcribed_separately() {
        let dir = tempfile::tempdir().unwrap();
        let fallback = dir.path().join("audio.mp4");
        std::fs::write(&fallback, b"mixed").unwrap();
        std::fs::write(dir.path().join("mic.mp4"), b"mic").unwrap();
        std::fs::write(dir.path().join("system.mp4"), b"system").unwrap();

        let sources = find_retranscription_sources(dir.path(), &fallback, false);

        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].label, "microphone");
        assert_eq!(sources[0].positive_threshold, 0.20);
        assert_eq!(sources[0].negative_threshold, 0.10);
        assert_eq!(sources[1].label, "system audio");
    }

    #[test]
    fn old_recordings_fall_back_to_mixed_audio() {
        let dir = tempfile::tempdir().unwrap();
        let fallback = dir.path().join("audio.mp4");
        std::fs::write(&fallback, b"mixed").unwrap();

        let sources = find_retranscription_sources(dir.path(), &fallback, false);

        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].label, "mixed audio");
        assert_eq!(sources[0].path, fallback);
    }

    #[test]
    fn incomplete_retained_tracks_fall_back_to_mixed_audio() {
        let dir = tempfile::tempdir().unwrap();
        let fallback = dir.path().join("audio.mp4");
        std::fs::write(&fallback, b"mixed").unwrap();
        std::fs::write(dir.path().join("mic.mp4"), b"mic").unwrap();

        let sources = find_retranscription_sources(dir.path(), &fallback, false);

        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].label, "mixed audio");
        assert_eq!(sources[0].path, fallback);
    }

    #[test]
    fn test_find_audio_file_non_mp4_extensions() {
        let dir = tempfile::tempdir().unwrap();

        // Create audio.wav (imported as .wav, not .mp4)
        std::fs::write(dir.path().join("audio.wav"), b"fake").unwrap();
        let found = find_audio_file(dir.path()).unwrap();
        assert_eq!(found.file_name().unwrap(), "audio.wav");
    }

    #[test]
    fn test_find_audio_file_fallback_scan() {
        let dir = tempfile::tempdir().unwrap();

        // Create a file with an audio extension but non-standard name
        std::fs::write(dir.path().join("my_recording.flac"), b"fake").unwrap();
        // Also add a non-audio file that should be ignored
        std::fs::write(dir.path().join("notes.txt"), b"text").unwrap();

        let found = find_audio_file(dir.path()).unwrap();
        assert_eq!(found.file_name().unwrap(), "my_recording.flac");
    }

    #[test]
    fn test_find_audio_file_priority_order() {
        let dir = tempfile::tempdir().unwrap();

        // Create both audio.m4a and audio.mp4 — mp4 should win (listed first in candidates)
        std::fs::write(dir.path().join("audio.m4a"), b"fake").unwrap();
        std::fs::write(dir.path().join("audio.mp4"), b"fake").unwrap();
        let found = find_audio_file(dir.path()).unwrap();
        assert_eq!(found.file_name().unwrap(), "audio.mp4");
    }

    #[test]
    fn test_find_audio_file_empty_folder() {
        let dir = tempfile::tempdir().unwrap();
        let result = find_audio_file(dir.path());
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("No audio file found"));
    }

    #[test]
    fn test_find_audio_file_nonexistent_folder() {
        let result = find_audio_file(Path::new("/nonexistent/path/12345"));
        assert!(result.is_err());
    }

    #[test]
    fn test_audio_extensions_constant() {
        // Verify all expected formats are covered
        assert!(AUDIO_EXTENSIONS.contains(&"mp4"));
        assert!(AUDIO_EXTENSIONS.contains(&"m4a"));
        assert!(AUDIO_EXTENSIONS.contains(&"wav"));
        assert!(AUDIO_EXTENSIONS.contains(&"mp3"));
        assert!(AUDIO_EXTENSIONS.contains(&"flac"));
        assert!(AUDIO_EXTENSIONS.contains(&"ogg"));
        assert!(AUDIO_EXTENSIONS.contains(&"aac"));
        // FFmpeg-backed formats
        assert!(AUDIO_EXTENSIONS.contains(&"mkv"));
        assert!(AUDIO_EXTENSIONS.contains(&"webm"));
        assert!(AUDIO_EXTENSIONS.contains(&"wma"));
        // Non-audio formats
        assert!(!AUDIO_EXTENSIONS.contains(&"txt"));
        assert!(!AUDIO_EXTENSIONS.contains(&"pdf"));
    }

    #[tokio::test]
    async fn retranscription_replaces_slots_prunes_voices_and_keeps_named_people() {
        use crate::database::repositories::voices::test_support::*;
        let pool = migrated_pool().await;
        add_meeting(&pool, "m1").await;
        add_person(&pool, "p1", "Alice").await;
        add_line(&pool, "m1", "old1", "Alice", Some("system")).await;
        add_line(&pool, "m1", "old2", "Speaker 2", Some("system")).await;
        add_line(&pool, "m1", "old3", "Speaker 3", Some("system")).await;
        crate::database::repositories::person::PeopleRepository::rename_meeting_speaker(&pool, "m1", "Speaker 3", "Speaker 2").await.unwrap();
        sqlx::query("UPDATE meeting_voices SET person_id = 'p1' WHERE label = 'Alice'").execute(&pool).await.unwrap();

        let segment = |id: &str, speaker: &str, source: &str| crate::api::TranscriptSegment {
            id: id.into(),
            text: "new".into(),
            timestamp: "2026-09-27T00:00:00Z".into(),
            audio_start_time: Some(0.0),
            audio_end_time: Some(1.0),
            duration: Some(1.0),
            speaker: Some(speaker.into()),
            source_type: Some(source.into()),
            sequence_id: None,
        };
        let mut tx = pool.begin().await.unwrap();
        replace_meeting_transcripts(
            &mut tx,
            "m1",
            &[segment("n1", "You", "mic"), segment("n2", "Speaker 3", "system")],
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let slots_for_old: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM transcript_voices WHERE transcript_id LIKE 'old%'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(slots_for_old, 0);
        // Speaker 3 was merged away before; it has lines again, so it shows itself.
        assert_eq!(speaker(&pool, "n2").await.as_deref(), Some("Speaker 3"));
        let labels: Vec<(String, Option<String>)> = sqlx::query_as("SELECT label, person_id FROM meeting_voices ORDER BY label")
            .fetch_all(&pool)
            .await
            .unwrap();
        // Alice has no lines but keeps her contact; the unused Speaker 2 is gone.
        assert_eq!(
            labels,
            vec![
                ("Alice".to_string(), Some("p1".to_string())),
                ("Speaker 3".to_string(), None),
                ("You".to_string(), None),
            ]
        );
        assert_cache_consistent(&pool).await;
    }
}
