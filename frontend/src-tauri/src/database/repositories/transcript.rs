use crate::api::{SpeakerEdits, TranscriptSearchResult, TranscriptSegment};
use super::person::{ensure_label_identity, free_merged_away_label, is_person_name, speaker_components};
use super::voices;
use crate::diarization::source_tracks::SourceTrack;
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use sqlx::{Connection, Error as SqlxError, Sqlite, SqlitePool, Transaction};
use std::collections::HashMap;
use tracing::{error, info, warn};
use uuid::Uuid;

pub struct TranscriptsRepository;

impl TranscriptsRepository {
    /// Compare-and-set only the words: voice slots, source and recording-relative
    /// timing belong to the original row and must survive a correction.
    pub async fn update_text(
        pool: &SqlitePool,
        meeting_id: &str,
        transcript_id: &str,
        expected_text: &str,
        text: &str,
    ) -> Result<(), SqlxError> {
        let mut transaction = pool.begin().await?;
        // Start with the conditional write so competing editors cannot both
        // read the same value and overwrite one another within SQLite.
        let changed = sqlx::query(
            "UPDATE transcripts SET transcript = ? WHERE id = ? AND meeting_id = ? AND transcript = ?",
        )
        .bind(text)
        .bind(transcript_id)
        .bind(meeting_id)
        .bind(expected_text)
        .execute(&mut *transaction)
        .await?
        .rows_affected();

        if changed == 0 {
            let stored: Option<String> = sqlx::query_scalar(
                "SELECT transcript FROM transcripts WHERE id = ? AND meeting_id = ?",
            )
            .bind(transcript_id)
            .bind(meeting_id)
            .fetch_optional(&mut *transaction)
            .await?;
            match stored {
                // The first attempt may have committed before its caller lost
                // the response. A retry must not discard that successful edit.
                Some(stored) if stored == text => {}
                Some(_) => return Err(SqlxError::Protocol(
                    "Transcript text changed since editing began. Your draft was not applied.".into(),
                )),
                None => return Err(SqlxError::RowNotFound),
            }
        } else {
            let updated = sqlx::query("UPDATE meetings SET updated_at = ? WHERE id = ?")
                .bind(Utc::now())
                .bind(meeting_id)
                .execute(&mut *transaction)
                .await?
                .rows_affected();
            if updated == 0 {
                return Err(SqlxError::RowNotFound);
            }
        }
        transaction.commit().await?;
        Ok(())
    }

    /// Saves a new meeting and its associated transcript segments.
    /// This function uses a transaction to ensure that either both the meeting
    /// and all its transcripts are saved, or none of them are.
    pub async fn save_transcript(
        pool: &SqlitePool,
        meeting_title: &str,
        transcripts: &[TranscriptSegment],
        folder_path: Option<String>,
        recording_started_at: Option<DateTime<Utc>>,
    ) -> Result<String, SqlxError> {
        Self::save_transcript_with_edits(
            pool,
            meeting_title,
            transcripts,
            folder_path,
            recording_started_at,
            &SpeakerEdits::default(),
        )
        .await
    }

