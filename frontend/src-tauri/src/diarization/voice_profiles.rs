//! Opt-in WeSpeaker voice profiles for named people. A profile is enrolled only
//! from user-labeled, non-overlapping system-track turns; anonymous diarization
//! channel numbers are never treated as durable identities.
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::sync::Mutex;
use std::collections::HashMap;
use sqlx::SqlitePool;

use super::models::DiarizationModels;
use super::source_tracks::SourceTrack;
use crate::database::repositories::voices::{live_person_voices_cte, LiveScope};

const MODEL: &str = "wespeaker-resnet34-LM/lda-128";
const MATCH_THRESHOLD: f32 = 0.80;
const MATCH_MARGIN: f32 = 0.08;
const MAX_PROFILES: usize = 50;
/// Clear turns learned from one meeting, spread across it.
const LEARN_TURNS: usize = 20;
/// Turns compared per voice when matching during diarization.
const MATCH_TURNS: usize = 8;
/// Meetings a voice is learned from; the oldest share drops off first.
const MAX_SOURCES: usize = 12;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VoiceProfile {
    pub person_id: String,
    pub name: String,
    pub embedding: Vec<f32>,
    pub samples: u32,
    pub model: String,
    /// Each meeting's share of the voice, so learning from a meeting again
    /// replaces its share instead of counting it twice. A profile saved before
    /// shares were kept has none, and counts as one earlier share.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<VoiceSource>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VoiceSource {
    /// Empty for the share of a profile saved before shares were kept.
    pub meeting_id: String,
    /// Sum of the meeting's turn embeddings.
    pub sum: Vec<f32>,
    pub turns: u32,
}

#[derive(Clone, Debug, Serialize)]
pub struct VoiceProfileInfo {
    pub person_id: String,
    pub name: String,
    pub samples: u32,
    /// Meetings the voice was learned from.
    pub meetings: u32,
}

impl VoiceProfile {
    fn info(&self) -> VoiceProfileInfo {
        VoiceProfileInfo {
            person_id: self.person_id.clone(),
            name: self.name.clone(),
            samples: self.samples,
            meetings: self.sources.len().max(1) as u32,
        }
    }

    /// The meeting shares the voice was built from.
    fn shares(&self) -> Vec<VoiceSource> {
        if !self.sources.is_empty() {
            return self.sources.clone();
        }
        vec![VoiceSource {
            meeting_id: String::new(),
            sum: self.embedding.iter().map(|value| value * self.samples as f32).collect(),
            turns: self.samples,
        }]
    }
}

/// Up to `count` items, evenly spaced from first to last, so a long meeting
/// is learned from all of it rather than its opening minutes.
fn spread<T: Copy>(items: &[T], count: usize) -> Vec<T> {
    if items.len() <= count {
        return items.to_vec();
    }
    (0..count).map(|index| items[index * items.len() / count]).collect()
}

fn share_of(meeting_id: &str, vectors: &[Vec<f32>]) -> VoiceSource {
    let mut sum = vec![0.0f32; 128];
    for vector in vectors {
        for (target, value) in sum.iter_mut().zip(vector) { *target += *value; }
    }
    VoiceSource { meeting_id: meeting_id.to_string(), sum, turns: vectors.len() as u32 }
}

/// Adds shares to a voice's earlier ones. A meeting learned again replaces
/// its earlier share; past `MAX_SOURCES`, the oldest shares drop off.
fn merge_shares(mut earlier: Vec<VoiceSource>, added: Vec<VoiceSource>) -> Vec<VoiceSource> {
    for share in added {
        if !share.meeting_id.is_empty() {
            earlier.retain(|existing| existing.meeting_id != share.meeting_id);
        }
        earlier.push(share);
    }
    if earlier.len() > MAX_SOURCES {
        let extra = earlier.len() - MAX_SOURCES;
        earlier.drain(..extra);
    }
    earlier
}

/// A voice is the direction of the mean of every turn it was learned from.
fn build_profile(person_id: String, name: String, sources: Vec<VoiceSource>) -> Result<VoiceProfile> {
    let turns: u32 = sources.iter().map(|source| source.turns).sum();
    if turns < 2 {
        bail!("{name} needs at least two clear turns of 2 to 15 seconds, with nobody talking over them.");
    }
    let mut embedding = vec![0.0f32; 128];
    for source in sources.iter().filter(|source| source.sum.len() == 128) {
        for (target, value) in embedding.iter_mut().zip(&source.sum) { *target += *value; }
    }
    let norm = embedding.iter().map(|value| value * value).sum::<f32>().sqrt();
    if norm <= 1e-6 { bail!("Voice embedding is empty"); }
    for value in &mut embedding { *value /= norm; }
    Ok(VoiceProfile { person_id, name, embedding, samples: turns, model: MODEL.into(), sources })
}

fn path() -> PathBuf {
    crate::paths::install_data_root().join("voice_profiles.json")
}

fn enabled_path() -> PathBuf {
    crate::paths::install_data_root().join("voice_profiles_enabled.txt")
}

static ENABLED: OnceLock<AtomicBool> = OnceLock::new();
static PROFILE_WRITE: Mutex<()> = Mutex::new(());
static LIVE_MATCHER: Mutex<Option<LiveMatcher>> = Mutex::new(None);

struct LiveMatcher {
    models: DiarizationModels,
    profiles: Vec<VoiceProfile>,
    names: HashMap<String, String>,
}

