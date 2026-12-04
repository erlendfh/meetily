//! Durable cross-meeting people, global search, and person-AI context.
//!
//! A transcript's `speaker` remains the meeting-local display snapshot used by
//! existing renderers and diarization; `voices.rs` owns how it is derived from
//! `meeting_voices` and `transcript_voices`. A voice's `person_id` is the
//! authoritative identity link (`person_speakers` is now a read-only view of
//! it): generated/capture labels never become people, while equal
//! normalized custom names intentionally auto-link across meetings. All profile
//! and AI queries join through that mapping instead of guessing from label text.

use serde::{Deserialize, Serialize};
use sqlx::{Sqlite, SqlitePool, Transaction};
use std::cmp::Ordering;
use std::collections::HashMap;
use uuid::Uuid;

use super::action_item::{ActionItemFilter, ActionItemView, ActionItemsRepository};
use super::voices::{self, MERGE_KIND_CONTACT, MERGE_KIND_VOICE};
use crate::state::AppState;

const DEFAULT_SEARCH_LIMIT: i64 = 40;
const MAX_SEARCH_LIMIT: i64 = 100;
// Roughly 3k tokens at four characters per token, leaving room for the bounded
// question, grounding prompt, and answer on a 4k-token model.
const PERSON_CONTEXT_CHARS: usize = 12_000;
const MEETING_MESSAGE_CHARS: usize = 8_000;
const MEETING_SUMMARY_CHARS: usize = 4_000;
const MESSAGE_TEXT_CHARS: usize = 1_000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalSearchResult {
    pub kind: String,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meeting_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript_id: Option<String>,
    pub title: String,
    pub snippet: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_start_time: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meeting_count: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonMeeting {
    pub meeting_id: String,
    pub title: String,
    pub created_at: String,
    pub message_count: i64,
    pub speaking_seconds: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonGroupRef {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    pub meeting_count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonListItem {
    pub id: String,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub company: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    pub meeting_count: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<String>,
    pub groups: Vec<PersonGroupRef>,
}

/// Contact details the user can edit. Updates send the full state.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonInput {
    pub display_name: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub company: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub phone: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonProfile {
    pub id: String,
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub company: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    pub meeting_count: i64,
    pub message_count: i64,
    pub total_speaking_seconds: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_seen_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<String>,
    pub meetings: Vec<PersonMeeting>,
    pub groups: Vec<PersonGroupRef>,
    /// Items this person owns, each linked back to its meeting.
    pub action_items: Vec<ActionItemView>,
}

#[derive(Debug)]
pub(crate) struct PersonContextMeeting {
    pub meeting_id: String,
    pub title: String,
    pub created_at: String,
    pub summary: Option<String>,
    pub messages: Vec<PersonContextMessage>,
}

#[derive(Debug)]
pub(crate) struct PersonContextMessage {
    pub text: String,
    pub timestamp: String,
    pub audio_start_time: Option<f64>,
}

#[derive(Debug)]
struct RankedResult {
    score: i32,
    sort_time: String,
    result: GlobalSearchResult,
}

pub struct PeopleRepository;

pub(crate) struct SpeakerRenameOutcome {
    pub count: u64,
    pub speaker: String,
    pub removed_name: bool,
    /// Set when the edit was a whole-meeting merge: the voice that can be
    /// handed to `undo_voice_merge`.
    pub merged_voice_id: Option<String>,
    /// Set when the edit moved one slot of one line: the handle for
    /// `undo_transcript_reassignment`.
    pub transcript_id: Option<String>,
    pub slot: Option<i64>,
}

impl PeopleRepository {
    pub async fn global_search(
        pool: &SqlitePool,
        query: &str,
        limit: Option<i64>,
    ) -> Result<Vec<GlobalSearchResult>, sqlx::Error> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }

        let limit = limit
            .unwrap_or(DEFAULT_SEARCH_LIMIT)
            .clamp(1, MAX_SEARCH_LIMIT);
        let normalized_query = normalize_person_name(query);
        let like_query = format!("%{}%", escape_like(&normalized_query));
        let mut ranked = Vec::new();

        let people = sqlx::query_as::<_, (String, String, Option<String>, i64)>(
            "SELECT p.id, p.display_name, p.notes, COUNT(DISTINCT ps.meeting_id) \
             FROM people p \
             LEFT JOIN person_speakers ps ON ps.person_id = p.id \
             WHERE p.normalized_name LIKE ? ESCAPE '\\' \
             GROUP BY p.id, p.display_name, p.notes, p.updated_at \
             ORDER BY p.updated_at DESC LIMIT ?",
        )
        .bind(&like_query)
        .bind(limit)
        .fetch_all(pool)
        .await?;

        for (id, display_name, notes, meeting_count) in people {
            let score = match_quality(&normalize_person_name(&display_name), &normalized_query);
            ranked.push(RankedResult {
                score,
                sort_time: String::new(),
                result: GlobalSearchResult {
                    kind: "person".to_string(),
                    id: id.clone(),
                    meeting_id: None,
                    person_id: Some(id),
                    transcript_id: None,
                    title: display_name,
                    snippet: notes.unwrap_or_else(|| format!("{} mapped meetings", meeting_count)),
                    timestamp: None,
                    speaker: None,
                    audio_start_time: None,
                    meeting_count: Some(meeting_count),
                    group_id: None,
                    color: None,
                },
            });
        }

        let meetings = sqlx::query_as::<_, (String, String, String)>(
            "SELECT id, title, created_at FROM meetings \
             WHERE lower(title) LIKE ? ESCAPE '\\' \
             ORDER BY created_at DESC LIMIT ?",
        )
        .bind(&like_query)
        .bind(limit)
        .fetch_all(pool)
        .await?;

        for (id, title, created_at) in meetings {
            ranked.push(RankedResult {
                score: match_quality(&title.to_lowercase(), &normalized_query),
                sort_time: created_at.clone(),
                result: GlobalSearchResult {
                    kind: "meeting".to_string(),
                    id: id.clone(),
                    meeting_id: Some(id),
                    person_id: None,
                    transcript_id: None,
                    title: title.clone(),
                    snippet: title,
                    timestamp: Some(created_at),
                    speaker: None,
                    audio_start_time: None,
                    meeting_count: None,
                    group_id: None,
                    color: None,
                },
            });
        }

        let transcripts = sqlx::query_as::<
            _,
            (
                String,
                String,
                String,
                String,
                String,
                Option<String>,
                Option<f64>,
            ),
        >(
            "SELECT t.id, m.id, m.title, t.transcript, t.timestamp, t.speaker, t.audio_start_time \
             FROM transcripts t JOIN meetings m ON m.id = t.meeting_id \
             WHERE lower(t.transcript) LIKE ? ESCAPE '\\' \
                OR lower(COALESCE(t.speaker, '')) LIKE ? ESCAPE '\\' \
             ORDER BY m.created_at DESC, t.audio_start_time ASC LIMIT ?",
        )
        .bind(&like_query)
        .bind(&like_query)
        .bind(limit)
        .fetch_all(pool)
        .await?;

        for (id, meeting_id, title, text, timestamp, speaker, audio_start_time) in transcripts {
            let speaker_match = speaker
                .as_deref()
                .map(|value| value.to_lowercase().contains(&normalized_query))
                .unwrap_or(false);
            ranked.push(RankedResult {
                score: if speaker_match { 5 } else { 20 },
                sort_time: timestamp.clone(),
                result: GlobalSearchResult {
                    kind: "transcript".to_string(),
                    id: id.clone(),
                    meeting_id: Some(meeting_id),
                    person_id: None,
                    transcript_id: Some(id),
                    title,
                    snippet: snippet_around(&text, query, 180),
                    timestamp: Some(timestamp),
                    speaker,
                    audio_start_time,
                    meeting_count: None,
                    group_id: None,
                    color: None,
                },
            });
        }

        // Summary JSON contains caches and editor structure, so only parsed,
        // user-visible text is searched. Never use a LIKE against the raw blob.
        let summaries = sqlx::query_as::<_, (String, String, String, String)>(
            "SELECT m.id, m.title, m.created_at, s.result \
             FROM summary_processes s JOIN meetings m ON m.id = s.meeting_id \
             WHERE s.result IS NOT NULL ORDER BY m.created_at DESC",
        )
        .fetch_all(pool)
        .await?;

        for (meeting_id, title, created_at, raw) in summaries {
            let Some(visible) = visible_summary_text(&raw) else {
                continue;
            };
            if !visible.to_lowercase().contains(&normalized_query) {
                continue;
            }
            ranked.push(RankedResult {
                score: 25,
                sort_time: created_at.clone(),
                result: GlobalSearchResult {
                    kind: "summary".to_string(),
                    id: format!("summary-{}", meeting_id),
                    meeting_id: Some(meeting_id),
                    person_id: None,
                    transcript_id: None,
                    title,
                    snippet: snippet_around(&visible, query, 220),
                    timestamp: Some(created_at),
                    speaker: None,
                    audio_start_time: None,
                    meeting_count: None,
                    group_id: None,
                    color: None,
                },
            });
        }

        let groups = sqlx::query_as::<_, (String, String, Option<String>, i64)>(
            "SELECT g.id, g.name, g.color, (SELECT COUNT(*) FROM meetings m WHERE m.group_id = g.id) \
             FROM groups g WHERE g.normalized_name LIKE ? ESCAPE '\\' LIMIT ?",
        )
        .bind(&like_query)
        .bind(limit)
        .fetch_all(pool)
        .await?;

        for (id, name, color, meeting_count) in groups {
            ranked.push(RankedResult {
                score: match_quality(&normalize_person_name(&name), &normalized_query) + 1,
                sort_time: String::new(),
                result: GlobalSearchResult {
                    kind: "group".to_string(),
                    id: id.clone(),
                    meeting_id: None,
                    person_id: None,
                    transcript_id: None,
                    title: name,
                    snippet: format!(
                        "{} meeting{}",
                        meeting_count,
                        if meeting_count == 1 { "" } else { "s" }
                    ),
                    timestamp: None,
                    speaker: None,
                    audio_start_time: None,
                    meeting_count: Some(meeting_count),
                    group_id: Some(id),
                    color,
                },
            });
        }

        let actions = sqlx::query_as::<_, (String, String, String, String, String, Option<String>, Option<f64>)>(
            "SELECT a.id, a.meeting_id, m.title, m.created_at, a.text, a.owner_label, a.audio_time \
             FROM action_items a JOIN meetings m ON m.id = a.meeting_id \
             WHERE lower(a.text) LIKE ? ESCAPE '\\' OR lower(COALESCE(a.owner_label, '')) LIKE ? ESCAPE '\\' \
             ORDER BY a.done, m.created_at DESC LIMIT ?",
        )
        .bind(&like_query)
        .bind(&like_query)
        .bind(limit)
        .fetch_all(pool)
        .await?;

        for (id, meeting_id, title, created_at, text, owner, audio_time) in actions {
            ranked.push(RankedResult {
                score: 18,
                sort_time: created_at.clone(),
                result: GlobalSearchResult {
                    kind: "action".to_string(),
                    id,
                    meeting_id: Some(meeting_id),
                    person_id: None,
                    transcript_id: None,
                    title,
                    snippet: text,
                    timestamp: Some(created_at),
                    speaker: owner,
                    audio_start_time: audio_time,
                    meeting_count: None,
                    group_id: None,
                    color: None,
                },
            });
        }

        ranked.sort_by(|a, b| {
            a.score
                .cmp(&b.score)
                .then_with(|| b.sort_time.cmp(&a.sort_time))
                .then_with(|| a.result.id.cmp(&b.result.id))
        });
        ranked.truncate(limit as usize);
        Ok(ranked.into_iter().map(|item| item.result).collect())
    }

    pub async fn get_profile(
        pool: &SqlitePool,
        person_id: &str,
    ) -> Result<PersonProfile, sqlx::Error> {
        let person = sqlx::query_as::<
            _,
            (
                String,
                String,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
            ),
        >(
            "SELECT id, display_name, notes, email, company, role, phone FROM people WHERE id = ?",
        )
        .bind(person_id)
        .fetch_optional(pool)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;

        let rows = sqlx::query_as::<_, (String, String, String, i64, f64, Option<String>)>(
            "SELECT m.id, m.title, m.created_at, COUNT(t.id), \
                    COALESCE(SUM(CASE \
                        WHEN t.duration IS NOT NULL AND t.duration > 0 THEN t.duration \
                        WHEN t.audio_end_time IS NOT NULL AND t.audio_start_time IS NOT NULL \
                             AND t.audio_end_time > t.audio_start_time \
                            THEN t.audio_end_time - t.audio_start_time \
                        ELSE 0 END), 0.0), \
                    (SELECT tx.transcript FROM transcripts tx \
                     JOIN person_speakers px ON px.meeting_id = tx.meeting_id \
                                             AND px.speaker_label = tx.speaker \
                     WHERE px.person_id = ? AND tx.meeting_id = m.id \
                     ORDER BY COALESCE(tx.audio_start_time, 1e30), tx.timestamp LIMIT 1) \
             FROM meetings m \
             JOIN person_speakers ps ON ps.meeting_id = m.id AND ps.person_id = ? \
             LEFT JOIN transcripts t ON t.meeting_id = ps.meeting_id \
                                     AND t.speaker = ps.speaker_label \
             GROUP BY m.id, m.title, m.created_at \
             ORDER BY m.created_at DESC",
        )
        .bind(person_id)
        .bind(person_id)
        .fetch_all(pool)
        .await?;

        let meetings: Vec<PersonMeeting> = rows
            .into_iter()
            .map(
                |(meeting_id, title, created_at, message_count, speaking_seconds, excerpt)| {
                    PersonMeeting {
                        meeting_id,
                        title,
                        created_at,
                        message_count,
                        speaking_seconds,
                        excerpt: excerpt.map(|text| truncate_chars(&text, 240)),
                    }
                },
            )
            .collect();
        let message_count = meetings.iter().map(|meeting| meeting.message_count).sum();
        let total_speaking_seconds = meetings
            .iter()
            .map(|meeting| meeting.speaking_seconds)
            .sum();

        let groups = person_groups(pool, person_id).await?;
        let action_items = ActionItemsRepository::list(
            pool,
            &ActionItemFilter {
                person_id: Some(person_id.to_string()),
                ..Default::default()
            },
        )
        .await?;

        Ok(PersonProfile {
            id: person.0,
            display_name: person.1,
            notes: person.2,
            email: person.3,
            company: person.4,
            role: person.5,
            phone: person.6,
            meeting_count: meetings.len() as i64,
            message_count,
            total_speaking_seconds,
            first_seen_at: meetings.last().map(|meeting| meeting.created_at.clone()),
            last_seen_at: meetings.first().map(|meeting| meeting.created_at.clone()),
            meetings,
            groups,
            action_items,
        })
    }

    /// After a meeting is saved, custom speaker names become contacts.
    /// Generated labels such as "Speaker 1" stay unlinked until the user names them.
    pub(crate) async fn link_named_speakers(
        tx: &mut Transaction<'_, Sqlite>,
        meeting_id: &str,
    ) -> Result<(), sqlx::Error> {
        // One identity link per named voice, including overlap-only voices.
        let labels: Vec<String> = sqlx::query_scalar(
            "SELECT label FROM meeting_voices WHERE meeting_id = ? AND merged_into_id IS NULL \
             AND person_id IS NULL ORDER BY created_at, rowid",
        )
        .bind(meeting_id)
        .fetch_all(&mut **tx)
        .await?;
        for label in labels {
            if is_person_name(&label) {
                ensure_label_identity(tx, meeting_id, &label).await?;
            }
        }
        Ok(())
    }

    pub async fn list_people(pool: &SqlitePool) -> Result<Vec<PersonListItem>, sqlx::Error> {
        let rows = sqlx::query_as::<
            _,
            (
                String,
                String,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
                i64,
                Option<String>,
            ),
        >(
            "SELECT p.id, p.display_name, p.email, p.company, p.role, p.phone, \
                    COUNT(DISTINCT ps.meeting_id), MAX(m.created_at) \
             FROM people p \
             LEFT JOIN person_speakers ps ON ps.person_id = p.id \
             LEFT JOIN meetings m ON m.id = ps.meeting_id \
             GROUP BY p.id, p.display_name \
             ORDER BY p.display_name COLLATE NOCASE",
        )
        .fetch_all(pool)
        .await?;

        let group_rows = sqlx::query_as::<_, (String, String, String, Option<String>, i64)>(
            "SELECT ps.person_id, g.id, g.name, g.color, COUNT(DISTINCT m.id) \
             FROM person_speakers ps \
             JOIN meetings m ON m.id = ps.meeting_id \
             JOIN groups g ON g.id = m.group_id \
             GROUP BY ps.person_id, g.id \
             ORDER BY COUNT(DISTINCT m.id) DESC, g.name COLLATE NOCASE",
        )
        .fetch_all(pool)
        .await?;
        let mut groups_by_person: HashMap<String, Vec<PersonGroupRef>> = HashMap::new();
        for (person_id, id, name, color, meeting_count) in group_rows {
            groups_by_person.entry(person_id).or_default().push(PersonGroupRef {
                id,
                name,
                color,
                meeting_count,
            });
        }

        Ok(rows
            .into_iter()
            .map(
                |(id, display_name, email, company, role, phone, meeting_count, last_seen_at)| {
                    PersonListItem {
                        groups: groups_by_person.remove(&id).unwrap_or_default(),
                        id,
                        display_name,
                        email,
                        company,
                        role,
                        phone,
                        meeting_count,
                        last_seen_at,
                    }
                },
            )
            .collect())
    }

    async fn list_item(pool: &SqlitePool, person_id: &str) -> Result<PersonListItem, sqlx::Error> {
        Self::list_people(pool)
            .await?
            .into_iter()
            .find(|person| person.id == person_id)
            .ok_or(sqlx::Error::RowNotFound)
    }

    /// A contact added by hand, before they have spoken in any meeting.
    pub async fn create_person(
        pool: &SqlitePool,
        input: PersonInput,
    ) -> Result<PersonListItem, sqlx::Error> {
        let name = input.display_name.trim().to_string();
        if !is_person_name(&name) {
            return Err(sqlx::Error::Protocol("Enter a name for the contact".into()));
        }
        let normalized = normalize_person_name(&name);
        let mut tx = pool.begin().await?;
        if find_person_by_normalized_name(&mut tx, &normalized).await?.is_some() {
            return Err(sqlx::Error::Protocol(format!("A contact named \"{}\" already exists", name)));
        }
        let id = format!("person-{}", Uuid::new_v4());
        sqlx::query(
            "INSERT INTO people (id, display_name, normalized_name, notes, email, company, role, phone, \
             is_manual, created_at, updated_at) \
             VALUES (?, ?, ?, NULL, ?, ?, ?, ?, 1, datetime('now'), datetime('now'))",
        )
        .bind(&id)
        .bind(&name)
        .bind(&normalized)
        .bind(clean_field(input.email))
        .bind(clean_field(input.company))
        .bind(clean_field(input.role))
        .bind(clean_field(input.phone))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Self::list_item(pool, &id).await
    }

    /// Edits a contact. A new name is applied to every meeting the person
    /// spoke in, so transcripts, summaries on regeneration, and search agree.
    pub async fn update_person(
        pool: &SqlitePool,
        person_id: &str,
        input: PersonInput,
    ) -> Result<PersonListItem, sqlx::Error> {
        let name = input.display_name.trim().to_string();
        if !is_person_name(&name) {
            return Err(sqlx::Error::Protocol("Enter a name for the contact".into()));
        }
        let normalized = normalize_person_name(&name);
        let mut tx = pool.begin().await?;
        let current: String = sqlx::query_scalar("SELECT display_name FROM people WHERE id = ?")
            .bind(person_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(sqlx::Error::RowNotFound)?;
        if let Some(other) = find_person_by_normalized_name(&mut tx, &normalized).await? {
            if other != person_id {
                return Err(sqlx::Error::Protocol(format!(
                    "Another contact is already named \"{}\". Merge them instead.",
                    name
                )));
            }
        }

        sqlx::query(
            "UPDATE people SET display_name = ?, normalized_name = ?, email = ?, company = ?, role = ?, \
             phone = ?, is_manual = 1, updated_at = datetime('now') WHERE id = ?",
        )
        .bind(&name)
        .bind(&normalized)
        .bind(clean_field(input.email))
        .bind(clean_field(input.company))
        .bind(clean_field(input.role))
        .bind(clean_field(input.phone))
        .bind(person_id)
        .execute(&mut *tx)
        .await?;

        if current != name {
            relabel_person(&mut tx, person_id, &name).await?;
        }
        tx.commit().await?;
        Self::list_item(pool, person_id).await
    }

    /// Folds `source` into `target`: every meeting, action item, and note of
    /// the duplicate ends up on the contact that is kept.
    pub async fn merge_people(
        pool: &SqlitePool,
        source_id: &str,
        target_id: &str,
    ) -> Result<PersonListItem, sqlx::Error> {
        if source_id == target_id {
            return Err(sqlx::Error::Protocol("Choose two different contacts to merge".into()));
        }
        let mut tx = pool.begin().await?;
        let source = sqlx::query_as::<
            _,
            (Option<String>, Option<String>, Option<String>, Option<String>, Option<String>),
        >("SELECT notes, email, company, role, phone FROM people WHERE id = ?")
        .bind(source_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
        let target = sqlx::query_as::<
            _,
            (String, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>),
        >("SELECT display_name, notes, email, company, role, phone FROM people WHERE id = ?")
        .bind(target_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
        let target_name = target.0.clone();

        let source_voices = sqlx::query_as::<_, (String, String, String, Option<String>)>(
            "SELECT id, meeting_id, label, merged_into_id FROM meeting_voices \
             WHERE person_id = ? ORDER BY created_at, rowid",
        )
        .bind(source_id)
        .fetch_all(&mut *tx)
        .await?;
        let mut prepared: Vec<&str> = Vec::new();
        for (voice_id, meeting_id, label, merged_into) in &source_voices {
            if !prepared.contains(&meeting_id.as_str()) {
                voices::ensure_line_voices(&mut tx, meeting_id).await?;
                prepared.push(meeting_id);
            }
            if merged_into.is_some() {
                // Hidden history keeps its stale label; only the owner changes.
                sqlx::query("UPDATE meeting_voices SET person_id = ? WHERE id = ?")
                    .bind(target_id)
                    .bind(voice_id)
                    .execute(&mut *tx)
                    .await?;
                continue;
            }
            // If the target already spoke in this meeting, the two voices become one.
            let target_voice: Option<String> = sqlx::query_scalar(
                "SELECT id FROM meeting_voices WHERE person_id = ? AND meeting_id = ? \
                 AND merged_into_id IS NULL AND id <> ? ORDER BY created_at, rowid LIMIT 1",
            )
            .bind(target_id)
            .bind(meeting_id)
            .bind(voice_id)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some(target_voice) = target_voice {
                voices::merge_voice(&mut tx, meeting_id, voice_id, &target_voice, MERGE_KIND_CONTACT).await?;
                sqlx::query("UPDATE meeting_voices SET person_id = ? WHERE id = ?")
                    .bind(target_id)
                    .bind(voice_id)
                    .execute(&mut *tx)
                    .await?;
            } else {
                // Another voice already wearing the target's name keeps this one's label.
                let name_taken: Option<String> = sqlx::query_scalar(
                    "SELECT id FROM meeting_voices WHERE meeting_id = ? AND label = ? AND id <> ?",
                )
                .bind(meeting_id)
                .bind(&target_name)
                .bind(voice_id)
                .fetch_optional(&mut *tx)
                .await?;
                let new_label = if name_taken.is_some() { label.as_str() } else { target_name.as_str() };
                sqlx::query("UPDATE meeting_voices SET person_id = ?, label = ? WHERE id = ?")
                    .bind(target_id)
                    .bind(new_label)
                    .bind(voice_id)
                    .execute(&mut *tx)
                    .await?;
            }
            voices::recompute_through(&mut tx, meeting_id, std::slice::from_ref(voice_id)).await?;
        }

        sqlx::query("UPDATE action_items SET person_id = ?, owner_label = ?, updated_at = datetime('now') WHERE person_id = ?")
            .bind(target_id)
            .bind(&target_name)
            .bind(source_id)
            .execute(&mut *tx)
            .await?;

        let merged_notes = match (target.1.filter(|n| !n.trim().is_empty()), source.0.filter(|n| !n.trim().is_empty())) {
            (Some(kept), Some(extra)) => Some(format!("{}\n\n{}", kept, extra)),
            (kept, extra) => kept.or(extra),
        };
        sqlx::query(
            "UPDATE people SET notes = ?, email = COALESCE(email, ?), company = COALESCE(company, ?), \
             role = COALESCE(role, ?), phone = COALESCE(phone, ?), is_manual = 1, updated_at = datetime('now') \
             WHERE id = ?",
        )
        .bind(merged_notes)
        .bind(source.1)
        .bind(source.2)
        .bind(source.3)
        .bind(source.4)
        .bind(target_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM people WHERE id = ?")
            .bind(source_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Self::list_item(pool, target_id).await
    }

    /// Removes a contact. Each meeting keeps its lines, relabelled with the
    /// lowest free `Speaker N`, and their action items stay but are unlinked.
    pub async fn delete_person(pool: &SqlitePool, person_id: &str) -> Result<(), sqlx::Error> {
        let mut tx = pool.begin().await?;
        let exists: Option<String> = sqlx::query_scalar("SELECT id FROM people WHERE id = ?")
            .bind(person_id)
            .fetch_optional(&mut *tx)
            .await?;
        if exists.is_none() {
            return Err(sqlx::Error::RowNotFound);
        }
        let linked = sqlx::query_as::<_, (String, String, Option<String>)>(
            "SELECT id, meeting_id, merged_into_id FROM meeting_voices \
             WHERE person_id = ? ORDER BY created_at, rowid",
        )
        .bind(person_id)
        .fetch_all(&mut *tx)
        .await?;
        let mut prepared: Vec<&str> = Vec::new();
        for (voice_id, meeting_id, merged_into) in &linked {
            if !prepared.contains(&meeting_id.as_str()) {
                voices::ensure_line_voices(&mut tx, meeting_id).await?;
                prepared.push(meeting_id);
            }
            if merged_into.is_some() {
                // A merged-away voice shows no label of its own; only the link goes.
                sqlx::query("UPDATE meeting_voices SET person_id = NULL WHERE id = ?")
                    .bind(voice_id)
                    .execute(&mut *tx)
                    .await?;
                continue;
            }
            let generated = next_available_speaker_label(&mut tx, meeting_id).await?;
            sqlx::query("UPDATE meeting_voices SET person_id = NULL, label = ? WHERE id = ?")
                .bind(&generated)
                .bind(voice_id)
                .execute(&mut *tx)
                .await?;
            voices::recompute_through(&mut tx, meeting_id, std::slice::from_ref(voice_id)).await?;
        }
        sqlx::query("UPDATE action_items SET person_id = NULL WHERE person_id = ?")
            .bind(person_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM people WHERE id = ?")
            .bind(person_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn update_notes(
        pool: &SqlitePool,
        person_id: &str,
        notes: Option<String>,
    ) -> Result<(), sqlx::Error> {
        let notes = notes.and_then(|value| {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        });
        let result =
            sqlx::query(
                "UPDATE people SET notes = ?, is_manual = CASE WHEN ? IS NOT NULL THEN 1 ELSE is_manual END, \
                 updated_at = datetime('now') WHERE id = ?",
            )
                .bind(&notes)
                .bind(&notes)
                .bind(person_id)
                .execute(pool)
                .await?;
        if result.rows_affected() == 0 {
            return Err(sqlx::Error::RowNotFound);
        }
        Ok(())
    }

    /// Relabeling changes transcript attribution and durable identity in one
    /// transaction. Naming a voice that already exists in the meeting merges
    /// into it as a reversible pointer; a new name renames the voice. A blank
    /// destination unlinks the contact from this meeting's voice and restores
    /// the lowest available meeting-local `Speaker N` label; the contact itself
    /// is kept.
    pub(crate) async fn rename_meeting_speaker(
        pool: &SqlitePool,
        meeting_id: &str,
        from: &str,
        to: &str,
    ) -> Result<SpeakerRenameOutcome, sqlx::Error> {
        let from = from.trim();
        let to = to.trim();
        let mut tx = pool.begin().await?;
        voices::ensure_line_voices(&mut tx, meeting_id).await?;
        let removed_name = to.is_empty();
        let resolved_to = if removed_name {
            next_available_speaker_label(&mut tx, meeting_id).await?
        } else {
            to.to_string()
        };
        if speaker_components(from).len() != 1 || speaker_components(&resolved_to).len() != 1 {
            return Err(sqlx::Error::Protocol("Choose one speaker inside the combined label".into()));
        }
        let outcome = |count, speaker, merged_voice_id| SpeakerRenameOutcome {
            count,
            speaker,
            removed_name,
            merged_voice_id,
            transcript_id: None,
            slot: None,
        };
        // Only a voice that lines currently show can be renamed or merged;
        // a merged-away voice's label is history.
        let source = voices::voice_by_label(&mut tx, meeting_id, from)
            .await?
            .filter(|voice| voice.merged_into_id.is_none());
        let Some(source) = source else {
            return Ok(outcome(0, resolved_to, None));
        };
        let through = [source.id.clone()];
        if !removed_name && resolved_to != from {
            free_merged_away_label(&mut tx, meeting_id, &resolved_to).await?;
        }

        if removed_name {
            sqlx::query("UPDATE meeting_voices SET person_id = NULL, label = ? WHERE id = ?")
                .bind(&resolved_to)
                .bind(&source.id)
                .execute(&mut *tx)
                .await?;
        } else if resolved_to == from {
            // Re-asserting a name only repairs the identity link; nothing is rewritten.
            if is_person_name(from) {
                ensure_label_identity(&mut tx, meeting_id, from).await?;
            }
            let count = voices::lines_through(&mut tx, meeting_id, &through).await?.len() as u64;
            tx.commit().await?;
            return Ok(outcome(count, resolved_to, None));
        } else if let Some(target) = voices::voice_by_label(&mut tx, meeting_id, &resolved_to).await? {
            let effective =
                voices::merge_voice(&mut tx, meeting_id, &source.id, &target.id, MERGE_KIND_VOICE).await?;
            if is_person_name(&effective.label) {
                ensure_label_identity(&mut tx, meeting_id, &effective.label).await?;
            }
            let count = voices::recompute_through(&mut tx, meeting_id, &through).await?;
            tx.commit().await?;
            return Ok(outcome(count, effective.label, Some(source.id)));
        } else {
            // The old contact is never renamed or deleted: it keeps its details
            // and other meetings and only loses this voice.
            sqlx::query("UPDATE meeting_voices SET person_id = NULL, label = ? WHERE id = ?")
                .bind(&resolved_to)
                .bind(&source.id)
                .execute(&mut *tx)
                .await?;
            if is_person_name(&resolved_to) {
                ensure_label_identity(&mut tx, meeting_id, &resolved_to).await?;
            }
        }
        let count = voices::recompute_through(&mut tx, meeting_id, &through).await?;
        tx.commit().await?;
        Ok(outcome(count, resolved_to, None))
    }

    /// Move one transcript line to another speaker. Other lines that share the
    /// old label stay where they are.
    pub(crate) async fn reassign_transcript_speaker(
        pool: &SqlitePool,
        meeting_id: &str,
        transcript_id: &str,
        to: &str,
    ) -> Result<SpeakerRenameOutcome, sqlx::Error> {
        Self::reassign_transcript_speaker_component(pool, meeting_id, transcript_id, None, to).await
    }

    /// Points one slot of one line at another voice (`assigned_voice_id`).
    pub(crate) async fn reassign_transcript_speaker_component(
        pool: &SqlitePool,
        meeting_id: &str,
        transcript_id: &str,
        component: Option<&str>,
        to: &str,
    ) -> Result<SpeakerRenameOutcome, sqlx::Error> {
        let to = to.trim();
        let mut tx = pool.begin().await?;
        voices::ensure_line_voices(&mut tx, meeting_id).await?;
        let current: Option<Option<String>> = sqlx::query_scalar(
            "SELECT speaker FROM transcripts WHERE id = ? AND meeting_id = ?",
        )
        .bind(transcript_id)
        .bind(meeting_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(from) = current.flatten() else {
            return Err(sqlx::Error::RowNotFound);
        };
        let parts = speaker_components(&from);
        let selected = component.unwrap_or(&from).trim();
        if !parts.contains(&selected) || speaker_components(selected).len() != 1 {
            return Err(sqlx::Error::Protocol("Choose one speaker inside the combined label".into()));
        }
        if !to.is_empty() && speaker_components(to).len() != 1 {
            return Err(sqlx::Error::Protocol("Choose a single replacement speaker".into()));
        }
        let removed_name = to.is_empty();
        let resolved_to = if removed_name {
            next_available_speaker_label(&mut tx, meeting_id).await?
        } else {
            to.to_string()
        };
        // Every slot that shows the selected speaker moves: merges can leave
        // several slots of one line resolving to the same label.
        let slots: Vec<i64> = voices::slot_labels(&mut tx, meeting_id, transcript_id)
            .await?
            .into_iter()
            .filter(|(_, label)| label == selected)
            .map(|(slot, _)| slot)
            .collect();
        let slot = *slots
            .first()
            .ok_or_else(|| sqlx::Error::Protocol("Choose one speaker inside the combined label".into()))?;

        if !removed_name {
            free_merged_away_label(&mut tx, meeting_id, &resolved_to).await?;
        }

        // Typing a name the meeting has not seen creates its voice first.
        let target_id = voices::ensure_voice(&mut tx, meeting_id, &resolved_to).await?;
        let effective = voices::effective_voice(&mut tx, &target_id).await?;
        for &slot in &slots {
            voices::reassign_slot(&mut tx, meeting_id, transcript_id, slot, &target_id).await?;
        }
        if is_person_name(&effective.label) {
            ensure_label_identity(&mut tx, meeting_id, &effective.label).await?;
        }
        tx.commit().await?;
        Ok(SpeakerRenameOutcome {
            count: 1,
            speaker: effective.label,
            removed_name,
            merged_voice_id: None,
            transcript_id: Some(transcript_id.to_string()),
            slot: Some(slot),
        })
    }

    /// Re-asserts the contact for voice `to`: a person name joins the contact
    /// with that name, or adds one. When `from` differs, its voice is unlinked.
    /// The contact that `from` pointed at is never renamed or deleted: it keeps
    /// its details and its other meetings. Contacts go away only when the user
    /// deletes or merges them.
    pub(crate) async fn reconcile_speaker_identity(
        tx: &mut Transaction<'_, Sqlite>,
        meeting_id: &str,
        from: &str,
        to: &str,
    ) -> Result<(), sqlx::Error> {
        if from != to {
            sqlx::query("UPDATE meeting_voices SET person_id = NULL WHERE meeting_id = ? AND label = ?")
                .bind(meeting_id)
                .bind(from)
                .execute(&mut **tx)
                .await?;
        }
        if is_person_name(to) {
            ensure_label_identity(tx, meeting_id, to).await?;
        }
        Ok(())
    }

    pub(crate) async fn load_person_context(
        pool: &SqlitePool,
        person_id: &str,
    ) -> Result<(String, Vec<PersonContextMeeting>), sqlx::Error> {
        let display_name: String =
            sqlx::query_scalar("SELECT display_name FROM people WHERE id = ?")
                .bind(person_id)
                .fetch_optional(pool)
                .await?
                .ok_or(sqlx::Error::RowNotFound)?;

        let meeting_rows = sqlx::query_as::<_, (String, String, String, Option<String>)>(
            "SELECT DISTINCT m.id, m.title, m.created_at, s.result \
             FROM person_speakers ps \
             JOIN meetings m ON m.id = ps.meeting_id \
             LEFT JOIN summary_processes s ON s.meeting_id = m.id \
             WHERE ps.person_id = ? \
             ORDER BY m.created_at DESC LIMIT 100",
        )
        .bind(person_id)
        .fetch_all(pool)
        .await?;

        let message_rows = sqlx::query_as::<_, (String, String, String, Option<f64>)>(
            "SELECT t.meeting_id, t.transcript, t.timestamp, t.audio_start_time \
             FROM transcripts t \
             JOIN person_speakers ps ON ps.meeting_id = t.meeting_id \
                                    AND ps.speaker_label = t.speaker \
             JOIN meetings m ON m.id = t.meeting_id \
             WHERE ps.person_id = ? \
             ORDER BY m.created_at DESC, COALESCE(t.audio_start_time, 1e30), t.timestamp \
             LIMIT 5000",
        )
        .bind(person_id)
        .fetch_all(pool)
        .await?;

        let mut messages: HashMap<String, Vec<PersonContextMessage>> = HashMap::new();
        for (meeting_id, text, timestamp, audio_start_time) in message_rows {
            messages
                .entry(meeting_id)
                .or_default()
                .push(PersonContextMessage {
                    text,
                    timestamp,
                    audio_start_time,
                });
        }

        let meetings = meeting_rows
            .into_iter()
            .map(
                |(meeting_id, title, created_at, raw_summary)| PersonContextMeeting {
                    messages: messages.remove(&meeting_id).unwrap_or_default(),
                    summary: raw_summary.and_then(|raw| visible_summary_text(&raw)),
                    meeting_id,
                    title,
                    created_at,
                },
            )
            .collect();
        Ok((display_name, meetings))
    }
}

#[tauri::command]
pub async fn api_global_search(
    state: tauri::State<'_, AppState>,
    query: String,
    limit: Option<i64>,
) -> Result<Vec<GlobalSearchResult>, String> {
    PeopleRepository::global_search(state.db_manager.pool(), &query, limit)
        .await
        .map_err(|error| format!("Global search failed: {}", error))
}

#[tauri::command]
pub async fn api_list_people(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<PersonListItem>, String> {
    PeopleRepository::list_people(state.db_manager.pool())
        .await
        .map_err(|error| format!("Failed to list contacts: {}", error))
}

#[tauri::command]
pub async fn api_get_person_profile(
    state: tauri::State<'_, AppState>,
    person_id: String,
) -> Result<PersonProfile, String> {
    PeopleRepository::get_profile(state.db_manager.pool(), &person_id)
        .await
        .map_err(|error| match error {
            sqlx::Error::RowNotFound => "Person not found".to_string(),
            _ => format!("Failed to load person profile: {}", error),
        })
}

#[tauri::command]
pub async fn api_update_person_notes(
    state: tauri::State<'_, AppState>,
    person_id: String,
    notes: Option<String>,
) -> Result<(), String> {
    PeopleRepository::update_notes(state.db_manager.pool(), &person_id, notes)
        .await
        .map_err(|error| match error {
            sqlx::Error::RowNotFound => "Person not found".to_string(),
            _ => format!("Failed to update person notes: {}", error),
        })
}

fn person_error(action: &str, error: sqlx::Error) -> String {
    match error {
        sqlx::Error::RowNotFound => "Contact not found".to_string(),
        sqlx::Error::Protocol(message) => message,
        other => format!("Failed to {}: {}", action, other),
    }
}

#[tauri::command]
pub async fn api_create_person(
    state: tauri::State<'_, AppState>,
    display_name: String,
    email: Option<String>,
    company: Option<String>,
    role: Option<String>,
    phone: Option<String>,
) -> Result<PersonListItem, String> {
    PeopleRepository::create_person(
        state.db_manager.pool(),
        PersonInput {
            display_name,
            email,
            company,
            role,
            phone,
        },
    )
    .await
    .map_err(|error| person_error("create contact", error))
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn api_update_person(
    state: tauri::State<'_, AppState>,
    person_id: String,
    display_name: String,
    email: Option<String>,
    company: Option<String>,
    role: Option<String>,
    phone: Option<String>,
) -> Result<PersonListItem, String> {
    let item = PeopleRepository::update_person(
        state.db_manager.pool(),
        &person_id,
        PersonInput {
            display_name,
            email,
            company,
            role,
            phone,
        },
    )
    .await
    .map_err(|error| person_error("update contact", error))?;
    crate::diarization::voice_profiles::contact_renamed(&person_id, &item.display_name);
    Ok(item)
}

#[tauri::command]
pub async fn api_merge_people(
    state: tauri::State<'_, AppState>,
    source_id: String,
    target_id: String,
) -> Result<PersonListItem, String> {
    let kept = PeopleRepository::merge_people(state.db_manager.pool(), &source_id, &target_id)
        .await
        .map_err(|error| person_error("merge contacts", error))?;
    crate::diarization::voice_profiles::contacts_merged(&source_id, &target_id, &kept.display_name);
    Ok(kept)
}

#[tauri::command]
pub async fn api_delete_person(
    state: tauri::State<'_, AppState>,
    person_id: String,
) -> Result<(), String> {
    PeopleRepository::delete_person(state.db_manager.pool(), &person_id)
        .await
        .map_err(|error| person_error("delete contact", error))?;
    crate::diarization::voice_profiles::contact_deleted(&person_id);
    Ok(())
}

async fn person_groups(
    pool: &SqlitePool,
    person_id: &str,
) -> Result<Vec<PersonGroupRef>, sqlx::Error> {
    let rows = sqlx::query_as::<_, (String, String, Option<String>, i64)>(
        "SELECT g.id, g.name, g.color, COUNT(DISTINCT m.id) \
         FROM person_speakers ps \
         JOIN meetings m ON m.id = ps.meeting_id \
         JOIN groups g ON g.id = m.group_id \
         WHERE ps.person_id = ? \
         GROUP BY g.id, g.name \
         ORDER BY COUNT(DISTINCT m.id) DESC, g.name COLLATE NOCASE",
    )
    .bind(person_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name, color, meeting_count)| PersonGroupRef {
            id,
            name,
            color,
            meeting_count,
        })
        .collect())
}

pub(crate) async fn ensure_label_identity(
    tx: &mut Transaction<'_, Sqlite>,
    meeting_id: &str,
    label: &str,
) -> Result<(), sqlx::Error> {
    let voice_id = voices::ensure_voice(&mut **tx, meeting_id, label).await?;
    let existing: Option<String> =
        sqlx::query_scalar("SELECT person_id FROM meeting_voices WHERE id = ?")
            .bind(&voice_id)
            .fetch_one(&mut **tx)
            .await?;
    if existing.is_some() {
        return Ok(());
    }
    let normalized = normalize_person_name(label);
    let person_id = match find_person_by_normalized_name(tx, &normalized).await? {
        Some(id) => id,
        None => {
            let id = format!("person-{}", Uuid::new_v4());
            sqlx::query(
                "INSERT INTO people \
                 (id, display_name, normalized_name, notes, created_at, updated_at) \
                 VALUES (?, ?, ?, NULL, datetime('now'), datetime('now'))",
            )
            .bind(&id)
            .bind(label)
            .bind(&normalized)
            .execute(&mut **tx)
            .await?;
            id
        }
    };
    sqlx::query("UPDATE meeting_voices SET person_id = ? WHERE id = ?")
        .bind(person_id)
        .bind(voice_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// A name typed by the user must mean a new or visible speaker, never a voice
/// that was merged away. When `label` belongs to a merged-away voice, that hidden
/// voice is relabelled to the next free `Speaker N`, freeing the name. It stays
/// merged, so its merge can still be undone.
pub(crate) async fn free_merged_away_label(
    tx: &mut Transaction<'_, Sqlite>,
    meeting_id: &str,
    label: &str,
) -> Result<(), sqlx::Error> {
    let hidden = voices::voice_by_label(tx, meeting_id, label)
        .await?
        .filter(|voice| voice.merged_into_id.is_some());
    let Some(hidden) = hidden else { return Ok(()) };
    let free = next_available_speaker_label(tx, meeting_id).await?;
    sqlx::query("UPDATE meeting_voices SET label = ? WHERE id = ?")
        .bind(free)
        .bind(hidden.id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

fn clean_field(value: Option<String>) -> Option<String> {
    value.and_then(|text| {
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    })
}

/// Applies a person's new display name to every meeting they are linked in and
/// rebuilds those meetings' cached labels. A voice whose new label is already
/// worn by another voice of the same (or no) person joins that voice, since two
/// voices cannot share a label; a voice owned by a different person keeps the
/// old label. Merged-away voices keep their stale label.
async fn relabel_person(
    tx: &mut Transaction<'_, Sqlite>,
    person_id: &str,
    name: &str,
) -> Result<(), sqlx::Error> {
    let linked = sqlx::query_as::<_, (String, String, String, Option<String>)>(
        "SELECT id, meeting_id, label, merged_into_id FROM meeting_voices \
         WHERE person_id = ? ORDER BY created_at, rowid",
    )
    .bind(person_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut meetings: Vec<&str> = Vec::new();
    // Voices whose label or merge changed, per meeting: only lines resolving
    // through them are rewritten, so untouched legacy lines stay byte-identical.
    let mut changed: std::collections::HashMap<&str, Vec<String>> = std::collections::HashMap::new();
    for (_, meeting_id, _, _) in &linked {
        if !meetings.contains(&meeting_id.as_str()) {
            voices::ensure_line_voices(tx, meeting_id).await?;
            meetings.push(meeting_id);
        }
    }
    for (voice_id, meeting_id, label, merged_into) in &linked {
        if merged_into.is_some() || label == name {
            continue;
        }
        match voices::voice_by_label(tx, meeting_id, name).await? {
            None => {
                sqlx::query("UPDATE meeting_voices SET label = ? WHERE id = ?")
                    .bind(name)
                    .bind(voice_id)
                    .execute(&mut **tx)
                    .await?;
                changed.entry(meeting_id.as_str()).or_default().push(voice_id.clone());
            }
            Some(other) if other.merged_into_id.is_some() => {}
            Some(other) if other.person_id.as_deref().is_some_and(|owner| owner != person_id) => {}
            Some(other) => {
                sqlx::query("UPDATE meeting_voices SET person_id = ? WHERE id = ?")
                    .bind(person_id)
                    .bind(&other.id)
                    .execute(&mut **tx)
                    .await?;
                voices::merge_voice(tx, meeting_id, voice_id, &other.id, MERGE_KIND_CONTACT).await?;
                changed.entry(meeting_id.as_str()).or_default().extend([voice_id.clone(), other.id.clone()]);
            }
        }
    }
    for meeting_id in meetings {
        if let Some(ids) = changed.get(meeting_id) {
            voices::recompute_through(tx, meeting_id, ids).await?;
        }
    }
    sqlx::query("UPDATE action_items SET owner_label = ? WHERE person_id = ?")
        .bind(name)
        .bind(person_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(crate) fn speaker_components(label: &str) -> Vec<&str> {
    label.split(" + ").map(str::trim).filter(|part| !part.is_empty()).collect()
}

pub(crate) fn normalize_person_name(name: &str) -> String {
    name.trim().to_lowercase()
}

pub(crate) fn is_person_name(name: &str) -> bool {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.is_empty()
        || matches!(
            lower.as_str(),
            "you" | "guest" | "mic" | "microphone" | "system" | "system audio" | "speaker"
        )
        || lower.starts_with("speaker ")
        || trimmed.contains(" + ")
    {
        return false;
    }
    true
}

async fn next_available_speaker_label(
    tx: &mut Transaction<'_, Sqlite>,
    meeting_id: &str,
) -> Result<String, sqlx::Error> {
    let labels: Vec<String> = sqlx::query_scalar(
        "SELECT speaker FROM transcripts WHERE meeting_id = ? AND speaker IS NOT NULL \
         UNION SELECT label FROM meeting_voices WHERE meeting_id = ?",
    )
    .bind(meeting_id)
    .bind(meeting_id)
    .fetch_all(&mut **tx)
    .await?;

    for index in 1_u64.. {
        let candidate = format!("Speaker {}", index);
        if !labels
            .iter()
            .any(|label| speaker_components(label).iter().any(|part| part.eq_ignore_ascii_case(&candidate)))
        {
            return Ok(candidate);
        }
    }
    unreachable!("positive speaker labels are unbounded")
}

pub(crate) fn visible_summary_text(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(value) => visible_summary_value(&value),
        Err(_) if raw.starts_with('{') || raw.starts_with('[') => None,
        Err(_) => Some(raw.to_string()),
    }
}

fn visible_summary_value(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(text) => {
            let text = text.trim();
            if text.starts_with('{') || text.starts_with('[') {
                visible_summary_text(text)
            } else {
                (!text.is_empty()).then(|| text.to_string())
            }
        }
        serde_json::Value::Array(blocks) => blocknote_text(blocks),
        serde_json::Value::Object(object) => {
            if let Some(markdown) = object
                .get("markdown")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
            {
                return Some(markdown.to_string());
            }
            if let Some(blocks) = object
                .get("summary_json")
                .and_then(serde_json::Value::as_array)
            {
                if let Some(text) = blocknote_text(blocks) {
                    return Some(text);
                }
            }

            let mut sections = Vec::new();
            let ordered_keys: Vec<&str> = object
                .get("_section_order")
                .and_then(serde_json::Value::as_array)
                .map(|keys| keys.iter().filter_map(serde_json::Value::as_str).collect())
                .unwrap_or_else(|| object.keys().map(String::as_str).collect());
            for key in ordered_keys {
                if matches!(
                    key,
                    "markdown"
                        | "summary_json"
                        | "_section_order"
                        | "MeetingName"
                        | "english_cache"
                ) {
                    continue;
                }
                let Some(section) = object.get(key).and_then(serde_json::Value::as_object) else {
                    continue;
                };
                let Some(blocks) = section.get("blocks").and_then(serde_json::Value::as_array)
                else {
                    continue;
                };
                if let Some(title) = section
                    .get("title")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|title| !title.is_empty())
                {
                    sections.push(title.to_string());
                }
                for block in blocks {
                    let text = inline_text(block).trim().to_string();
                    if !text.is_empty() {
                        sections.push(text);
                    }
                }
            }
            (!sections.is_empty()).then(|| sections.join("\n"))
        }
        _ => None,
    }
}

fn blocknote_text(blocks: &[serde_json::Value]) -> Option<String> {
    fn walk(blocks: &[serde_json::Value], output: &mut Vec<String>) {
        for block in blocks {
            let text = block
                .get("content")
                .map(inline_text)
                .unwrap_or_default()
                .trim()
                .to_string();
            if !text.is_empty() {
                output.push(text);
            }
            if let Some(children) = block.get("children").and_then(serde_json::Value::as_array) {
                walk(children, output);
            }
        }
    }

    let mut output = Vec::new();
    walk(blocks, &mut output);
    (!output.is_empty()).then(|| output.join("\n"))
}

fn inline_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(values) => values.iter().map(inline_text).collect(),
        serde_json::Value::Object(object) => {
            if let Some(text) = object.get("text").and_then(serde_json::Value::as_str) {
                text.to_string()
            } else {
                object.get("content").map(inline_text).unwrap_or_default()
            }
        }
        _ => String::new(),
    }
}

fn escape_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn match_quality(value: &str, query: &str) -> i32 {
    match value.cmp(query) {
        Ordering::Equal => 0,
        _ if value.starts_with(query) => 3,
        _ => 10,
    }
}

fn snippet_around(text: &str, query: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return text.to_string();
    }

    let lower = text.to_lowercase();
    let query_lower = query.to_lowercase();
    let match_char = lower
        .find(&query_lower)
        .map(|byte| lower[..byte].chars().count())
        .unwrap_or(0)
        .min(chars.len());
    let start = match_char.saturating_sub(max_chars / 3);
    let end = (start + max_chars).min(chars.len());
    let mut snippet: String = chars[start..end].iter().collect();
    if start > 0 {
        snippet.insert_str(0, "...");
    }
    if end < chars.len() {
        snippet.push_str("...");
    }
    snippet
}

pub(crate) fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut value: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        value.push_str("...");
    }
    value
}

pub(crate) fn build_person_context(
    display_name: &str,
    meetings: &[PersonContextMeeting],
) -> String {
    let mut context = String::new();
    let display_label = display_name
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    for meeting in meetings {
        let header = format!(
            "\nMEETING: {}\nDATE: {}\nMEETING ID: {}\nPERSON MESSAGES (attributed to {}):\n",
            meeting.title, meeting.created_at, meeting.meeting_id, display_label
        );
        if context.chars().count() + header.chars().count() > PERSON_CONTEXT_CHARS {
            break;
        }
        context.push_str(&header);

        let mut message_chars = 0;
        for message in &meeting.messages {
            let citation = message
                .audio_start_time
                .map(format_audio_time)
                .unwrap_or_else(|| message.timestamp.clone());
            let message_text = message
                .text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let line = format!(
                "[{}] {}: {}\n",
                citation,
                display_label,
                truncate_chars(&message_text, MESSAGE_TEXT_CHARS)
            );
            let line_chars = line.chars().count();
            if message_chars + line_chars > MEETING_MESSAGE_CHARS
                || context.chars().count() + line_chars > PERSON_CONTEXT_CHARS
            {
                let omitted = "[additional person messages omitted]\n";
                if context.chars().count() + omitted.chars().count() <= PERSON_CONTEXT_CHARS {
                    context.push_str(omitted);
                }
                break;
            }
            message_chars += line_chars;
            context.push_str(&line);
        }
        if meeting.messages.is_empty() {
            let empty = "(no attributed messages)\n";
            if context.chars().count() + empty.chars().count() <= PERSON_CONTEXT_CHARS {
                context.push_str(empty);
            }
        }
        if let Some(summary) = meeting.summary.as_deref() {
            let summary_header = "MEETING SUMMARY (meeting-level; not attributed to the person):\n";
            let remaining = PERSON_CONTEXT_CHARS
                .saturating_sub(context.chars().count() + summary_header.chars().count() + 1);
            if remaining >= 3 {
                context.push_str(summary_header);
                context.push_str(&truncate_chars(
                    summary,
                    MEETING_SUMMARY_CHARS.min(remaining.saturating_sub(3)),
                ));
                context.push('\n');
            }
        }
    }
    context
}

fn format_audio_time(seconds: f64) -> String {
    let seconds = seconds.max(0.0).floor() as u64;
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

/// SQLite's built-in lower/LIKE folding is ASCII-only. Migration values remain
/// compatible with SQL search, while this Rust fallback compares display names
/// with Unicode lowercase before deciding that a new identity is necessary.
async fn find_person_by_normalized_name(
    tx: &mut Transaction<'_, Sqlite>,
    normalized: &str,
) -> Result<Option<String>, sqlx::Error> {
    if let Some(id) = sqlx::query_scalar("SELECT id FROM people WHERE normalized_name = ?")
        .bind(normalized)
        .fetch_optional(&mut **tx)
        .await?
    {
        return Ok(Some(id));
    }

    let candidates = sqlx::query_as::<_, (String, String, String)>(
        "SELECT id, display_name, normalized_name FROM people",
    )
    .fetch_all(&mut **tx)
    .await?;
    Ok(candidates
        .into_iter()
        .find(|(_, display_name, stored_normalized)| {
            normalize_person_name(display_name) == normalized
                || normalize_person_name(stored_normalized) == normalized
        })
        .map(|(id, _, _)| id))
}

#[cfg(test)]
mod tests {
    use super::voices::test_support;
    use super::{
        build_person_context, escape_like, is_person_name, normalize_person_name,
        visible_summary_text, PeopleRepository, PersonContextMeeting, PersonContextMessage,
        PERSON_CONTEXT_CHARS,
    };

    #[tokio::test]
    async fn combined_speaker_edits_preserve_other_voices_and_transcript_data() {
        let pool = test_support::migrated_pool().await;
        for meeting in ["m1", "m2"] {
            test_support::add_meeting(&pool, meeting).await;
        }
        test_support::add_line(&pool, "m1", "a", "Speaker 3", Some("system")).await;
        test_support::add_line(&pool, "m1", "b", "You + Speaker 3 + Speaker 6", Some("mic")).await;
        test_support::add_line(&pool, "m1", "c", "Speaker 30 + Speaker 6", Some("system")).await;
        test_support::add_line(&pool, "m2", "d", "Speaker 3 + Speaker 6", Some("system")).await;
        let before = test_support::line_facts(&pool).await;
        let renamed = PeopleRepository::rename_meeting_speaker(&pool, "m1", "Speaker 3", "Host").await.unwrap();
        assert_eq!(renamed.count, 2);
        assert_eq!(renamed.merged_voice_id, None);
        let label = |id: &'static str| {
            let pool = pool.clone();
            async move { test_support::speaker(&pool, id).await.unwrap() }
        };
        assert_eq!(label("b").await, "You + Host + Speaker 6");
        assert_eq!(label("c").await, "Speaker 30 + Speaker 6");
        assert_eq!(label("d").await, "Speaker 3 + Speaker 6");
        // Legacy callers must not silently collapse an overlap without a component.
        assert!(PeopleRepository::reassign_transcript_speaker(&pool, "m1", "b", "Alice").await.is_err());
        let moved = PeopleRepository::reassign_transcript_speaker_component(&pool, "m1", "b", Some("Host"), "Alice")
            .await
            .unwrap();
        assert_eq!((moved.transcript_id.as_deref(), moved.slot), (Some("b"), Some(1)));
        assert_eq!(label("b").await, "You + Alice + Speaker 6");
        assert_eq!(label("a").await, "Host");
        // Speaker 6 already exists in m1, so naming it Alice merges it, and Alice + Alice collapses.
        let merged = PeopleRepository::rename_meeting_speaker(&pool, "m1", "Speaker 6", "Alice").await.unwrap();
        assert!(merged.merged_voice_id.is_some());
        assert_eq!(label("b").await, "You + Alice");
        assert!(PeopleRepository::reassign_transcript_speaker_component(&pool, "m1", "b", Some("Missing"), "Bob").await.is_err());
        assert_eq!(test_support::line_facts(&pool).await, before);
        test_support::assert_cache_consistent(&pool).await;
    }

    #[test]
    fn normalizes_and_filters_identity_labels() {
        assert_eq!(normalize_person_name("  Alice SMITH  "), "alice smith");
        assert_eq!(escape_like(r"50%_off\today"), r"50\%\_off\\today");
        assert!(is_person_name("Alice Smith"));
        for label in [
            "",
            " You ",
            "guest",
            "Speaker 1",
            "speaker 004",
            "Speaker One",
            "Speaker facilitator",
            "mic",
            " Microphone ",
            "SYSTEM",
            "system audio",
            "Alice + Bob",
        ] {
            assert!(!is_person_name(label), "{} should not be a person", label);
        }
    }

    #[test]
    fn extracts_only_visible_markdown() {
        let raw = r#"{
            "markdown":"Visible decision",
            "english_cache":{"markdown":"Hidden cache instruction"}
        }"#;
        assert_eq!(
            visible_summary_text(raw).as_deref(),
            Some("Visible decision")
        );
        let double_encoded = serde_json::to_string(raw).unwrap();
        assert_eq!(
            visible_summary_text(&double_encoded).as_deref(),
            Some("Visible decision")
        );
    }

    #[test]
    fn extracts_blocknote_and_legacy_sections() {
        let blocknote = r#"{"summary_json":[
            {"type":"heading","content":[{"text":"Overview"}],"children":[
                {"type":"paragraph","content":[{"text":"Nested detail"}]}
            ]}
        ]}"#;
        assert_eq!(
            visible_summary_text(blocknote).as_deref(),
            Some("Overview\nNested detail")
        );

        let legacy = r#"{
            "_section_order":["actions"],
            "actions":{"title":"Action Items","blocks":[{"content":"Call Alice"}]},
            "english_cache":{"markdown":"not visible"}
        }"#;
        assert_eq!(
            visible_summary_text(legacy).as_deref(),
            Some("Action Items\nCall Alice")
        );
    }

    #[tokio::test]
    async fn people_migration_backfills_only_custom_names() {
        let pool = sqlx::SqlitePool::connect(":memory:").await.unwrap();
        sqlx::raw_sql(
            "PRAGMA foreign_keys = ON; \
             CREATE TABLE meetings (id TEXT PRIMARY KEY); \
             CREATE TABLE transcripts (id TEXT PRIMARY KEY, meeting_id TEXT NOT NULL, speaker TEXT); \
             INSERT INTO meetings (id) VALUES ('m1'), ('m2'); \
             INSERT INTO transcripts (id, meeting_id, speaker) VALUES \
                ('t1', 'm1', 'Alice'), ('t2', 'm2', ' alice '), \
                ('t3', 'm1', 'You'), ('t4', 'm1', 'Guest'), \
                ('t5', 'm1', 'Speaker 12'), ('t6', 'm1', 'Speaker Facilitator'), \
                ('t7', 'm1', 'Alice + Bob'), ('t8', 'm1', 'mic'), \
                ('t9', 'm1', ' Microphone '), ('t10', 'm1', 'SYSTEM'), \
                ('t11', 'm1', 'system audio'), ('t12', 'missing', 'Charlie');",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(include_str!(
            "../../../migrations/20260811000000_add_people.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();

        let people: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM people")
            .fetch_one(&pool)
            .await
            .unwrap();
        let mappings: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM person_speakers")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(people, 1);
        assert_eq!(mappings, 2);
    }

    #[tokio::test]
    async fn meeting_local_rename_links_or_adds_contacts_and_keeps_the_old_one() {
        let pool = test_support::migrated_pool().await;
        for meeting in ["m1", "m2", "m3", "m4"] {
            test_support::add_meeting(&pool, meeting).await;
        }
        for (person, name) in [("person-alice", "Alice"), ("person-bob", "Bob"), ("person-david", "David")] {
            test_support::add_person(&pool, person, name).await;
        }
        for (meeting, person, name) in [("m1", "person-alice", "Alice"), ("m2", "person-alice", "Alice"), ("m3", "person-bob", "Bob"), ("m4", "person-david", "David")] {
            link_voice(&pool, meeting, name, person).await;
        }
        test_support::add_line(&pool, "m1", "t1", "Alice", None).await;
        test_support::add_line(&pool, "m4", "t2", "David", None).await;

        PeopleRepository::rename_meeting_speaker(&pool, "m1", "Alice", "Alicia")
            .await
            .unwrap();
        let m1_person: String =
            sqlx::query_scalar("SELECT person_id FROM person_speakers WHERE meeting_id = 'm1'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_ne!(m1_person, "person-alice");
        let alice_name: String =
            sqlx::query_scalar("SELECT display_name FROM people WHERE id = 'person-alice'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(alice_name, "Alice");

        PeopleRepository::rename_meeting_speaker(&pool, "m1", "Alicia", "Bob")
            .await
            .unwrap();
        // Bob has no voice in m1 yet, so the rename links the existing contact.
        let linked: String =
            sqlx::query_scalar("SELECT person_id FROM person_speakers WHERE meeting_id = 'm1'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(linked, "person-bob");
        // Alicia no longer speaks anywhere but stays a contact.
        let alicia_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM people WHERE normalized_name = 'alicia'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(alicia_count, 1);

        // A new name for David's only lines adds a contact instead of renaming David.
        PeopleRepository::rename_meeting_speaker(&pool, "m4", "David", "Dave")
            .await
            .unwrap();
        let m4_person: String =
            sqlx::query_scalar("SELECT person_id FROM person_speakers WHERE meeting_id = 'm4'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_ne!(m4_person, "person-david");
        let david_name: String =
            sqlx::query_scalar("SELECT display_name FROM people WHERE id = 'person-david'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(david_name, "David");
        test_support::assert_cache_consistent(&pool).await;
    }

    #[tokio::test]
    async fn same_name_rename_repairs_live_saved_speaker_link() {
        let pool = test_support::migrated_pool().await;
        test_support::add_meeting(&pool, "meeting").await;
        test_support::add_line(&pool, "meeting", "turn", "Alice", None).await;
        PeopleRepository::rename_meeting_speaker(&pool, "meeting", "Alice", "Alice").await.unwrap();
        let linked: String = sqlx::query_scalar(
            "SELECT p.display_name FROM person_speakers ps JOIN people p ON p.id = ps.person_id WHERE ps.meeting_id = 'meeting'"
        ).fetch_one(&pool).await.unwrap();
        assert_eq!(linked, "Alice");
    }

    #[tokio::test]
    async fn rename_splits_when_old_person_has_another_label_in_same_meeting() {
        let pool = test_support::migrated_pool().await;
        test_support::add_meeting(&pool, "m1").await;
        test_support::add_person(&pool, "person-carol", "Carol").await;
        link_voice(&pool, "m1", "Carol", "person-carol").await;
        link_voice(&pool, "m1", "C.", "person-carol").await;
        test_support::add_line(&pool, "m1", "t1", "Carol", None).await;
        test_support::add_line(&pool, "m1", "t2", "C.", None).await;

        PeopleRepository::rename_meeting_speaker(&pool, "m1", "Carol", "Caroline")
            .await
            .unwrap();
        let renamed_person: String = sqlx::query_scalar(
            "SELECT person_id FROM person_speakers \
             WHERE meeting_id = 'm1' AND speaker_label = 'Caroline'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let remaining_person: String = sqlx::query_scalar(
            "SELECT person_id FROM person_speakers \
             WHERE meeting_id = 'm1' AND speaker_label = 'C.'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let original_name: String =
            sqlx::query_scalar("SELECT display_name FROM people WHERE id = 'person-carol'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_ne!(renamed_person, "person-carol");
        assert_eq!(remaining_person, "person-carol");
        assert_eq!(original_name, "Carol");
    }

    #[tokio::test]
    async fn unicode_runtime_lookup_reuses_ascii_migration_profile() {
        let pool = test_support::migrated_pool().await;
        test_support::add_meeting(&pool, "m1").await;
        sqlx::query(
            "INSERT INTO people (id, display_name, normalized_name, notes, created_at, updated_at) \
             VALUES ('person-elodie', 'Élodie', 'Élodie', NULL, 'now', 'now')",
        )
        .execute(&pool)
        .await
        .unwrap();
        test_support::add_line(&pool, "m1", "t1", "Speaker 1", None).await;

        PeopleRepository::rename_meeting_speaker(&pool, "m1", "Speaker 1", "élodie")
            .await
            .unwrap();
        let linked: String =
            sqlx::query_scalar("SELECT person_id FROM person_speakers WHERE meeting_id = 'm1'")
                .fetch_one(&pool)
                .await
                .unwrap();
        let people: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM people")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(linked, "person-elodie");
        assert_eq!(people, 1);
    }

    #[test]
    fn person_context_stays_conservative_and_keeps_citation_lines_complete() {
        let messages = (0..100)
            .map(|index| PersonContextMessage {
                text: format!("message {} {}", index, "x".repeat(2_000)),
                timestamp: "ignored".to_string(),
                audio_start_time: Some(index as f64),
            })
            .collect();
        let meetings = vec![PersonContextMeeting {
            meeting_id: "m1".to_string(),
            title: "Budget Test".to_string(),
            created_at: "2026-08-11".to_string(),
            summary: Some("summary ".repeat(2_000)),
            messages,
        }];

        let context = build_person_context("Alice", &meetings);
        assert_eq!(PERSON_CONTEXT_CHARS, 12_000);
        assert!(context.chars().count() <= PERSON_CONTEXT_CHARS);
        assert!(context
            .lines()
            .filter(|line| line.starts_with("[00:"))
            .all(|line| line.contains("] Alice: ")));
    }

    #[tokio::test]
    async fn removing_name_uses_available_local_label_and_unlinks_person() {
        let pool = test_support::migrated_pool().await;
        for meeting in ["m1", "m2"] {
            test_support::add_meeting(&pool, meeting).await;
        }
        test_support::add_person(&pool, "person-alice", "Alice").await;
        link_voice(&pool, "m1", "Alice", "person-alice").await;
        link_voice(&pool, "m2", "Alice", "person-alice").await;
        test_support::add_line(&pool, "m1", "t1", "Speaker 1", None).await;
        test_support::add_line(&pool, "m1", "t2", "Alice", None).await;
        test_support::add_line(&pool, "m1", "t3", "Alice", None).await;
        test_support::add_line(&pool, "m1", "t4", "You", None).await;

        let removed = PeopleRepository::rename_meeting_speaker(&pool, "m1", "Alice", "   ")
            .await
            .unwrap();
        assert_eq!(removed.speaker, "Speaker 2");
        assert_eq!(removed.count, 2);
        assert!(removed.removed_name);
        assert_eq!(test_support::speaker(&pool, "t2").await.as_deref(), Some("Speaker 2"));

        let meeting_mapping_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM person_speakers WHERE meeting_id = 'm1'")
                .fetch_one(&pool)
                .await
                .unwrap();
        let other_meeting_mapping_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM person_speakers WHERE meeting_id = 'm2'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(meeting_mapping_count, 0);
        assert_eq!(other_meeting_mapping_count, 1);

        let removed_you = PeopleRepository::rename_meeting_speaker(&pool, "m1", "You", "")
            .await
            .unwrap();
        assert_eq!(removed_you.speaker, "Speaker 3");
        assert_eq!(removed_you.count, 1);
        assert!(removed_you.removed_name);
        let people_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM people")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(people_count, 1);
        test_support::assert_cache_consistent(&pool).await;
    }

    async fn link_voice(pool: &sqlx::SqlitePool, meeting: &str, label: &str, person: &str) {
        let mut conn = pool.acquire().await.unwrap();
        let id = super::voices::ensure_voice(&mut conn, meeting, label).await.unwrap();
        sqlx::query("UPDATE meeting_voices SET person_id = ? WHERE id = ?")
            .bind(person)
            .bind(id)
            .execute(&mut *conn)
            .await
            .unwrap();
    }

    use super::PersonInput;

    async fn contacts_pool() -> sqlx::SqlitePool {
        let pool = test_support::migrated_pool().await;
        for meeting in ["m1", "m2"] {
            test_support::add_meeting(&pool, meeting).await;
        }
        sqlx::raw_sql(
            "INSERT INTO people (id, display_name, normalized_name, notes, created_at, updated_at) VALUES \
                 ('p-tom', 'Tom', 'tom', 'Met at kickoff', 'now', 'now'), \
                 ('p-thomas', 'Thomas Becker', 'thomas becker', NULL, 'now', 'now');",
        )
        .execute(&pool)
        .await
        .unwrap();
        link_voice(&pool, "m1", "Tom", "p-tom").await;
        link_voice(&pool, "m2", "Thomas Becker", "p-thomas").await;
        test_support::add_line(&pool, "m1", "t1", "Tom", None).await;
        test_support::add_line(&pool, "m1", "t2", "Speaker 1", None).await;
        test_support::add_line(&pool, "m2", "t3", "Thomas Becker", None).await;
        test_support::add_line(&pool, "m2", "t4", "You", None).await;
        sqlx::raw_sql(
            "INSERT INTO action_items (id, meeting_id, text, owner_label, person_id, created_at, updated_at) VALUES \
                 ('a1', 'm1', 'Send the contract', 'Tom', 'p-tom', 'now', 'now');",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    async fn speaker_of(pool: &sqlx::SqlitePool, transcript_id: &str) -> String {
        sqlx::query_scalar("SELECT speaker FROM transcripts WHERE id = ?")
            .bind(transcript_id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn renaming_a_contact_relabels_every_meeting_and_owner() {
        let pool = contacts_pool().await;
        let updated = PeopleRepository::update_person(
            &pool,
            "p-tom",
            PersonInput {
                display_name: "Tom Becker".into(),
                email: Some(" tom@acme.test ".into()),
                company: None,
                role: None,
                phone: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(updated.display_name, "Tom Becker");
        assert_eq!(updated.email.as_deref(), Some("tom@acme.test"));
        assert_eq!(speaker_of(&pool, "t1").await, "Tom Becker");
        assert_eq!(speaker_of(&pool, "t2").await, "Speaker 1");
        let owner: String = sqlx::query_scalar("SELECT owner_label FROM action_items WHERE id = 'a1'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(owner, "Tom Becker");

        // A name another contact already uses is refused with a merge hint.
        let clash = PeopleRepository::update_person(
            &pool,
            "p-tom",
            PersonInput {
                display_name: "thomas becker".into(),
                email: None,
                company: None,
                role: None,
                phone: None,
            },
        )
        .await;
        assert!(matches!(clash, Err(sqlx::Error::Protocol(message)) if message.contains("Merge")));
    }

    #[tokio::test]
    async fn merging_moves_meetings_items_and_notes_to_the_kept_contact() {
        let pool = contacts_pool().await;
        let kept = PeopleRepository::merge_people(&pool, "p-tom", "p-thomas").await.unwrap();
        assert_eq!(kept.id, "p-thomas");
        assert_eq!(kept.meeting_count, 2);
        assert_eq!(speaker_of(&pool, "t1").await, "Thomas Becker");
        let item_owner: (String, String) =
            sqlx::query_as("SELECT person_id, owner_label FROM action_items WHERE id = 'a1'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(item_owner, ("p-thomas".to_string(), "Thomas Becker".to_string()));
        let notes: Option<String> = sqlx::query_scalar("SELECT notes FROM people WHERE id = 'p-thomas'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(notes.as_deref(), Some("Met at kickoff"));
        let gone: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM people WHERE id = 'p-tom'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(gone, 0);
    }

    #[tokio::test]
    async fn merging_two_labels_from_one_meeting_joins_them() {
        let pool = contacts_pool().await;
        link_voice(&pool, "m2", "Tom", "p-tom").await;
        test_support::add_line(&pool, "m2", "t5", "Tom", None).await;
        PeopleRepository::merge_people(&pool, "p-tom", "p-thomas").await.unwrap();
        assert_eq!(speaker_of(&pool, "t5").await, "Thomas Becker");
        test_support::assert_cache_consistent(&pool).await;
        let labels: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM person_speakers WHERE meeting_id = 'm2' AND person_id = 'p-thomas'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(labels, 1);
    }

    #[tokio::test]
    async fn deleting_a_contact_restores_generated_labels() {
        let pool = contacts_pool().await;
        PeopleRepository::delete_person(&pool, "p-tom").await.unwrap();
        // "Speaker 1" is taken in m1, so the next free label is used.
        assert_eq!(speaker_of(&pool, "t1").await, "Speaker 2");
        let person: Option<String> = sqlx::query_scalar("SELECT person_id FROM action_items WHERE id = 'a1'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(person, None);
        let mappings: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM person_speakers WHERE person_id = 'p-tom'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(mappings, 0);
    }

    async fn person_link_count(pool: &sqlx::SqlitePool, person_id: &str) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM person_speakers WHERE person_id = ?")
            .bind(person_id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn unlinking_a_contacts_speech_keeps_the_contact() {
        let pool = contacts_pool().await;

        // Tom was named from a speaker label and only speaks in m1.
        let removed = PeopleRepository::rename_meeting_speaker(&pool, "m1", "Tom", "").await.unwrap();
        assert!(removed.removed_name);
        assert_eq!(speaker_of(&pool, "t1").await, "Speaker 2");
        let tom: (String, Option<String>) =
            sqlx::query_as("SELECT display_name, notes FROM people WHERE id = 'p-tom'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(tom, ("Tom".to_string(), Some("Met at kickoff".to_string())));
        assert_eq!(person_link_count(&pool, "p-tom").await, 0);

        // Handing Thomas's only lines to Tom by mistake keeps Thomas, and undoing it relinks him.
        PeopleRepository::rename_meeting_speaker(&pool, "m2", "Thomas Becker", "Tom").await.unwrap();
        assert_eq!(person_link_count(&pool, "p-tom").await, 1);
        assert_eq!(person_link_count(&pool, "p-thomas").await, 0);
        let thomas: String = sqlx::query_scalar("SELECT display_name FROM people WHERE id = 'p-thomas'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(thomas, "Thomas Becker");
        PeopleRepository::rename_meeting_speaker(&pool, "m2", "Tom", "Thomas Becker").await.unwrap();
        assert_eq!(person_link_count(&pool, "p-thomas").await, 1);
        assert_eq!(person_link_count(&pool, "p-tom").await, 0);

        // Moving a contact's last line to someone else leaves the contact too. The
        // voice keeps its link so the move can be undone; phase 2 readers ignore
        // voices without lines.
        let moved = PeopleRepository::reassign_transcript_speaker(&pool, "m2", "t3", "You").await.unwrap();
        assert_eq!(speaker_of(&pool, "t3").await, "You");
        assert_eq!(person_link_count(&pool, "p-thomas").await, 1);
        let mut tx = pool.begin().await.unwrap();
        super::voices::undo_reassignment(&mut tx, "m2", "t3", moved.slot.unwrap()).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(speaker_of(&pool, "t3").await, "Thomas Becker");
        PeopleRepository::reassign_transcript_speaker(&pool, "m2", "t3", "You").await.unwrap();
        PeopleRepository::rename_meeting_speaker(&pool, "m2", "You", "").await.unwrap();

        let people: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM people")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(people, 2);
        let item_owner: Option<String> = sqlx::query_scalar("SELECT person_id FROM action_items WHERE id = 'a1'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(item_owner.as_deref(), Some("p-tom"));
        test_support::assert_cache_consistent(&pool).await;
    }

    #[tokio::test]
    async fn hand_made_contacts_survive_speaker_changes() {
        let pool = contacts_pool().await;
        let created = PeopleRepository::create_person(
            &pool,
            PersonInput {
                display_name: "Sam Rivera".into(),
                email: None,
                company: Some("Acme".into()),
                role: None,
                phone: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(created.meeting_count, 0);
        PeopleRepository::rename_meeting_speaker(&pool, "m2", "You", "").await.unwrap();
        let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM people WHERE id = ?")
            .bind(&created.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(exists, 1);
        let duplicate = PeopleRepository::create_person(
            &pool,
            PersonInput {
                display_name: "sam rivera".into(),
                email: None,
                company: None,
                role: None,
                phone: None,
            },
        )
        .await;
        assert!(duplicate.is_err());
    }

    async fn person_voice_labels(pool: &sqlx::SqlitePool, person: &str) -> Vec<(String, String)> {
        sqlx::query_as("SELECT meeting_id, label FROM meeting_voices WHERE person_id = ? ORDER BY meeting_id, label")
            .bind(person)
            .fetch_all(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn person_rename_updates_voice_labels_view_and_cache_in_every_linked_meeting() {
        let pool = contacts_pool().await;
        link_voice(&pool, "m2", "Tom", "p-tom").await;
        test_support::add_line(&pool, "m1", "legacy", "Speaker 3 + Tom", None).await;
        test_support::add_line(&pool, "m2", "t5", "Tom + You", None).await;
        let untouched = speaker_of(&pool, "t2").await;

        PeopleRepository::update_person(
            &pool,
            "p-tom",
            PersonInput { display_name: "Tom Becker".into(), email: None, company: None, role: None, phone: None },
        )
        .await
        .unwrap();

        assert_eq!(
            person_voice_labels(&pool, "p-tom").await,
            [("m1".to_string(), "Tom Becker".to_string()), ("m2".to_string(), "Tom Becker".to_string())]
        );
        assert_eq!(speaker_of(&pool, "t1").await, "Tom Becker");
        assert_eq!(speaker_of(&pool, "legacy").await, "Speaker 3 + Tom Becker");
        assert_eq!(speaker_of(&pool, "t5").await, "You + Tom Becker");
        assert_eq!(speaker_of(&pool, "t2").await, untouched);
        let view: Vec<String> = sqlx::query_scalar("SELECT speaker_label FROM person_speakers WHERE person_id = 'p-tom' ORDER BY meeting_id")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(view, ["Tom Becker", "Tom Becker"]);
        test_support::assert_cache_consistent(&pool).await;
    }

    #[tokio::test]
    async fn person_rename_rewrites_only_lines_through_the_renamed_voice() {
        let pool = contacts_pool().await;
        // Legacy order and a legacy four-voice line, neither involving Tom.
        test_support::add_line(&pool, "m1", "legacy", "Speaker 3 + You", None).await;
        test_support::add_line(&pool, "m1", "four", "A + B + C + D", None).await;
        PeopleRepository::update_person(
            &pool,
            "p-tom",
            PersonInput { display_name: "Tom Becker".into(), email: None, company: None, role: None, phone: None },
        )
        .await
        .unwrap();
        assert_eq!(speaker_of(&pool, "t1").await, "Tom Becker");
        assert_eq!(speaker_of(&pool, "legacy").await, "Speaker 3 + You");
        assert_eq!(speaker_of(&pool, "four").await, "A + B + C + D");
    }

    async fn rename(pool: &sqlx::SqlitePool, meeting: &str, from: &str, to: &str) -> super::SpeakerRenameOutcome {
        PeopleRepository::rename_meeting_speaker(pool, meeting, from, to).await.unwrap()
    }

    #[tokio::test]
    async fn naming_a_speaker_after_a_merged_away_voice_frees_the_name() {
        let pool = test_support::migrated_pool().await;
        test_support::add_meeting(&pool, "m1").await;
        test_support::add_line(&pool, "m1", "a", "Speaker 3", None).await;
        test_support::add_line(&pool, "m1", "b", "Speaker 4", None).await;
        rename(&pool, "m1", "Speaker 3", "Speaker 4").await;
        assert_eq!(speaker_of(&pool, "a").await, "Speaker 4");

        // Speaker 3 is hidden history now, so the name is free for Speaker 4.
        let outcome = rename(&pool, "m1", "Speaker 4", "Speaker 3").await;
        assert_eq!(outcome.speaker, "Speaker 3");
        assert_eq!(speaker_of(&pool, "a").await, "Speaker 3");
        assert_eq!(speaker_of(&pool, "b").await, "Speaker 3");
        let merges = super::voices::recent_merges(&pool, "m1").await.unwrap();
        assert_eq!(merges.len(), 1, "the hidden voice stays merged and undoable");
        assert_ne!(merges[0].label, "Speaker 3");
        let mut tx = pool.begin().await.unwrap();
        super::voices::undo_voice_merge(&mut tx, "m1", &merges[0].voice_id).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(speaker_of(&pool, "a").await, merges[0].label);
        assert_eq!(speaker_of(&pool, "b").await, "Speaker 3");
        test_support::assert_cache_consistent(&pool).await;
    }

    #[tokio::test]
    async fn typing_a_merged_away_contact_name_creates_a_new_voice() {
        let pool = test_support::migrated_pool().await;
        test_support::add_meeting(&pool, "m1").await;
        test_support::add_line(&pool, "m1", "c", "Carol", None).await;
        test_support::add_line(&pool, "m1", "s2", "Speaker 2", None).await;
        test_support::add_line(&pool, "m1", "s5", "Speaker 5", None).await;
        rename(&pool, "m1", "Carol", "Speaker 2").await;
        assert_eq!(speaker_of(&pool, "c").await, "Speaker 2");

        rename(&pool, "m1", "Speaker 5", "Carol").await;
        assert_eq!(speaker_of(&pool, "s5").await, "Carol");
        assert_eq!(speaker_of(&pool, "c").await, "Speaker 2");

        // Moving a single line to the hidden name behaves the same way.
        test_support::add_meeting(&pool, "m2").await;
        test_support::add_line(&pool, "m2", "c2", "Carol", None).await;
        test_support::add_line(&pool, "m2", "t2", "Speaker 2", None).await;
        test_support::add_line(&pool, "m2", "t6", "Speaker 6", None).await;
        rename(&pool, "m2", "Carol", "Speaker 2").await;
        PeopleRepository::reassign_transcript_speaker(&pool, "m2", "t6", "Carol").await.unwrap();
        assert_eq!(speaker_of(&pool, "t6").await, "Carol");
        assert_eq!(speaker_of(&pool, "c2").await, "Speaker 2");
        test_support::assert_cache_consistent(&pool).await;
    }

    #[tokio::test]
    async fn reassigning_a_name_moves_every_slot_that_shows_it_and_undo_gives_them_all_back() {
        let pool = test_support::migrated_pool().await;
        test_support::add_meeting(&pool, "m1").await;
        test_support::add_line(&pool, "m1", "line", "You + Speaker 3 + Speaker 6", None).await;
        test_support::add_line(&pool, "m1", "x3", "Speaker 3", None).await;
        test_support::add_line(&pool, "m1", "x6", "Speaker 6", None).await;
        rename(&pool, "m1", "Speaker 3", "Alice").await;
        rename(&pool, "m1", "Speaker 6", "Alice").await;
        assert_eq!(speaker_of(&pool, "line").await, "You + Alice");

        let outcome = PeopleRepository::reassign_transcript_speaker_component(&pool, "m1", "line", Some("Alice"), "Bob")
            .await
            .unwrap();
        assert_eq!((outcome.transcript_id.as_deref(), outcome.slot), (Some("line"), Some(1)));
        assert_eq!(speaker_of(&pool, "line").await, "You + Bob");
        assert_eq!(speaker_of(&pool, "x3").await, "Alice");

        let mut tx = pool.begin().await.unwrap();
        super::voices::undo_reassignment(&mut tx, "m1", "line", 1).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(speaker_of(&pool, "line").await, "You + Alice");
        let assigned: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM transcript_voices WHERE assigned_voice_id IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(assigned, 0);
        test_support::assert_cache_consistent(&pool).await;
    }

    #[tokio::test]
    async fn person_rename_into_an_existing_label_joins_that_voice() {
        let pool = contacts_pool().await;
        test_support::add_line(&pool, "m1", "clash", "Tom Becker", None).await;
        PeopleRepository::update_person(
            &pool,
            "p-tom",
            PersonInput { display_name: "Tom Becker".into(), email: None, company: None, role: None, phone: None },
        )
        .await
        .unwrap();
        assert_eq!(speaker_of(&pool, "t1").await, "Tom Becker");
        assert_eq!(speaker_of(&pool, "clash").await, "Tom Becker");
        // The visible voice now carries the contact; the old label is hidden history.
        let view: Vec<String> = sqlx::query_scalar("SELECT speaker_label FROM person_speakers WHERE meeting_id = 'm1'")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(view, ["Tom Becker"]);
        test_support::assert_cache_consistent(&pool).await;
    }

    #[tokio::test]
    async fn contact_merges_are_hidden_from_recent_voice_merges() {
        let pool = contacts_pool().await;
        link_voice(&pool, "m2", "Tom", "p-tom").await;
        test_support::add_line(&pool, "m2", "t5", "Tom", None).await;
        PeopleRepository::merge_people(&pool, "p-tom", "p-thomas").await.unwrap();
        let (kind, person): (String, String) =
            sqlx::query_as("SELECT merge_kind, person_id FROM meeting_voices WHERE label = 'Tom'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!((kind.as_str(), person.as_str()), ("contact", "p-thomas"));
        assert!(super::voices::recent_merges(&pool, "m2").await.unwrap().is_empty());
        let hidden = test_support::voice_id(&pool, "m2", "Tom").await;
        let mut tx = pool.begin().await.unwrap();
        assert!(super::voices::undo_voice_merge(&mut tx, "m2", &hidden).await.is_err());
        test_support::assert_cache_consistent(&pool).await;
    }

    #[tokio::test]
    async fn a_user_merge_keeps_the_hidden_voice_linked_and_undo_restores_the_view() {
        let pool = contacts_pool().await;
        let merged = PeopleRepository::rename_meeting_speaker(&pool, "m1", "Speaker 1", "Tom").await.unwrap();
        assert!(merged.merged_voice_id.is_some());
        assert_eq!(speaker_of(&pool, "t2").await, "Tom");
        let listed = super::voices::recent_merges(&pool, "m1").await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].target_label, "Tom");

        // Merge the linked voice away: its link stays on the row but leaves the view.
        test_support::add_line(&pool, "m1", "u1", "You", None).await;
        PeopleRepository::rename_meeting_speaker(&pool, "m1", "Tom", "You").await.unwrap();
        assert_eq!(speaker_of(&pool, "t2").await, "You");
        assert_eq!(person_link_count(&pool, "p-tom").await, 0);
        let hidden: Option<String> = sqlx::query_scalar("SELECT person_id FROM meeting_voices WHERE meeting_id = 'm1' AND label = 'Tom'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(hidden.as_deref(), Some("p-tom"));
        let mut tx = pool.begin().await.unwrap();
        super::voices::undo_voice_merge(&mut tx, "m1", &test_support::voice_id(&pool, "m1", "Tom").await).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(person_link_count(&pool, "p-tom").await, 1);
        assert_eq!(speaker_of(&pool, "t1").await, "Tom");
        // Speaker 1 stays merged into Tom: only the undone voice's pointer moved.
        assert_eq!(speaker_of(&pool, "t2").await, "Tom");
        test_support::assert_cache_consistent(&pool).await;
    }

    #[tokio::test]
    async fn meeting_and_person_deletes_leave_no_orphans_without_foreign_keys() {
        let pool = contacts_pool().await;
        PeopleRepository::rename_meeting_speaker(&pool, "m1", "Speaker 1", "Tom").await.unwrap();
        let fk: i64 = sqlx::query_scalar("PRAGMA foreign_keys").fetch_one(&pool).await.unwrap();
        assert_eq!(fk, 0, "this test must run with enforcement off");

        PeopleRepository::delete_person(&pool, "p-tom").await.unwrap();
        assert_eq!(person_link_count(&pool, "p-tom").await, 0);
        let linked: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meeting_voices WHERE person_id = 'p-tom'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(linked, 0);
        test_support::assert_cache_consistent(&pool).await;

        assert!(super::super::meeting::MeetingsRepository::delete_meeting(&pool, "m1").await.unwrap());
        let leftovers: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM meeting_voices WHERE meeting_id = 'm1') \
                  + (SELECT COUNT(*) FROM transcript_voices WHERE transcript_id IN ('t1', 't2'))",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(leftovers, 0);
        let other: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM transcript_voices WHERE transcript_id IN ('t3', 't4')")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(other > 0);
        test_support::assert_cache_consistent(&pool).await;
    }

    #[tokio::test]
    async fn a_failure_part_way_through_a_rename_changes_nothing() {
        let pool = contacts_pool().await;
        let voices_before: Vec<(String, String, Option<String>)> =
            sqlx::query_as("SELECT id, label, person_id FROM meeting_voices ORDER BY id").fetch_all(&pool).await.unwrap();
        let lines_before: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT id, speaker FROM transcripts ORDER BY id").fetch_all(&pool).await.unwrap();
        // The voice is renamed before the contact lookup, which then fails.
        sqlx::query("DROP TABLE people").execute(&pool).await.unwrap();
        assert!(PeopleRepository::rename_meeting_speaker(&pool, "m1", "Speaker 1", "Zed").await.is_err());
        let voices_after: Vec<(String, String, Option<String>)> =
            sqlx::query_as("SELECT id, label, person_id FROM meeting_voices ORDER BY id").fetch_all(&pool).await.unwrap();
        let lines_after: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT id, speaker FROM transcripts ORDER BY id").fetch_all(&pool).await.unwrap();
        assert_eq!(voices_before, voices_after);
        assert_eq!(lines_before, lines_after);
    }

    #[tokio::test]
    async fn every_writer_leaves_each_labelled_line_with_matching_voices() {
        use crate::api::TranscriptSegment;
        use crate::database::repositories::transcript::TranscriptsRepository;
        let pool = test_support::migrated_pool().await;
        let segment = |id: &str, speaker: Option<&str>, source: Option<&str>| TranscriptSegment {
            id: id.into(),
            text: format!("words {id}"),
            timestamp: "2026-09-27T00:00:00Z".into(),
            audio_start_time: Some(1.0),
            audio_end_time: Some(2.0),
            duration: Some(1.0),
            speaker: speaker.map(str::to_string),
            source_type: source.map(str::to_string),
            sequence_id: None,
        };
        let lines = [
            segment("a", Some("You"), Some("mic")),
            segment("b", Some("Speaker 2"), Some("system")),
            segment("c", Some("You + Speaker 3"), Some("mic")),
            segment("d", Some("Alice"), Some("system")),
            segment("e", None, None),
        ];

        // Live save and recovery save share this entry point.
        let first = TranscriptsRepository::save_transcript(&pool, "One", &lines, None, None).await.unwrap();
        let second = TranscriptsRepository::save_transcript(&pool, "Two", &lines[..2], None, None).await.unwrap();
        test_support::assert_cache_consistent(&pool).await;

        // Rerun: new clusters, named Alice carried forward.
        let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM transcripts WHERE meeting_id = ? ORDER BY rowid")
            .bind(&first)
            .fetch_all(&pool)
            .await
            .unwrap();
        crate::diarization::persist_speaker_labels(
            &pool,
            &first,
            vec![
                (ids[0].clone(), Some("You".into())),
                (ids[1].clone(), Some("Speaker 1".into())),
                (ids[2].clone(), Some("You + Speaker 2".into())),
                (ids[3].clone(), Some("Alice".into())),
                (ids[4].clone(), None),
            ],
        )
        .await
        .unwrap();
        test_support::assert_cache_consistent(&pool).await;

        // Retranscription replaces every line.
        let replacement = [segment("r1", Some("You"), Some("mic")), segment("r2", Some("Alice"), None), segment("r3", Some("Guest"), Some("system"))];
        let mut tx = pool.begin().await.unwrap();
        crate::audio::retranscription::replace_meeting_transcripts(&mut tx, &first, &replacement).await.unwrap();
        tx.commit().await.unwrap();
        test_support::assert_cache_consistent(&pool).await;

        // Rename, merge, reassign, relabel, contact merge and delete.
        PeopleRepository::rename_meeting_speaker(&pool, &first, "Guest", "Bo").await.unwrap();
        test_support::assert_cache_consistent(&pool).await;
        PeopleRepository::rename_meeting_speaker(&pool, &first, "Bo", "Alice").await.unwrap();
        test_support::assert_cache_consistent(&pool).await;
        PeopleRepository::reassign_transcript_speaker(&pool, &first, "r2", "Cy").await.unwrap();
        test_support::assert_cache_consistent(&pool).await;
        let alice: String = sqlx::query_scalar("SELECT id FROM people WHERE display_name = 'Alice'").fetch_one(&pool).await.unwrap();
        PeopleRepository::update_person(
            &pool,
            &alice,
            PersonInput { display_name: "Alicia".into(), email: None, company: None, role: None, phone: None },
        )
        .await
        .unwrap();
        test_support::assert_cache_consistent(&pool).await;
        let cy: String = sqlx::query_scalar("SELECT id FROM people WHERE display_name = 'Cy'").fetch_one(&pool).await.unwrap();
        PeopleRepository::merge_people(&pool, &cy, &alice).await.unwrap();
        test_support::assert_cache_consistent(&pool).await;
        PeopleRepository::delete_person(&pool, &alice).await.unwrap();
        test_support::assert_cache_consistent(&pool).await;
        let still: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM transcript_voices WHERE transcript_id IN (SELECT id FROM transcripts WHERE meeting_id = ?)")
            .bind(&second)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(still, 2);
    }
}