    /// Like `save_transcript`, for lines that carry their native speaker labels
    /// plus the speaker edits made during the call. The edits are replayed in the
    /// same transaction as voice merges, renames and slot reassignments, so they
    /// can be undone afterwards. With no edits the labels are saved as given.
    pub async fn save_transcript_with_edits(
        pool: &SqlitePool,
        meeting_title: &str,
        transcripts: &[TranscriptSegment],
        folder_path: Option<String>,
        recording_started_at: Option<DateTime<Utc>>,
        edits: &SpeakerEdits,
    ) -> Result<String, SqlxError> {
        let meeting_id = format!("meeting-{}", Uuid::new_v4());
        // Row ids exist only now, so turns find their lines through the
        // sequence id each segment carries.
        let mut lines_by_sequence: HashMap<i64, Vec<String>> = HashMap::new();

        let mut conn = pool.acquire().await?;
        let mut transaction = conn.begin().await?;

        let now = Utc::now();
        let recording_started_at = recording_started_at.unwrap_or(now);
        let title_is_manual = !is_default_meeting_title(meeting_title);

        // 1. Create the new meeting
        let result = sqlx::query(
            "INSERT INTO meetings
             (id, title, created_at, updated_at, folder_path, title_is_manual)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(&meeting_id)
        .bind(meeting_title)
        .bind(recording_started_at)
        .bind(now)
        .bind(&folder_path)
        .bind(title_is_manual)
        .execute(&mut *transaction)
        .await;

        if let Err(e) = result {
            error!("Failed to create meeting '{}': {}", meeting_title, e);
            transaction.rollback().await?;
            return Err(e);
        }

        info!("Successfully created meeting with id: {}", meeting_id);

        // 2. Save each transcript segment with audio timing fields
        for segment in transcripts {
            let transcript_id = format!("transcript-{}", Uuid::new_v4());
            let timestamp = match segment.audio_start_time {
                Some(offset) => timestamp_from_offset(recording_started_at, offset)?,
                None => segment.timestamp.clone(),
            };
            let result = sqlx::query(
                // `speaker` must be persisted: the offline diarization pass
                // finds the local user by matching the live "You" ranges, so
                // omitting it here erased the user's identity from every
                // meeting the moment it was saved.
                "INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_start_time, audio_end_time, duration, speaker, source_type)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"
            )
            .bind(&transcript_id)
            .bind(&meeting_id)
            .bind(&segment.text)
            .bind(timestamp)
            .bind(segment.audio_start_time)
            .bind(segment.audio_end_time)
            .bind(segment.duration)
            .bind(&segment.speaker)
            // Provenance comes from the capture device, never the label; an
            // unknown or missing value is stored as NULL.
            .bind(
                segment
                    .source_type
                    .as_deref()
                    .and_then(SourceTrack::from_db)
                    .map(SourceTrack::as_db),
            )
            .execute(&mut *transaction)
            .await;

            if let Err(e) = result {
                error!(
                    "Failed to save transcript segment for meeting {}: {}",
                    meeting_id, e
                );
                transaction.rollback().await?;
                return Err(e);
            }

            if let Some(sequence) = segment.sequence_id {
                lines_by_sequence.entry(sequence).or_default().push(transcript_id.clone());
            }
            // The label is stored as given (it is the cache); the voices
            // behind it are what merge and undo later move.
            voices::write_line_voices(
                &mut transaction,
                &meeting_id,
                &transcript_id,
                segment.speaker.as_deref(),
            )
            .await?;
        }

        info!(
            "Successfully saved {} transcript segments for meeting {}",
            transcripts.len(),
            meeting_id
        );

        voices::finish_rebuild(&mut transaction, &meeting_id).await?;
        // After finish_rebuild: it drops merges away from voices that have
        // detected lines, which is exactly what every replayed merge is.
        replay_speaker_edits(&mut transaction, &meeting_id, edits, &lines_by_sequence).await?;
        // After the replay, so a name that was renamed during the call (a live
        // "Alicia" renamed to "Alice") never becomes a contact of its own.
        crate::database::repositories::person::PeopleRepository::link_named_speakers(
            &mut transaction,
            &meeting_id,
        )
        .await?;

        // Commit the transaction
        transaction.commit().await?;

        Ok(meeting_id)
    }

    /// Searches for a query string across a meeting's transcript text, its
    /// generated summary, and its title. Returns one result per matching
    /// meeting (deduplicated), preferring a transcript snippet for context,
    /// then a summary snippet, then the title.
    pub async fn search_transcripts(
        pool: &SqlitePool,
        query: &str,
    ) -> Result<Vec<TranscriptSearchResult>, SqlxError> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }

        let search_query = format!("%{}%", query.to_lowercase());

        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut results: Vec<TranscriptSearchResult> = Vec::new();

        // 1. Transcript text matches — richest context (a snippet around the hit).
        let transcript_rows = sqlx::query_as::<_, (String, String, String, String)>(
            "SELECT m.id, m.title, t.transcript, t.timestamp
             FROM meetings m
             JOIN transcripts t ON m.id = t.meeting_id
             WHERE LOWER(t.transcript) LIKE ?
             ORDER BY m.updated_at DESC",
        )
        .bind(&search_query)
        .fetch_all(pool)
        .await?;

        for (id, title, transcript, timestamp) in transcript_rows {
            if seen.insert(id.clone()) {
                let match_context = Self::get_match_context(&transcript, query);
                results.push(TranscriptSearchResult {
                    id,
                    title,
                    match_context,
                    timestamp,
                });
            }
        }

        // 2. Summary matches — for meetings not already matched via transcript.
        let summary_rows = sqlx::query_as::<_, (String, String, String, String)>(
            "SELECT m.id, m.title, s.result, m.updated_at
             FROM meetings m
             JOIN summary_processes s ON m.id = s.meeting_id
             WHERE s.result IS NOT NULL AND LOWER(s.result) LIKE ?
             ORDER BY m.updated_at DESC",
        )
        .bind(&search_query)
        .fetch_all(pool)
        .await?;

        for (id, title, result, timestamp) in summary_rows {
            if seen.insert(id.clone()) {
                let match_context = Self::get_match_context(&result, query);
                results.push(TranscriptSearchResult {
                    id,
                    title,
                    match_context,
                    timestamp,
                });
            }
        }

        // 3. Title matches — catch meetings found purely by name.
        let title_rows = sqlx::query_as::<_, (String, String, String)>(
            "SELECT id, title, updated_at
             FROM meetings
             WHERE LOWER(title) LIKE ?
             ORDER BY updated_at DESC",
        )
        .bind(&search_query)
        .fetch_all(pool)
        .await?;

        for (id, title, timestamp) in title_rows {
            if seen.insert(id.clone()) {
                let match_context = format!("Title match: {}", title);
                results.push(TranscriptSearchResult {
                    id,
                    title,
                    match_context,
                    timestamp,
                });
            }
        }