/// Identity matching supplements Nemotron's meeting-local channels; it does not
/// run a second diarization engine or infer a name from the channel number.
pub fn start_live_matcher() -> Result<()> {
    let mut guard = LIVE_MATCHER.lock().map_err(|_| anyhow::anyhow!("Live profile lock poisoned"))?;
    *guard = None;
    let profiles = load_for_matching()?;
    if profiles.is_empty() { return Ok(()); }
    let models = DiarizationModels::load(&super::diarization_model_dir())?;
    *guard = Some(LiveMatcher { models, profiles, names: HashMap::new() });
    Ok(())
}

pub fn stop_live_matcher() {
    if let Ok(mut guard) = LIVE_MATCHER.lock() { *guard = None; }
}

/// Called on a blocking ASR worker, never on the capture thread.
pub fn name_live_nemotron_turn(label: &str, samples: &[f32]) -> Option<String> {
    if !label.starts_with("Speaker ") { return None; }
    let mut guard = LIVE_MATCHER.lock().ok()?;
    let matcher = guard.as_mut()?;
    // Short VAD fragments are poor enrollment comparisons. A verified earlier
    // match for this meeting-local channel can still label them.
    if samples.len() >= 32_000 && samples.len() <= 240_000 {
        if let Ok(embedding) = matcher.models.embed(samples) {
            if let Some(profile) = best_match(&embedding, &matcher.profiles) {
                matcher.names.insert(label.to_string(), profile.name.clone());
            }
        }
    }
    matcher.names.get(label).cloned()
}

/// Compare clean, non-overlapping system-track turns for each diarized remote
/// channel. The caller keeps all unnamed channels and original timestamps.
pub fn match_offline_speakers(track: &Path, segments: &[super::DiarizationSegment]) -> Result<HashMap<usize, String>> {
    if load_for_matching()?.is_empty() { return Ok(HashMap::new()); }
    names_for_embeddings(&cluster_embeddings(track, segments)?)
}

/// Embeds up to `MATCH_TURNS` clean windows per speaker of one track. Segments
/// overlapped by another speaker of the same track are skipped; long ones are
/// cut into windows (see `source_tracks::embedding_windows`).
pub fn cluster_embeddings(track: &Path, segments: &[super::DiarizationSegment]) -> Result<HashMap<usize, Vec<Vec<f32>>>> {
    let audio = crate::audio::decoder::decode_audio_file(track)?.to_whisper_format();
    let mut models = DiarizationModels::load(&super::diarization_model_dir())?;
    let mut vectors: HashMap<usize, Vec<Vec<f32>>> = HashMap::new();
    for segment in segments {
        // Cross-track overlap does not contaminate the separate file. Only
        // another channel on the same track makes it unsafe.
        let overlapped = segments.iter().any(|other| other.speaker != segment.speaker
            && other.start < segment.end && other.end > segment.start);
        if overlapped { continue; }
        for (start, end) in super::source_tracks::embedding_windows(segment.start, segment.end) {
            let entries = vectors.entry(segment.speaker).or_default();
            if entries.len() >= MATCH_TURNS { break; }
            let first = (start * 16_000.0) as usize;
            let last = (end * 16_000.0) as usize;
            if first >= last || last > audio.len() { continue; }
            if let Ok(vector) = models.embed(&audio[first..last]) {
                if vector.len() == 128 { entries.push(vector); }
            }
        }
    }
    Ok(vectors)
}

/// Names each speaker whose mean embedding matches a stored profile; speakers
/// with fewer than two vectors are too uncertain to name.
pub fn names_for_embeddings(embeddings: &HashMap<usize, Vec<Vec<f32>>>) -> Result<HashMap<usize, String>> {
    let profiles = load_for_matching()?;
    let mut names = HashMap::new();
    if profiles.is_empty() { return Ok(names); }
    for (speaker, samples) in embeddings {
        if samples.len() < 2 { continue; }
        let mut mean = vec![0.0f32; 128];
        for vector in samples {
            for (target, value) in mean.iter_mut().zip(vector) { *target += *value; }
        }
        if let Some(profile) = best_match(&mean, &profiles) {
            names.insert(*speaker, profile.name.clone());
        }
    }
    Ok(names)
}

fn enabled_flag() -> &'static AtomicBool {
    ENABLED.get_or_init(|| {
        let value = std::fs::read_to_string(enabled_path())
            .map(|text| text.trim() == "true")
            .unwrap_or(false);
        AtomicBool::new(value)
    })
}

pub fn enabled() -> bool {
    enabled_flag().load(Ordering::Relaxed)
}

#[tauri::command]
pub fn get_voice_profiles_enabled() -> bool {
    enabled()
}

#[tauri::command]
pub fn set_voice_profiles_enabled(value: bool) -> Result<(), String> {
    let file = enabled_path();
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    std::fs::write(file, if value { "true" } else { "false" })
        .map_err(|error| error.to_string())?;
    enabled_flag().store(value, Ordering::Relaxed);
    Ok(())
}

fn load() -> Result<Vec<VoiceProfile>> {
    let bytes = match std::fs::read(path()) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    serde_json::from_slice(&bytes).context("Voice profile data is invalid")
}

fn save(profiles: &[VoiceProfile]) -> Result<()> {
    let file = path();
    if let Some(parent) = file.parent() { std::fs::create_dir_all(parent)?; }
    let temp = file.with_extension("json.tmp");
    let backup = file.with_extension("json.bak");
    std::fs::write(&temp, serde_json::to_vec_pretty(profiles)?)?;
    if file.exists() {
        if backup.exists() { std::fs::remove_file(&backup)?; }
        std::fs::rename(&file, &backup)?;
    }
    if let Err(error) = std::fs::rename(&temp, &file) {
        if backup.exists() { let _ = std::fs::rename(&backup, &file); }
        return Err(error.into());
    }
    if backup.exists() { let _ = std::fs::remove_file(backup); }
    Ok(())
}

pub fn load_for_matching() -> Result<Vec<VoiceProfile>> {
    if !enabled() { return Ok(Vec::new()); }
    let _guard = PROFILE_WRITE.lock().map_err(|_| anyhow::anyhow!("Voice profile lock poisoned"))?;
    Ok(load()?.into_iter().filter(|profile| profile.model == MODEL && profile.embedding.len() == 128).collect())
}

pub fn active_person_links() -> Vec<(String, String)> {
    load_for_matching().unwrap_or_default().into_iter()
        .map(|profile| (profile.name, profile.person_id)).collect()
}

fn similarity(a: &[f32], b: &[f32]) -> Option<f32> {
    if a.len() != 128 || b.len() != 128 { return None; }
    let dot = a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
    let na = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    (na > 1e-6 && nb > 1e-6).then_some(dot / (na * nb))
}

pub fn best_match<'a>(embedding: &[f32], profiles: &'a [VoiceProfile]) -> Option<&'a VoiceProfile> {
    let mut ranked: Vec<(f32, &VoiceProfile)> = profiles.iter()
        .filter_map(|profile| similarity(embedding, &profile.embedding).map(|score| (score, profile)))
        .collect();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
    let (score, profile) = *ranked.first()?;
    let runner_up = ranked.get(1).map(|entry| entry.0).unwrap_or(-1.0);
    (score >= MATCH_THRESHOLD && score - runner_up >= MATCH_MARGIN).then_some(profile)
}

/// Why a voice could not be learned. `Unavailable` holds for every meeting
/// (the feature is off, the models are missing, the list is full), so there
/// is no point trying another one.
enum EnrollError {
    Unavailable(String),
    Meeting(String),
}

impl From<EnrollError> for String {
    fn from(error: EnrollError) -> Self {
        match error {
            EnrollError::Unavailable(message) | EnrollError::Meeting(message) => message,
        }
    }
}

/// Embeds up to `LEARN_TURNS` clean turns from one meeting track (`mic.mp4` or `system.mp4`).
fn embed_turns(track: &Path, turns: &[(f64, f64)]) -> Result<Vec<Vec<f32>>> {
    let audio = crate::audio::decoder::decode_audio_file(track)?.to_whisper_format();
    let mut models = DiarizationModels::load(&super::diarization_model_dir())?;
    let mut vectors = Vec::new();
    for &(start, end) in turns.iter().take(LEARN_TURNS) {
        let first = (start * 16_000.0) as usize;
        let last = (end * 16_000.0) as usize;
        if first >= last || last > audio.len() { continue; }
        if let Ok(vector) = models.embed(&audio[first..last]) {
            if vector.len() == 128 { vectors.push(vector); }
        }
    }
    Ok(vectors)
}

/// A saved transcript row as voice learning sees it. Seconds from the
/// recording start; `track` is the row's capture track, with unknown
/// provenance counted as system audio.
struct LearnRow {
    label: String,
    start: Option<f64>,
    end: Option<f64>,
    track: SourceTrack,
}

fn timed(row: &LearnRow) -> Option<(f64, f64)> {
    let (start, end) = (row.start?, row.end?);
    (start.is_finite() && end.is_finite() && end > start).then_some((start, end))
}

/// Which recorded file holds `speaker`'s voice: the track with more of their
/// labelled speech. A tie (including no timed rows) keeps the call audio, which
/// is where named voices lived before the microphone was diarized.
fn learning_track(rows: &[LearnRow], speaker: &str) -> SourceTrack {
    let mut mic = 0.0;
    let mut system = 0.0;
    for row in rows.iter().filter(|row| row.label == speaker) {
        if let Some((start, end)) = timed(row) {
            match row.track {
                SourceTrack::Mic => mic += end - start,
                SourceTrack::System => system += end - start,
            }
        }
    }
    if mic > system { SourceTrack::Mic } else { SourceTrack::System }
}

/// `speaker`'s turns of 2 to 15 s on `track` with nobody else talking on the
/// same track. Speech on the other file is not in the audio being embedded, so
/// it does not spoil a turn.
fn clear_turns(rows: &[LearnRow], speaker: &str, track: SourceTrack) -> Vec<(f64, f64)> {
    let on_track = || rows.iter().filter(move |row| row.track == track);
    let others: Vec<(f64, f64)> = on_track().filter(|row| row.label != speaker).filter_map(timed).collect();
    on_track()
        .filter(|row| row.label == speaker)
        .filter_map(timed)
        .filter(|(start, end)| *start >= 0.0 && end - start >= 2.0 && end - start <= 15.0)
        .filter(|(start, end)| !others.iter().any(|(other_start, other_end)| other_start < end && other_end > start))
        .collect()
}

/// The live person-linked voice a name resolves to in a meeting, as
/// (voice id, contact id, contact name). Follows merges, so a merged-away
/// label finds nothing, and a voice without lines is not "on the call".
async fn person_voice(
    pool: &SqlitePool,
    meeting_id: &str,
    label: &str,
) -> Result<Option<(String, String, String)>, sqlx::Error> {
    sqlx::query_as(&format!(
        "{} SELECT lv.voice_id, p.id, p.display_name \
         FROM live_person_voices lv JOIN people p ON p.id = lv.person_id \
         WHERE lv.meeting_id = ? AND lv.label = ?",
        live_person_voices_cte(LiveScope::Meeting)
    ))
    .bind(meeting_id)
    .bind(meeting_id)
    .bind(label)
    .fetch_optional(pool)
    .await
}