        Ok(results)
    }

    /// Helper function to extract a snippet of text around the first match of a
    /// query. UTF-8 safe: byte offsets are clamped and snapped to character
    /// boundaries so summaries/JSON containing multi-byte characters never
    /// cause a slice panic.
    fn get_match_context(text: &str, query: &str) -> String {
        let text_lower = text.to_lowercase();
        let query_lower = query.to_lowercase();
        let text_len = text.len();

        match text_lower.find(&query_lower) {
            Some(match_index) => {
                let mut start_index = match_index.saturating_sub(100).min(text_len);
                let mut end_index = (match_index + query.len() + 100).min(text_len);
                if start_index > end_index {
                    start_index = end_index;
                }
                // Snap to char boundaries (lowercasing can shift byte lengths).
                while start_index > 0 && !text.is_char_boundary(start_index) {
                    start_index -= 1;
                }
                while end_index < text_len && !text.is_char_boundary(end_index) {
                    end_index += 1;
                }

                let mut context = String::new();
                if start_index > 0 {
                    context.push_str("...");
                }
                context.push_str(&text[start_index..end_index]);
                if end_index < text_len {
                    context.push_str("...");
                }
                context
            }
            None => text.chars().take(200).collect(), // Fallback to the start of the text
        }
    }
}

pub(crate) fn timestamp_from_offset(
    recording_started_at: DateTime<Utc>,
    offset_seconds: f64,
) -> Result<String, SqlxError> {
    if !offset_seconds.is_finite() || offset_seconds < 0.0 {
        return Err(SqlxError::Protocol(format!(
            "invalid transcript audio offset: {offset_seconds}"
        )));
    }

    let micros = offset_seconds * 1_000_000.0;
    if micros > i64::MAX as f64 {
        return Err(SqlxError::Protocol(format!(
            "transcript audio offset is too large: {offset_seconds}"
        )));
    }

    recording_started_at
        .checked_add_signed(Duration::microseconds(micros.round() as i64))
        .ok_or_else(|| {
            SqlxError::Protocol(format!(
                "transcript timestamp overflow for offset: {offset_seconds}"
            ))
        })
        .map(|timestamp| timestamp.to_rfc3339_opts(SecondsFormat::Millis, true))
}

pub(crate) fn is_default_meeting_title(title: &str) -> bool {
    let title = title.trim();
    if matches!(title, "+ New Call" | "New Meeting") {
        return true;
    }
    // Current format: "Meeting · Mon, Sep 28 · 2:30 PM" (see lib/meeting-titles.ts).
    if title.starts_with("Meeting · ") {
        return true;
    }

    let Some(timestamp) = title.strip_prefix("Meeting ") else {
        return false;
    };
    matches_timestamp_shape(timestamp, 17, &[2, 5, 8, 11, 14], b'_')
        || (matches_timestamp_shape(timestamp, 19, &[4, 7, 13, 16], b'-')
            && timestamp.as_bytes().get(10) == Some(&b'_'))
}

fn matches_timestamp_shape(
    value: &str,
    expected_len: usize,
    separator_positions: &[usize],
    separator: u8,
) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == expected_len
        && bytes.iter().enumerate().all(|(index, byte)| {
            if separator_positions.contains(&index) {
                *byte == separator
            } else if expected_len == 19 && index == 10 {
                *byte == b'_'
            } else {
                byte.is_ascii_digit()
            }
        })
}

/// Applies the call's speaker edits over the native voices. Whole-meeting edits
/// first, in the order they were made (the operation log when the save has one,
/// else the flattened aliases): a name that is already a voice in the meeting is a
/// reversible merge, anything else renames the voice (and links a contact when
/// it is a person's name). Turns then move single lines. The cache is rebuilt
/// only for lines the edits touched; other lines keep the label they were saved
/// with. An edit that no longer fits the meeting is skipped, never fatal: the
/// meeting must save.
async fn replay_speaker_edits(
    tx: &mut Transaction<'_, Sqlite>,
    meeting_id: &str,
    edits: &SpeakerEdits,
    lines_by_sequence: &HashMap<i64, Vec<String>>,
) -> Result<(), SqlxError> {
    let mut touched: Vec<String> = Vec::new();
    let steps = match &edits.operations {
        Some(operations) if !operations.is_empty() => operations,
        _ => &edits.aliases,
    };
    for alias in steps {
        let (from, to) = (alias.from.trim(), alias.to.trim());
        if from.is_empty() || to.is_empty() || from == to || from.contains(" + ") || to.contains(" + ") {
            continue;
        }
        // A name with no lines in the meeting (renamed away again, or from
        // another recording) has nothing to move.
        let Some(source) = voices::voice_by_label(tx, meeting_id, from)
            .await?
            .filter(|voice| voice.merged_into_id.is_none())
        else {
            continue;
        };
        match replay_alias(tx, meeting_id, &source.id, to).await {
            Ok(()) => touched.push(source.id),
            Err(SqlxError::Protocol(reason)) => warn!("Skipped speaker edit {from} -> {to}: {reason}"),
            Err(error) => return Err(error),
        }
    }
    voices::recompute_through(tx, meeting_id, &touched).await?;

    for turn in &edits.turns {
        let Some(line_ids) = lines_by_sequence.get(&turn.sequence_id) else { continue };
        for line_id in line_ids {
            match replay_turn(tx, meeting_id, line_id, turn.speaker.trim()).await {
                Ok(()) => {}
                Err(SqlxError::Protocol(reason)) => {
                    warn!("Skipped speaker edit for line {}: {reason}", turn.sequence_id)
                }
                Err(error) => return Err(error),
            }
        }
    }
    Ok(())
}