/// The meeting's lines as voice learning sees them. A line belongs to `speaker`
/// when it has slots and every one resolves to `voice_id` (through merges and
/// reassignments), not when its cached text matches. Every other line keeps its
/// cached text, so a shared "A + B" turn still counts as overlap. Lines with no
/// slots at all (written before voices existed) keep the old text match, which
/// is the only way they can be attributed.
async fn learn_rows(
    pool: &SqlitePool,
    meeting_id: &str,
    voice_id: &str,
    speaker: &str,
) -> Result<Vec<LearnRow>, sqlx::Error> {
    let rows: Vec<(String, Option<f64>, Option<f64>, Option<String>, bool)> = sqlx::query_as(&format!(
        "{} SELECT COALESCE(t.speaker, ''), t.audio_start_time, t.audio_end_time, t.source_type, \
                (EXISTS (SELECT 1 FROM transcript_voices tv WHERE tv.transcript_id = t.id) \
                 AND NOT EXISTS (SELECT 1 FROM transcript_voices tv WHERE tv.transcript_id = t.id \
                    AND COALESCE((SELECT r.voice_id FROM resolved r \
                                  WHERE r.start_id = COALESCE(tv.assigned_voice_id, tv.detected_voice_id)), '') <> ?)) \
         FROM transcripts t WHERE t.meeting_id = ? ORDER BY t.audio_start_time",
        live_person_voices_cte(LiveScope::Meeting)
    ))
    .bind(meeting_id)
    .bind(voice_id)
    .bind(meeting_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(label, start, end, source_type, owned)| LearnRow {
            label: if owned { speaker.to_string() } else { label },
            start,
            end,
            // Unknown provenance is treated as call audio, as before tracks were stored.
            track: source_type.as_deref().and_then(SourceTrack::from_db).unwrap_or(SourceTrack::System),
        })
        .collect())
}

/// The meetings (and voice labels) to learn a contact from: newest first, only
/// meetings where one of their voices still has lines.
async fn person_meetings(
    pool: &SqlitePool,
    person_id: &str,
    meeting_id: Option<&str>,
    limit: i64,
) -> Result<Vec<(String, String)>, sqlx::Error> {
    sqlx::query_as(&format!(
        "{} SELECT lv.meeting_id, lv.label FROM live_person_voices lv \
         JOIN meetings m ON m.id = lv.meeting_id \
         WHERE lv.person_id = ? AND (? IS NULL OR lv.meeting_id = ?) \
         ORDER BY m.created_at DESC, lv.label LIMIT ?",
        live_person_voices_cte(LiveScope::Person)
    ))
    .bind(person_id)
    .bind(person_id)
    .bind(meeting_id)
    .bind(meeting_id)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// One meeting's share of a named speaker's voice, with the contact it
/// belongs to.
async fn meeting_share(
    pool: &SqlitePool,
    meeting_id: &str,
    speaker: &str,
) -> Result<(String, String, VoiceSource), EnrollError> {
    use EnrollError::{Meeting, Unavailable};
    let failed = |error: sqlx::Error| Meeting(error.to_string());
    if !enabled() {
        return Err(Unavailable("Turn on Voice profiles in Settings > Labs first.".into()));
    }
    if !super::pyannote_models_available() {
        return Err(Unavailable("Voice profiles need the speaker models. Download them in Settings > Transcription.".into()));
    }
    if !crate::database::repositories::person::is_person_name(speaker) {
        if speaker.trim().to_ascii_lowercase().starts_with("speaker ") {
            return Err(Meeting("Name this speaker before learning their voice.".into()));
        }
        return Err(Meeting("Only a named speaker on the call can have a voice profile.".into()));
    }
    let mut identity = person_voice(pool, meeting_id, speaker).await.map_err(failed)?;
    if identity.is_none() {
        // Legacy safety: older saves and names entered during live capture can
        // have the name on transcript rows without a person-linked voice. The
        // rename links (or creates) the voice; the lookup below then decides
        // whether it has lines.
        let saved: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM transcripts WHERE meeting_id = ? AND speaker = ?",
        ).bind(meeting_id).bind(speaker).fetch_one(pool).await.map_err(failed)?;
        if saved == 0 {
            return Err(Meeting("This named speaker is not in the saved transcript yet.".into()));
        }
        crate::database::repositories::person::PeopleRepository::rename_meeting_speaker(
            pool, meeting_id, speaker, speaker,
        ).await.map_err(|error| Meeting(format!("Could not link the named speaker: {error}")))?;
        identity = person_voice(pool, meeting_id, speaker).await.map_err(failed)?;
    }
    let (voice_id, person_id, name) = identity.ok_or_else(|| Meeting("Could not link this named speaker to a contact.".into()))?;
    let folder: Option<String> = sqlx::query_scalar("SELECT folder_path FROM meetings WHERE id = ?")
        .bind(meeting_id).fetch_optional(pool).await.map_err(failed)?.flatten();
    let folder = folder.ok_or_else(|| Meeting("This meeting has no saved audio.".into()))?;
    let rows = learn_rows(pool, meeting_id, &voice_id, speaker).await.map_err(failed)?;
    let learn_track = learning_track(&rows, speaker);
    let track = match learn_track {
        SourceTrack::Mic => PathBuf::from(&folder).join("mic.mp4"),
        SourceTrack::System => PathBuf::from(&folder).join("system.mp4"),
    };
    if !track.is_file() {
        return Err(Meeting(match learn_track {
            SourceTrack::Mic => format!(
                "{name} was named on the microphone, but this meeting has no separate microphone audio to learn from."
            ),
            SourceTrack::System => "This meeting has no separate call audio to learn from. Recordings made with Save audio on keep it; imported files do not.".into(),
        }));
    }
    let clear = clear_turns(&rows, speaker, learn_track);
    let turns = spread(&clear, LEARN_TURNS);
    let no_clear_turn = || Meeting(format!(
        "{name} has no clear turn of 2 to 15 seconds, with nobody talking over them, in this meeting."
    ));
    if turns.is_empty() {
        return Err(no_clear_turn());
    }
    // The recorded flag decides whether the mic was echo-cancelled at capture; the system
    // track is never cleaned.
    let clean_mic = learn_track == SourceTrack::Mic
        && crate::audio::echo_cancel::offline::meeting_echo_cancellation(Path::new(&folder));
    let system_track = PathBuf::from(&folder).join("system.mp4");
    if clean_mic && !system_track.is_file() {
        return Err(Meeting(
            "This meeting's microphone audio needs the call audio to remove echo, but system.mp4 is missing.".into(),
        ));
    }
    let folder_for_blocking = folder.clone();
    let vectors = tokio::task::spawn_blocking(move || -> Result<Vec<Vec<f32>>> {
        if !clean_mic {
            return embed_turns(&track, &turns);
        }
        let (mic_wav, mic_temp) = super::ensure_wav(&track)?;
        let system = super::ensure_wav(&system_track);
        let cleaned = match &system {
            Ok((system_wav, _)) => crate::audio::echo_cancel::offline::mic_for_post_call(
                Path::new(&folder_for_blocking),
                &mic_wav,
                Some(system_wav),
            )
            .map(|(path, _)| path),
            Err(error) => Err(anyhow::anyhow!(error.to_string())),
        };
        if mic_temp {
            let _ = std::fs::remove_file(&mic_wav);
        }
        if let Ok((system_wav, true)) = &system {
            let _ = std::fs::remove_file(system_wav);
        }
        let cleaned = cleaned?;
        let vectors = embed_turns(&cleaned, &turns);
        let _ = std::fs::remove_file(&cleaned);
        vectors
    })
    .await.map_err(|error| Meeting(error.to_string()))?.map_err(|error| Meeting(error.to_string()))?;
    if vectors.is_empty() {
        return Err(no_clear_turn());
    }
    Ok((person_id, name, share_of(meeting_id, &vectors)))
}

/// Adds (or, with `replace`, rebuilds from) meeting shares of a contact's
/// voice and saves it.
fn store_shares(person_id: &str, name: &str, shares: Vec<VoiceSource>, replace: bool) -> Result<VoiceProfileInfo, EnrollError> {
    use EnrollError::{Meeting, Unavailable};
    let _guard = PROFILE_WRITE.lock().map_err(|_| Unavailable("Voice profile lock poisoned".into()))?;
    let mut profiles = load().map_err(|error| Unavailable(error.to_string()))?;
    let existing = profiles.iter().position(|profile| profile.person_id == person_id);
    let earlier = match existing {
        Some(index) if !replace => profiles[index].shares(),
        _ => Vec::new(),
    };
    let profile = build_profile(person_id.to_string(), name.to_string(), merge_shares(earlier, shares))
        .map_err(|error| Meeting(error.to_string()))?;
    if existing.is_none() && profiles.len() >= MAX_PROFILES {
        return Err(Unavailable(format!("Meetily keeps up to {MAX_PROFILES} voices. Forget one to learn another.")));
    }
    let info = profile.info();
    match existing {
        Some(index) => profiles[index] = profile,
        None => profiles.push(profile),
    }
    save(&profiles).map_err(|error| Unavailable(error.to_string()))?;
    Ok(info)
}

/// Learns a named speaker's voice from one meeting. A voice learned before
/// keeps its other meetings; this meeting's share is added or replaced.
#[tauri::command]
pub async fn enroll_voice_profile(
    state: tauri::State<'_, crate::state::AppState>,
    meeting_id: String,
    speaker: String,
) -> Result<VoiceProfileInfo, String> {
    let (person_id, name, share) = meeting_share(state.db_manager.pool(), &meeting_id, &speaker).await?;
    Ok(store_shares(&person_id, &name, vec![share], false)?)
}

/// Learns a contact's voice. With a meeting, that meeting's audio is added to
/// the voice; without one, the voice is rebuilt from all their recent
/// meetings, so it picks up everything recorded since it was first learned.
#[tauri::command]
pub async fn enroll_person_voice(
    state: tauri::State<'_, crate::state::AppState>,
    person_id: String,
    meeting_id: Option<String>,
) -> Result<VoiceProfileInfo, String> {
    let pool = state.db_manager.pool();
    let name: String = sqlx::query_scalar("SELECT display_name FROM people WHERE id = ?")
        .bind(&person_id).fetch_optional(pool).await.map_err(|error| error.to_string())?
        .ok_or("Contact not found")?;
    let meetings = person_meetings(pool, &person_id, meeting_id.as_deref(), MAX_SOURCES as i64)
        .await.map_err(|error| error.to_string())?;
    if meetings.is_empty() {
        return Err(format!("{name} is not named as a speaker in a saved meeting yet."));
    }
    let tried = meetings.len();
    let mut shares = Vec::new();
    let mut last_problem = String::new();
    // Oldest first, so the newest meetings are the ones a full list keeps.
    for (meeting, label) in meetings.into_iter().rev() {
        match meeting_share(pool, &meeting, &label).await {
            Ok((_, _, share)) => shares.push(share),
            Err(EnrollError::Unavailable(message)) => return Err(message),
            Err(EnrollError::Meeting(message)) => last_problem = message,
        }
    }
    if shares.is_empty() {
        if tried == 1 {
            return Err(last_problem);
        }
        return Err(format!(
            "None of {name}'s last {tried} meetings has clear audio of them. Learning a voice needs meetings recorded with Save audio on, where they speak for turns of 2 to 15 seconds."
        ));
    }
    Ok(store_shares(&person_id, &name, shares, meeting_id.is_none())?)
}