async fn replay_alias(
    tx: &mut Transaction<'_, Sqlite>,
    meeting_id: &str,
    source_id: &str,
    to: &str,
) -> Result<(), SqlxError> {
    // A typed name never means a merged-away voice; free it first.
    free_merged_away_label(tx, meeting_id, to).await?;
    if let Some(target) = voices::voice_by_label(tx, meeting_id, to).await? {
        let effective =
            voices::merge_voice(tx, meeting_id, source_id, &target.id, voices::MERGE_KIND_VOICE).await?;
        if is_person_name(&effective.label) {
            ensure_label_identity(tx, meeting_id, &effective.label).await?;
        }
    } else {
        // The old contact is untouched; it only loses this meeting's voice.
        sqlx::query("UPDATE meeting_voices SET person_id = NULL, label = ? WHERE id = ?")
            .bind(to)
            .bind(source_id)
            .execute(&mut **tx)
            .await?;
        if is_person_name(to) {
            ensure_label_identity(tx, meeting_id, to).await?;
        }
    }
    Ok(())
}

/// Moves one line to `label` (empty clears it). When the line keeps its number
/// of voices each changed slot is reassigned, which is undoable. A different
/// shape (clearing, or a label with another number of parts) rewrites the
/// line's slots instead, which has no undo.
async fn replay_turn(
    tx: &mut Transaction<'_, Sqlite>,
    meeting_id: &str,
    line_id: &str,
    label: &str,
) -> Result<(), SqlxError> {
    if label.is_empty() {
        voices::write_line_voices(tx, meeting_id, line_id, None).await?;
        sqlx::query("UPDATE transcripts SET speaker = NULL WHERE id = ? AND meeting_id = ?")
            .bind(line_id)
            .bind(meeting_id)
            .execute(&mut **tx)
            .await?;
        return Ok(());
    }
    let wanted = speaker_components(label);
    let current = voices::slot_labels(tx, meeting_id, line_id).await?;
    if current.is_empty() || current.len() != wanted.len() {
        voices::write_line_voices(tx, meeting_id, line_id, Some(label)).await?;
        for part in &wanted {
            link_effective_person(tx, meeting_id, part).await?;
        }
        voices::recompute_cache(tx, meeting_id, Some(&[line_id.to_string()])).await?;
        return Ok(());
    }
    for ((slot, shown), part) in current.iter().zip(&wanted) {
        if shown == part {
            continue;
        }
        let target = voices::ensure_voice(tx, meeting_id, part).await?;
        voices::reassign_slot(tx, meeting_id, line_id, *slot, &target).await?;
        link_effective_person(tx, meeting_id, part).await?;
    }
    Ok(())
}