/// Voices Meetily knows, each under its contact's current name. A voice whose
/// contact no longer exists is forgotten here.
#[tauri::command]
pub async fn list_voice_profiles(state: tauri::State<'_, crate::state::AppState>) -> Result<Vec<VoiceProfileInfo>, String> {
    let people: HashMap<String, String> = sqlx::query_as::<_, (String, String)>("SELECT id, display_name FROM people")
        .fetch_all(state.db_manager.pool()).await.map_err(|error| error.to_string())?
        .into_iter().collect();
    let _guard = PROFILE_WRITE.lock().map_err(|_| "Voice profile lock poisoned")?;
    let mut profiles = load().map_err(|error| error.to_string())?;
    if reconcile_with_contacts(&mut profiles, &people) {
        save(&profiles).map_err(|error| error.to_string())?;
    }
    Ok(profiles.iter().map(VoiceProfile::info).collect())
}

#[tauri::command]
pub fn delete_voice_profile(person_id: String) -> Result<(), String> {
    edit_profiles(|profiles| forget(profiles, &person_id)).map_err(|error| error.to_string())
}

/// Loads the saved voices, applies a change, and saves them if it changed any.
fn edit_profiles(change: impl FnOnce(&mut Vec<VoiceProfile>) -> bool) -> Result<()> {
    let _guard = PROFILE_WRITE.lock().map_err(|_| anyhow::anyhow!("Voice profile lock poisoned"))?;
    let mut profiles = load()?;
    if change(&mut profiles) {
        save(&profiles)?;
    }
    Ok(())
}

fn rename(profiles: &mut [VoiceProfile], person_id: &str, name: &str) -> bool {
    let mut changed = false;
    for profile in profiles.iter_mut().filter(|profile| profile.person_id == person_id && profile.name != name) {
        profile.name = name.to_string();
        changed = true;
    }
    changed
}

/// The kept contact learns from both voices' meetings, or takes over the
/// merged contact's voice when it had none.
fn merge(profiles: &mut Vec<VoiceProfile>, source_id: &str, target_id: &str, target_name: &str) -> bool {
    let Some(index) = profiles.iter().position(|profile| profile.person_id == source_id) else {
        return rename(profiles, target_id, target_name);
    };
    let source = profiles.remove(index);
    if let Some(target) = profiles.iter_mut().find(|profile| profile.person_id == target_id) {
        if let Ok(combined) = build_profile(target_id.to_string(), target_name.to_string(), merge_shares(target.shares(), source.shares())) {
            *target = combined;
        }
    } else {
        profiles.push(VoiceProfile { person_id: target_id.to_string(), ..source });
    }
    rename(profiles, target_id, target_name);
    true
}

fn forget(profiles: &mut Vec<VoiceProfile>, person_id: &str) -> bool {
    let before = profiles.len();
    profiles.retain(|profile| profile.person_id != person_id);
    profiles.len() != before
}

/// `people` maps each contact id to its current name.
fn reconcile_with_contacts(profiles: &mut Vec<VoiceProfile>, people: &HashMap<String, String>) -> bool {
    let before = profiles.len();
    profiles.retain(|profile| people.contains_key(&profile.person_id));
    let mut changed = profiles.len() != before;
    for profile in profiles.iter_mut() {
        if let Some(name) = people.get(&profile.person_id) {
            if &profile.name != name {
                profile.name = name.clone();
                changed = true;
            }
        }
    }
    changed
}

// Contact edits keep the voices in step, so a matched voice is always named
// and linked like its contact. A failure here never fails the contact edit.

pub fn contact_renamed(person_id: &str, name: &str) {
    if let Err(error) = edit_profiles(|profiles| rename(profiles, person_id, name)) {
        log::warn!("Could not rename a voice profile: {error}");
    }
}

pub fn contacts_merged(source_id: &str, target_id: &str, target_name: &str) {
    if let Err(error) = edit_profiles(|profiles| merge(profiles, source_id, target_id, target_name)) {
        log::warn!("Could not move a voice profile to the merged contact: {error}");
    }
}