async fn link_effective_person(
    tx: &mut Transaction<'_, Sqlite>,
    meeting_id: &str,
    label: &str,
) -> Result<(), SqlxError> {
    let voice_id = voices::ensure_voice(tx, meeting_id, label).await?;
    let effective = voices::effective_voice(tx, &voice_id).await?;
    if is_person_name(&effective.label) {
        ensure_label_identity(tx, meeting_id, &effective.label).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn update_text_survives_reload_preserves_metadata_and_updates_search() {
        use crate::database::repositories::meeting::MeetingsRepository;

        let dir = tempfile::tempdir().unwrap();
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(dir.path().join("transcript-edit.sqlite"))
            .create_if_missing(true);
        let pool = SqlitePool::connect_with(options.clone()).await.unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let line = TranscriptSegment {
            id: "unused".into(), text: "oldquartz wording".into(), timestamp: "original timestamp".into(),
            audio_start_time: Some(1.25), audio_end_time: Some(3.75), duration: Some(2.5),
            speaker: Some("Alice + Speaker 2".into()), source_type: Some("system".into()),
            sequence_id: Some(0),
        };
        let meeting = TranscriptsRepository::save_transcript(
            &pool, "Editing test", &[line], None, None,
        ).await.unwrap();
        let transcript_id: String = sqlx::query_scalar("SELECT id FROM transcripts WHERE meeting_id = ?")
            .bind(&meeting).fetch_one(&pool).await.unwrap();
        let mut conn = pool.acquire().await.unwrap();
        let assigned_voice = voices::ensure_voice(&mut conn, &meeting, "Bob").await.unwrap();
        voices::reassign_slot(&mut conn, &meeting, &transcript_id, 1, &assigned_voice).await.unwrap();
        drop(conn);
        let before: (i64, String, String, String, f64, f64, f64, String, String) = sqlx::query_as(
            "SELECT rowid, id, timestamp, meeting_id, audio_start_time, audio_end_time, duration, speaker, source_type FROM transcripts WHERE meeting_id = ?",
        ).bind(&meeting).fetch_one(&pool).await.unwrap();
        let slots_before: Vec<(String, i64, String, Option<String>)> = sqlx::query_as(
            "SELECT transcript_id, slot, detected_voice_id, assigned_voice_id FROM transcript_voices ORDER BY slot",
        ).fetch_all(&pool).await.unwrap();
        let voices_before: Vec<(String, String, Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT id, label, source_type, person_id, merged_into_id FROM meeting_voices ORDER BY id",
        ).fetch_all(&pool).await.unwrap();
        sqlx::query("UPDATE meetings SET updated_at = '2020-01-01T00:00:00Z' WHERE id = ?")
            .bind(&meeting).execute(&pool).await.unwrap();

        TranscriptsRepository::update_text(&pool, &meeting, &before.1, "oldquartz wording", "newtopaz — ÆØÅ 世界\nSecond line").await.unwrap();
        pool.close().await;
        let pool = SqlitePool::connect_with(options).await.unwrap();

        let loaded = MeetingsRepository::get_meeting(&pool, &meeting).await.unwrap().unwrap();
        assert_eq!(loaded.transcripts.len(), 1);
        assert_eq!(loaded.transcripts[0].text, "newtopaz — ÆØÅ 世界\nSecond line");
        let after = sqlx::query_as::<_, (i64, String, String, String, f64, f64, f64, String, String)>(
            "SELECT rowid, id, timestamp, meeting_id, audio_start_time, audio_end_time, duration, speaker, source_type FROM transcripts WHERE meeting_id = ?",
        ).bind(&meeting).fetch_one(&pool).await.unwrap();
        assert_eq!(after, before);
        let slots_after = sqlx::query_as::<_, (String, i64, String, Option<String>)>(
            "SELECT transcript_id, slot, detected_voice_id, assigned_voice_id FROM transcript_voices ORDER BY slot",
        ).fetch_all(&pool).await.unwrap();
        assert_eq!(slots_after, slots_before);
        let voices_after = sqlx::query_as::<_, (String, String, Option<String>, Option<String>, Option<String>)>(
            "SELECT id, label, source_type, person_id, merged_into_id FROM meeting_voices ORDER BY id",
        ).fetch_all(&pool).await.unwrap();
        assert_eq!(voices_after, voices_before);
        assert_ne!(loaded.updated_at, "2020-01-01T00:00:00+00:00");
        assert!(TranscriptsRepository::search_transcripts(&pool, "oldquartz").await.unwrap().is_empty());
        let matches = TranscriptsRepository::search_transcripts(&pool, "newtopaz").await.unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].id, meeting);
        pool.close().await;
    }

    #[tokio::test]
    async fn update_text_rejects_wrong_meeting_missing_rows_and_stale_drafts() {
        use voices::test_support::*;
        let pool = migrated_pool().await;
        add_meeting(&pool, "m1").await;
        add_meeting(&pool, "m2").await;
        add_line(&pool, "m1", "line", "You", Some("mic")).await;
        for (meeting, row, expected) in [("m2", "line", "words line"), ("m1", "missing", "words line"), ("m1", "line", "stale")] {
            assert!(TranscriptsRepository::update_text(&pool, meeting, row, expected, "replacement").await.is_err());
        }
        let text: String = sqlx::query_scalar("SELECT transcript FROM transcripts WHERE id = 'line'")
            .fetch_one(&pool).await.unwrap();
        assert_eq!(text, "words line");
        let times: Vec<String> = sqlx::query_scalar("SELECT updated_at FROM meetings ORDER BY id")
            .fetch_all(&pool).await.unwrap();
        assert_eq!(times, ["2026-09-01", "2026-09-01"]);

        TranscriptsRepository::update_text(&pool, "m1", "line", "words line", "replacement").await.unwrap();
        assert!(TranscriptsRepository::update_text(&pool, "m1", "line", "words line", "newer draft").await.is_err());
        let text: String = sqlx::query_scalar("SELECT transcript FROM transcripts WHERE id = 'line'")
            .fetch_one(&pool).await.unwrap();
        assert_eq!(text, "replacement");
        let other_time: String = sqlx::query_scalar("SELECT updated_at FROM meetings WHERE id = 'm2'")
            .fetch_one(&pool).await.unwrap();
        assert_eq!(other_time, "2026-09-01");
    }

    #[tokio::test]
    async fn update_text_allows_empty_text_and_idempotent_retry() {
        use voices::test_support::*;
        let pool = migrated_pool().await;
        add_meeting(&pool, "m1").await;
        add_line(&pool, "m1", "line", "Speaker 1", None).await;
        TranscriptsRepository::update_text(&pool, "m1", "line", "words line", "").await.unwrap();
        TranscriptsRepository::update_text(&pool, "m1", "line", "words line", "").await.unwrap();
        let text: String = sqlx::query_scalar("SELECT transcript FROM transcripts WHERE id = 'line'")
            .fetch_one(&pool).await.unwrap();
        assert_eq!(text, "");
    }

    #[tokio::test]
    async fn update_text_rolls_back_when_meeting_timestamp_cannot_be_updated() {
        use voices::test_support::*;
        let pool = migrated_pool().await;
        add_meeting(&pool, "m1").await;
        add_line(&pool, "m1", "line", "You", Some("mic")).await;
        sqlx::raw_sql("CREATE TRIGGER reject_timestamp BEFORE UPDATE OF updated_at ON meetings BEGIN SELECT RAISE(ABORT, 'timestamp rejected'); END;")
            .execute(&pool).await.unwrap();
        let error = TranscriptsRepository::update_text(&pool, "m1", "line", "words line", "replacement").await.unwrap_err();
        assert!(error.to_string().contains("timestamp rejected"));
        let text: String = sqlx::query_scalar("SELECT transcript FROM transcripts WHERE id = 'line'")
            .fetch_one(&pool).await.unwrap();
        assert_eq!(text, "words line");
    }

    #[tokio::test]
    async fn save_links_live_named_speaker_for_enrollment() {
        let pool = voices::test_support::migrated_pool().await;
        let make_turn = |speaker: &str| TranscriptSegment {
            id: "unused".into(), text: "Hello".into(), timestamp: "2026-09-27T00:00:00Z".into(),
            audio_start_time: Some(0.0), audio_end_time: Some(2.0), duration: Some(2.0),
            speaker: Some(speaker.into()), source_type: None,
            sequence_id: None,
        };
        let meeting = TranscriptsRepository::save_transcript(&pool, "Test", &[make_turn("Alice"), make_turn("Speaker 2")], None, None)
            .await.unwrap();
        let linked: Vec<String> = sqlx::query_scalar("SELECT speaker_label FROM person_speakers WHERE meeting_id = ?")
            .bind(&meeting).fetch_all(&pool).await.unwrap();
        assert_eq!(linked, vec!["Alice"]);
        voices::test_support::assert_cache_consistent(&pool).await;
    }

    #[tokio::test]
    async fn save_writes_voices_in_label_order_with_their_track() {
        let pool = voices::test_support::migrated_pool().await;
        let turn = |speaker: &str, source: Option<&str>| TranscriptSegment {
            id: "unused".into(), text: "Hello".into(), timestamp: "2026-09-27T00:00:00Z".into(),
            audio_start_time: Some(0.0), audio_end_time: Some(2.0), duration: Some(2.0),
            speaker: Some(speaker.into()), source_type: source.map(str::to_string),
            sequence_id: None,
        };
        let meeting = TranscriptsRepository::save_transcript(
            &pool,
            "Test",
            &[turn("Speaker 3 + You", Some("mic")), turn("You", Some("mic")), turn("Speaker 3", Some("system"))],
            None,
            None,
        )
        .await
        .unwrap();
        let first: Vec<String> = sqlx::query_scalar(
            "SELECT v.label FROM transcript_voices tv JOIN meeting_voices v ON v.id = tv.detected_voice_id \
             JOIN transcripts t ON t.id = tv.transcript_id WHERE t.meeting_id = ? \
             ORDER BY t.rowid, tv.slot LIMIT 2",
        )
        .bind(&meeting)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(first, ["Speaker 3", "You"]);
        let tracks: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT label, source_type FROM meeting_voices WHERE meeting_id = ? ORDER BY label")
                .bind(&meeting)
                .fetch_all(&pool)
                .await
                .unwrap();
        // Speaker 3 was heard on both tracks, so it has none.
        assert_eq!(tracks, [("Speaker 3".to_string(), None), ("You".to_string(), Some("mic".to_string()))]);
        let stored: Vec<String> = sqlx::query_scalar("SELECT speaker FROM transcripts WHERE meeting_id = ? ORDER BY rowid")
            .bind(&meeting)
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(stored[0], "Speaker 3 + You", "the saved label is not rewritten");
    }

    // Replay tests. Expected labels are what `editedSpeaker` (TypeScript,
    // src/lib/live-speaker-edits.ts) shows for the same native labels and edits;
    // they are hard-coded here, computed by hand from that logic.
    fn live_line(sequence: i64, speaker: &str) -> TranscriptSegment {
        TranscriptSegment {
            id: "unused".into(), text: format!("line {sequence}"), timestamp: "2026-09-27T00:00:00Z".into(),
            audio_start_time: Some(sequence as f64), audio_end_time: Some(sequence as f64 + 1.0), duration: Some(1.0),
            speaker: Some(speaker.into()), source_type: None, sequence_id: Some(sequence),
        }
    }

    fn alias(from: &str, to: &str) -> crate::api::SpeakerAlias {
        crate::api::SpeakerAlias { from: from.into(), to: to.into() }
    }

    fn turn(sequence_id: i64, speaker: &str) -> crate::api::SpeakerTurn {
        crate::api::SpeakerTurn { sequence_id, speaker: speaker.into() }
    }

    async fn saved(pool: &SqlitePool, lines: &[TranscriptSegment], edits: &SpeakerEdits) -> String {
        TranscriptsRepository::save_transcript_with_edits(pool, "Live", lines, None, None, edits)
            .await
            .unwrap()
    }

    async fn shown(pool: &SqlitePool, meeting: &str) -> Vec<Option<String>> {
        sqlx::query_scalar("SELECT speaker FROM transcripts WHERE meeting_id = ? ORDER BY audio_start_time")
            .bind(meeting)
            .fetch_all(pool)
            .await
            .unwrap()
    }

    fn some(labels: &[&str]) -> Vec<Option<String>> {
        labels.iter().map(|label| Some(label.to_string())).collect()
    }

    async fn line_id(pool: &SqlitePool, meeting: &str, sequence: i64) -> String {
        sqlx::query_scalar("SELECT id FROM transcripts WHERE meeting_id = ? AND audio_start_time = ?")
            .bind(meeting)
            .bind(sequence as f64)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn replayed_rename_merge_and_turn_match_the_live_labels_and_undo() {
        let pool = voices::test_support::migrated_pool().await;
        let lines = [
            live_line(0, "Speaker 1"), live_line(1, "Speaker 2"), live_line(2, "Speaker 3"),
            live_line(3, "You + Speaker 3"), live_line(4, "Speaker 2"),
        ];
        // Rename Speaker 1 to Alice, merge Speaker 2 into the renamed voice,
        // then move line 2 to Bob. persistSpeakerRename flattens, so Speaker 2
        // maps straight to Alice.
        let edits = SpeakerEdits {
            operations: None,
            aliases: vec![alias("Speaker 1", "Alice"), alias("Speaker 2", "Alice")],
            turns: vec![turn(2, "Bob")],
        };
        let meeting = saved(&pool, &lines, &edits).await;
        // editedSpeaker: Alice, Alice, Bob (turn), "You + Speaker 3", Alice.
        assert_eq!(shown(&pool, &meeting).await, some(&["Alice", "Alice", "Bob", "You + Speaker 3", "Alice"]));
        voices::test_support::assert_cache_consistent(&pool).await;

        // The rename linked a contact; the merge is listed and undoable.
        let people: Vec<String> = sqlx::query_scalar("SELECT display_name FROM people ORDER BY display_name")
            .fetch_all(&pool).await.unwrap();
        assert_eq!(people, ["Alice", "Bob"]);
        let merges = voices::recent_merges(&pool, &meeting).await.unwrap();
        assert_eq!(merges.len(), 1);
        assert_eq!((merges[0].label.as_str(), merges[0].target_label.as_str(), merges[0].line_count), ("Speaker 2", "Alice", 2));
        let mut conn = pool.acquire().await.unwrap();
        voices::undo_voice_merge(&mut conn, &meeting, &merges[0].voice_id).await.unwrap();
        drop(conn);
        assert_eq!(shown(&pool, &meeting).await, some(&["Alice", "Speaker 2", "Bob", "You + Speaker 3", "Speaker 2"]));

        // The single-line move is a reassignment; undoing it restores the native label.
        let moved = line_id(&pool, &meeting, 2).await;
        let mut conn = pool.acquire().await.unwrap();
        voices::undo_reassignment(&mut conn, &meeting, &moved, 0).await.unwrap();
        drop(conn);
        assert_eq!(shown(&pool, &meeting).await, some(&["Alice", "Speaker 2", "Speaker 3", "You + Speaker 3", "Speaker 2"]));
        voices::test_support::assert_cache_consistent(&pool).await;
    }

    #[tokio::test]
    async fn merging_into_a_voice_renamed_later_shows_one_name() {
        let pool = voices::test_support::migrated_pool().await;
        let lines = [live_line(0, "Speaker 1"), live_line(1, "Speaker 2")];
        // Merge Speaker 2 into Speaker 1, then rename Speaker 1 to Alice. The
        // flattened aliases are Speaker 2 -> Alice and Speaker 1 -> Alice; the
        // operation log keeps the order and direction the user acted in.
        let edits = SpeakerEdits {
            aliases: vec![alias("Speaker 2", "Alice"), alias("Speaker 1", "Alice")],
            operations: Some(vec![alias("Speaker 2", "Speaker 1"), alias("Speaker 1", "Alice")]),
            turns: vec![],
        };
        let meeting = saved(&pool, &lines, &edits).await;
        // editedSpeaker: Alice, Alice.
        assert_eq!(shown(&pool, &meeting).await, some(&["Alice", "Alice"]));
        let merges = voices::recent_merges(&pool, &meeting).await.unwrap();
        assert_eq!(merges.len(), 1, "one merge to undo");
        assert_eq!(
            (merges[0].label.as_str(), merges[0].target_label.as_str(), merges[0].line_count),
            ("Speaker 2", "Alice", 1),
            "Speaker 2 is the merged-in voice and Alice (the renamed Speaker 1) the target"
        );
        let mut conn = pool.acquire().await.unwrap();
        voices::undo_voice_merge(&mut conn, &meeting, &merges[0].voice_id).await.unwrap();
        drop(conn);
        assert_eq!(shown(&pool, &meeting).await, some(&["Alice", "Speaker 2"]));
        voices::test_support::assert_cache_consistent(&pool).await;
    }

    #[tokio::test]
    async fn flattened_aliases_without_a_log_still_replay() {
        let pool = voices::test_support::migrated_pool().await;
        let lines = [live_line(0, "Speaker 1"), live_line(1, "Speaker 2")];
        // Edits saved by an older build carry no operation log.
        let edits = SpeakerEdits {
            aliases: vec![alias("Speaker 2", "Alice"), alias("Speaker 1", "Alice")],
            operations: None,
            turns: vec![],
        };
        let meeting = saved(&pool, &lines, &edits).await;
        assert_eq!(shown(&pool, &meeting).await, some(&["Alice", "Alice"]));
        assert_eq!(voices::recent_merges(&pool, &meeting).await.unwrap().len(), 1);
        voices::test_support::assert_cache_consistent(&pool).await;
    }

    #[tokio::test]
    async fn a_name_renamed_during_the_call_never_becomes_a_contact() {
        let pool = voices::test_support::migrated_pool().await;
        let lines = [live_line(0, "Alicia"), live_line(1, "Speaker 2")];
        let edits = SpeakerEdits {
            aliases: vec![alias("Alicia", "Alice")],
            operations: Some(vec![alias("Alicia", "Alice")]),
            turns: vec![],
        };
        let meeting = saved(&pool, &lines, &edits).await;
        assert_eq!(shown(&pool, &meeting).await, some(&["Alice", "Speaker 2"]));
        let people: Vec<String> = sqlx::query_scalar("SELECT display_name FROM people ORDER BY display_name")
            .fetch_all(&pool).await.unwrap();
        assert_eq!(people, ["Alice"], "no stray Alicia contact");
        voices::test_support::assert_cache_consistent(&pool).await;
    }

    #[tokio::test]
    async fn aliases_to_you_overlaps_and_names_without_lines() {
        let pool = voices::test_support::migrated_pool().await;
        let lines = [live_line(0, "You"), live_line(1, "Speaker 2"), live_line(2, "Speaker 2 + Speaker 3"), live_line(3, "Speaker 3")];
        let edits = SpeakerEdits {
            operations: None,
            aliases: vec![
                alias("Speaker 2", "You"),
                // Restoring a name leaves a self alias and one for a name nobody has.
                alias("Speaker 3", "Speaker 3"),
                alias("Ghost", "Speaker 3"),
            ],
            turns: vec![],
        };
        let meeting = saved(&pool, &lines, &edits).await;
        // editedSpeaker: You, You, "You + Speaker 3", Speaker 3.
        assert_eq!(shown(&pool, &meeting).await, some(&["You", "You", "You + Speaker 3", "Speaker 3"]));
        let people: Vec<String> = sqlx::query_scalar("SELECT display_name FROM people").fetch_all(&pool).await.unwrap();
        assert!(people.is_empty(), "You and Speaker N are never contacts");
        voices::test_support::assert_cache_consistent(&pool).await;
    }

    #[tokio::test]
    async fn turns_clear_or_reshape_a_line_and_unknown_sequences_are_ignored() {
        let pool = voices::test_support::migrated_pool().await;
        let lines = [live_line(0, "Speaker 1"), live_line(1, "Speaker 1"), live_line(2, "Speaker 1")];
        let edits = SpeakerEdits {
            operations: None,
            aliases: vec![],
            turns: vec![turn(0, ""), turn(1, "You + Alice"), turn(99, "Nobody")],
        };
        let meeting = saved(&pool, &lines, &edits).await;
        // editedSpeaker: undefined, "You + Alice", Speaker 1.
        assert_eq!(
            shown(&pool, &meeting).await,
            vec![None, Some("You + Alice".to_string()), Some("Speaker 1".to_string())]
        );
        let cleared = line_id(&pool, &meeting, 0).await;
        let slots: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM transcript_voices WHERE transcript_id = ?")
            .bind(cleared).fetch_one(&pool).await.unwrap();
        assert_eq!(slots, 0);
        voices::test_support::assert_cache_consistent(&pool).await;
    }

    #[tokio::test]
    async fn recovery_saves_the_same_result_and_legacy_callers_still_work() {
        let pool = voices::test_support::migrated_pool().await;
        let lines = [live_line(0, "Speaker 1"), live_line(1, "Speaker 2")];
        let edits = SpeakerEdits {
            operations: None,
            aliases: vec![alias("Speaker 1", "Alice"), alias("Speaker 2", "Alice")],
            turns: vec![turn(1, "Speaker 4")],
        };
        // Recovery goes through the same command with the same payload shape.
        let live = saved(&pool, &lines, &edits).await;
        let recovered = saved(&pool, &lines, &edits).await;
        assert_eq!(shown(&pool, &live).await, shown(&pool, &recovered).await);
        assert_eq!(shown(&pool, &live).await, some(&["Alice", "Speaker 4"]));
        for meeting in [&live, &recovered] {
            let merges = voices::recent_merges(&pool, meeting).await.unwrap();
            assert_eq!(merges.len(), 0, "the merged voice has no lines left after the move");
        }
        voices::test_support::assert_cache_consistent(&pool).await;

        // An older caller: baked labels, no sequence ids, no edits.
        let segment: TranscriptSegment = serde_json::from_str(
            r#"{"id":"a","text":"hi","timestamp":"2026-09-27T00:00:00Z","speaker":"Alice"}"#,
        )
        .unwrap();
        assert_eq!(segment.sequence_id, None);
        let edits: SpeakerEdits = serde_json::from_str("{}").unwrap();
        let legacy = saved(&pool, &[segment], &edits).await;
        assert_eq!(shown(&pool, &legacy).await, some(&["Alice"]));
        voices::test_support::assert_cache_consistent(&pool).await;
    }

    #[test]
    fn timestamp_uses_recording_start_and_fractional_offset() {
        let start = DateTime::parse_from_rfc3339("2026-08-30T23:59:50Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            timestamp_from_offset(start, 14.97).unwrap(),
            "2026-08-31T00:00:04.970Z"
        );
    }

    #[test]
    fn timestamp_rejects_invalid_offsets() {
        let start = Utc::now();
        assert!(timestamp_from_offset(start, -1.0).is_err());
        assert!(timestamp_from_offset(start, f64::NAN).is_err());
        assert!(timestamp_from_offset(start, f64::INFINITY).is_err());
    }

    #[test]
    fn default_title_detection_is_conservative() {
        assert!(is_default_meeting_title("Meeting 30_08_26_12_34_56"));
        assert!(is_default_meeting_title("Meeting 2026-08-30_12-34-56"));
        assert!(is_default_meeting_title("New Meeting"));
        assert!(!is_default_meeting_title("Meeting with Ada"));
        assert!(!is_default_meeting_title("Quarterly Review"));
    }
}