pub fn contact_deleted(person_id: &str) {
    if let Err(error) = edit_profiles(|profiles| forget(profiles, person_id)) {
        log::warn!("Could not forget a deleted contact's voice: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matching_requires_margin_and_correct_dimension() {
        let mut vector = vec![0.0; 128]; vector[0] = 1.0;
        let profile = VoiceProfile { person_id: "p1".into(), name: "Alice".into(), embedding: vector.clone(), samples: 2, model: MODEL.into(), sources: Vec::new() };
        assert_eq!(best_match(&vector, &[profile.clone()]).unwrap().name, "Alice");
        assert!(best_match(&vector, &[profile.clone(), profile]).is_none());
        assert!(best_match(&[1.0, 0.0], &[]).is_none());
    }

    fn voice(person_id: &str, name: &str) -> VoiceProfile {
        let mut embedding = vec![0.0; 128];
        embedding[0] = 1.0;
        VoiceProfile { person_id: person_id.into(), name: name.into(), embedding, samples: 2, model: MODEL.into(), sources: Vec::new() }
    }

    /// A share of `turns` turns pointing along axis `axis`.
    fn share(meeting_id: &str, axis: usize, turns: u32) -> VoiceSource {
        let mut sum = vec![0.0; 128];
        sum[axis] = turns as f32;
        VoiceSource { meeting_id: meeting_id.into(), sum, turns }
    }

    #[test]
    fn renaming_a_contact_renames_only_their_voice() {
        let mut profiles = vec![voice("p1", "Alice"), voice("p2", "Bob")];
        assert!(rename(&mut profiles, "p1", "Alice Smith"));
        assert_eq!(profiles[0].name, "Alice Smith");
        assert_eq!(profiles[1].name, "Bob");
        assert!(!rename(&mut profiles, "p1", "Alice Smith"));
    }

    #[test]
    fn merging_contacts_combines_their_voices() {
        // Only the merged contact had a voice: it moves to the kept contact.
        let mut profiles = vec![voice("dup", "Al")];
        assert!(merge(&mut profiles, "dup", "kept", "Alice"));
        assert_eq!((profiles[0].person_id.as_str(), profiles[0].name.as_str()), ("kept", "Alice"));

        // Both had one: the kept contact learns from both.
        let mut profiles = vec![voice("dup", "Al"), voice("kept", "Alice")];
        assert!(merge(&mut profiles, "dup", "kept", "Alice"));
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].person_id, "kept");
        assert_eq!(profiles[0].samples, 4);
        assert_eq!(profiles[0].info().meetings, 2);

        // Neither had one: nothing to save.
        let mut profiles = vec![voice("other", "Bob")];
        assert!(!merge(&mut profiles, "dup", "kept", "Alice"));
    }

    #[test]
    fn deleted_and_missing_contacts_lose_their_voices() {
        let mut profiles = vec![voice("p1", "Alice"), voice("p2", "Bob")];
        assert!(forget(&mut profiles, "p2"));
        assert!(!forget(&mut profiles, "p2"));
        assert_eq!(profiles.len(), 1);

        let mut profiles = vec![voice("p1", "Alice"), voice("gone", "Carol")];
        let people = HashMap::from([("p1".to_string(), "Alice Smith".to_string())]);
        assert!(reconcile_with_contacts(&mut profiles, &people));
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].name, "Alice Smith");
        assert!(!reconcile_with_contacts(&mut profiles, &people));
    }

    #[test]
    fn learning_from_a_meeting_again_replaces_its_share() {
        let first = build_profile("p1".into(), "Alice".into(), merge_shares(Vec::new(), vec![share("m1", 0, 4)])).unwrap();
        let again = merge_shares(first.shares(), vec![share("m1", 0, 6)]);
        assert_eq!(again.len(), 1);
        assert_eq!(build_profile("p1".into(), "Alice".into(), again).unwrap().samples, 6);
    }

    #[test]
    fn a_new_meeting_adds_to_the_voice() {
        let first = build_profile("p1".into(), "Alice".into(), vec![share("m1", 0, 3)]).unwrap();
        let updated = build_profile("p1".into(), "Alice".into(), merge_shares(first.shares(), vec![share("m2", 1, 3)])).unwrap();
        assert_eq!((updated.samples, updated.info().meetings), (6, 2));
        // Equal turns on two axes point between them.
        assert!((updated.embedding[0] - updated.embedding[1]).abs() < 1e-6);
    }

    #[test]
    fn an_older_profile_counts_as_one_earlier_share() {
        let legacy = voice("p1", "Alice");
        let shares = merge_shares(legacy.shares(), vec![share("m1", 1, 2)]);
        assert_eq!(shares.len(), 2);
        assert_eq!(shares[0].meeting_id, "");
        assert_eq!(shares[0].turns, 2);
    }

    #[test]
    fn only_the_latest_meetings_are_kept() {
        let shares: Vec<_> = (0..MAX_SOURCES + 3).map(|index| share(&format!("m{index}"), 0, 1)).collect();
        let kept = merge_shares(Vec::new(), shares);
        assert_eq!(kept.len(), MAX_SOURCES);
        assert_eq!(kept[0].meeting_id, "m3");
    }

    #[test]
    fn turns_are_taken_from_across_the_meeting() {
        let turns: Vec<u32> = (0..100).collect();
        let picked = spread(&turns, 20);
        assert_eq!(picked.len(), 20);
        assert_eq!((picked[0], picked[19]), (0, 95));
        assert_eq!(spread(&turns[..5], 20).len(), 5);
    }

    fn learn_row(label: &str, start: f64, end: f64, track: SourceTrack) -> LearnRow {
        LearnRow { label: label.into(), start: Some(start), end: Some(end), track }
    }

    #[test]
    fn a_voice_is_learned_from_the_track_it_was_named_on() {
        use SourceTrack::{Mic, System};
        let mic_only = [learn_row("Bob", 0.0, 5.0, Mic), learn_row("You", 6.0, 9.0, Mic)];
        assert_eq!(learning_track(&mic_only, "Bob"), Mic);
        let system_only = [learn_row("Alice", 0.0, 5.0, System)];
        assert_eq!(learning_track(&system_only, "Alice"), System);
        // Named on both tracks: the one with more labelled speech wins.
        let both = [learn_row("Bob", 0.0, 3.0, System), learn_row("Bob", 4.0, 12.0, Mic)];
        assert_eq!(learning_track(&both, "Bob"), Mic);
        let mostly_system = [learn_row("Bob", 0.0, 9.0, System), learn_row("Bob", 10.0, 12.0, Mic)];
        assert_eq!(learning_track(&mostly_system, "Bob"), System);
        // A tie, or no timed rows, keeps the call audio as before.
        let tie = [learn_row("Bob", 0.0, 4.0, System), learn_row("Bob", 5.0, 9.0, Mic)];
        assert_eq!(learning_track(&tie, "Bob"), System);
        assert_eq!(learning_track(&[], "Bob"), System);
    }

    #[test]
    fn only_voices_on_the_same_track_spoil_a_clear_turn() {
        use SourceTrack::{Mic, System};
        let rows = [
            learn_row("Bob", 0.0, 5.0, Mic),
            // Remote speech at the same time is on another file: not overlap.
            learn_row("Guest", 1.0, 4.0, System),
            learn_row("Bob", 10.0, 15.0, Mic),
            // The user talking over Bob on the same microphone is.
            learn_row("You", 12.0, 13.0, Mic),
            learn_row("Bob", 20.0, 21.0, Mic),
            learn_row("Bob", 30.0, 35.0, System),
        ];
        assert_eq!(clear_turns(&rows, "Bob", Mic), vec![(0.0, 5.0)]);
        assert_eq!(clear_turns(&rows, "Bob", System), vec![(30.0, 35.0)]);
    }

    #[test]
    fn a_voice_needs_two_clear_turns() {
        assert!(build_profile("p1".into(), "Alice".into(), vec![share("m1", 0, 1)]).is_err());
        assert!(build_profile("p1".into(), "Alice".into(), vec![share("m1", 0, 1), share("m2", 0, 1)]).is_ok());
    }

    use crate::database::repositories::voices::test_support::{add_line, add_meeting, add_person, migrated_pool, people_scenario, voice_id};

    #[tokio::test]
    async fn named_voice_lookup_follows_merges_and_requires_lines() {
        let pool = migrated_pool().await;
        people_scenario(&pool).await;
        let alice = person_voice(&pool, "m1", "Alice").await.unwrap().unwrap();
        assert_eq!((alice.1.as_str(), alice.2.as_str()), ("p-alice", "Alice"));
        assert!(person_voice(&pool, "m1", "Bob").await.unwrap().is_some());
        // Merged away, no lines, emptied by a reassignment, and unlinked.
        for label in ["Carol", "Dave", "Erin", "Speaker 5", "Speaker 2"] {
            assert!(person_voice(&pool, "m1", label).await.unwrap().is_none(), "{label}");
        }

        let alice_id = voice_id(&pool, "m1", "Alice").await;
        let tracked = person_meetings(&pool, "p-alice", None, 10).await.unwrap();
        assert_eq!(tracked, [("m1".to_string(), "Alice".to_string())]);
        for person in ["p-carol", "p-dave", "p-erin"] {
            assert!(person_meetings(&pool, person, None, 10).await.unwrap().is_empty(), "{person}");
        }
        assert!(person_meetings(&pool, "p-alice", Some("other"), 10).await.unwrap().is_empty());
        assert_eq!(alice.0, alice_id);
    }

    #[tokio::test]
    async fn learning_rows_follow_slots_not_label_text() {
        let pool = migrated_pool().await;
        add_meeting(&pool, "m1").await;
        add_person(&pool, "p-alice", "Alice").await;
        add_line(&pool, "m1", "a", "Alice", Some("system")).await;
        add_line(&pool, "m1", "b", "Speaker 5", Some("system")).await;
        add_line(&pool, "m1", "c", "Speaker 6", Some("system")).await;
        add_line(&pool, "m1", "d", "Alice + Speaker 6", Some("system")).await;
        let mut conn = pool.acquire().await.unwrap();
        sqlx::query("UPDATE meeting_voices SET person_id = 'p-alice' WHERE label = 'Alice'").execute(&mut *conn).await.unwrap();
        // Speaker 5 is merged into Alice; Speaker 6's line "c" is moved to Alice
        // by reassignment, which also renames its cached text.
        let (alice, five) = (voice_id(&pool, "m1", "Alice").await, voice_id(&pool, "m1", "Speaker 5").await);
        crate::database::repositories::voices::merge_voice(&mut conn, "m1", &five, &alice, "voice").await.unwrap();
        crate::database::repositories::voices::recompute_through(&mut conn, "m1", &[five]).await.unwrap();
        crate::database::repositories::voices::reassign_slot(&mut conn, "m1", "c", 0, &alice).await.unwrap();
        drop(conn);
        // A legacy line: text only, no slots.
        sqlx::query("INSERT INTO transcripts (id, meeting_id, transcript, timestamp, speaker, source_type) VALUES ('legacy', 'm1', 'w', 'now', 'Alice', 'mic')")
            .execute(&pool).await.unwrap();

        let rows = learn_rows(&pool, "m1", &alice, "Alice").await.unwrap();
        let labels: Vec<&str> = rows.iter().map(|row| row.label.as_str()).collect();
        // Lines a, b (merged), c (reassigned) and the legacy text match are
        // Alice's; the shared "Alice + Speaker 6" turn stays overlap.
        assert_eq!(labels.iter().filter(|label| **label == "Alice").count(), 4, "{labels:?}");
        assert!(labels.contains(&"Alice + Speaker 6"));
        assert_eq!(rows.len(), 5);
    }
}
