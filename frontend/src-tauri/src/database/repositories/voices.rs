//! Meeting voices as rows, and the reversible pointers on them.
//!
//! A line's speaker is a list of `transcript_voices` slots. Each slot has the
//! voice the diarizer detected and an optional manual reassignment; a voice can
//! itself be merged into another. Merging and reassigning only move pointers,
//! so undoing clears a pointer and nothing has to be recovered. The text in
//! `transcripts.speaker` is a cache of the resolved label that existing readers
//! (summaries, search, export, `transcripts.json`) keep using. Every function
//! here that changes what a line resolves to rewrites the cache for the
//! affected lines only; untouched lines stay byte-identical, including legacy
//! orders such as `Speaker 3 + You`.
//!
//! The app does not enforce foreign keys reliably, so nothing here relies on
//! cascades and every delete removes its dependent rows explicitly. All
//! functions take the caller's connection (usually a transaction) so a
//! multi-step edit commits or rolls back as one.

use chrono::{SecondsFormat, Utc};
use serde::Serialize;
use sqlx::{FromRow, SqliteConnection, SqlitePool};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

pub(crate) const MERGE_KIND_VOICE: &str = "voice";
pub(crate) const MERGE_KIND_CONTACT: &str = "contact";
/// New writes never carry more than this many distinct voices on one line.
const MAX_LABEL_PARTS: usize = 3;
const YOU_LABEL: &str = "You";

#[derive(Debug, Clone, FromRow)]
pub(crate) struct VoiceRow {
    pub id: String,
    pub meeting_id: String,
    pub label: String,
    /// Capture track the voice was heard on; read by the phase 2 roster.
    #[allow(dead_code)]
    pub source_type: Option<String>,
    pub person_id: Option<String>,
    pub merged_into_id: Option<String>,
    pub merged_at: Option<String>,
    pub merge_kind: Option<String>,
}

const VOICE_COLUMNS: &str =
    "id, meeting_id, label, source_type, person_id, merged_into_id, merged_at, merge_kind";

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RecentMerge {
    pub voice_id: String,
    pub label: String,
    pub target_voice_id: String,
    pub target_label: String,
    pub merged_at: String,
    pub line_count: u64,
}

#[derive(Debug, Clone, FromRow)]
struct SlotRow {
    transcript_id: String,
    slot: i64,
    detected_voice_id: String,
    assigned_voice_id: Option<String>,
}

impl SlotRow {
    /// The voice this slot shows before merge pointers are followed.
    fn chosen(&self) -> &str {
        self.assigned_voice_id.as_deref().unwrap_or(&self.detected_voice_id)
    }
}

fn protocol(message: impl Into<String>) -> sqlx::Error {
    sqlx::Error::Protocol(message.into())
}

fn now_stamp() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn label_parts(label: &str) -> Vec<&str> {
    label.split(" + ").map(str::trim).filter(|part| !part.is_empty()).collect()
}

/// A meeting's voices, loaded once so chains resolve without a query per hop.
struct VoiceGraph {
    voices: HashMap<String, VoiceRow>,
}

impl VoiceGraph {
    async fn load(conn: &mut SqliteConnection, meeting_id: &str) -> Result<Self, sqlx::Error> {
        let rows = sqlx::query_as::<_, VoiceRow>(&format!(
            "SELECT {VOICE_COLUMNS} FROM meeting_voices WHERE meeting_id = ?"
        ))
        .bind(meeting_id)
        .fetch_all(&mut *conn)
        .await?;
        Ok(Self { voices: rows.into_iter().map(|row| (row.id.clone(), row)).collect() })
    }

    /// Ids from `id` up to its effective voice, `id` first. The walk is bounded
    /// by the voice count so a corrupt cycle is an error, not a hang.
    fn chain(&self, id: &str) -> Result<Vec<&str>, sqlx::Error> {
        let mut chain = Vec::new();
        let mut current = id;
        loop {
            let voice = self
                .voices
                .get(current)
                .ok_or_else(|| protocol(format!("Voice {current} is not in this meeting")))?;
            chain.push(voice.id.as_str());
            match voice.merged_into_id.as_deref() {
                None => return Ok(chain),
                Some(next) => {
                    if chain.len() > self.voices.len() {
                        return Err(protocol("Voice merges form a cycle"));
                    }
                    current = next;
                }
            }
        }
    }

    fn effective(&self, id: &str) -> Result<&VoiceRow, sqlx::Error> {
        let chain = self.chain(id)?;
        Ok(&self.voices[*chain.last().expect("a chain has at least one voice")])
    }
}

async fn load_slots(
    conn: &mut SqliteConnection,
    meeting_id: &str,
) -> Result<Vec<SlotRow>, sqlx::Error> {
    sqlx::query_as::<_, SlotRow>(
        "SELECT tv.transcript_id, tv.slot, tv.detected_voice_id, tv.assigned_voice_id \
         FROM transcript_voices tv JOIN transcripts t ON t.id = tv.transcript_id \
         WHERE t.meeting_id = ? ORDER BY tv.transcript_id, tv.slot",
    )
    .bind(meeting_id)
    .fetch_all(&mut *conn)
    .await
}

pub(crate) async fn voice_by_label(
    conn: &mut SqliteConnection,
    meeting_id: &str,
    label: &str,
) -> Result<Option<VoiceRow>, sqlx::Error> {
    sqlx::query_as::<_, VoiceRow>(&format!(
        "SELECT {VOICE_COLUMNS} FROM meeting_voices WHERE meeting_id = ? AND label = ?"
    ))
    .bind(meeting_id)
    .bind(label)
    .fetch_optional(&mut *conn)
    .await
}

pub(crate) async fn voice_by_id(
    conn: &mut SqliteConnection,
    voice_id: &str,
) -> Result<Option<VoiceRow>, sqlx::Error> {
    sqlx::query_as::<_, VoiceRow>(&format!(
        "SELECT {VOICE_COLUMNS} FROM meeting_voices WHERE id = ?"
    ))
    .bind(voice_id)
    .fetch_optional(&mut *conn)
    .await
}

/// Finds the voice with `label` in the meeting or inserts one. Never links a
/// person; callers do that.
pub(crate) async fn ensure_voice(
    conn: &mut SqliteConnection,
    meeting_id: &str,
    label: &str,
) -> Result<String, sqlx::Error> {
    if let Some(existing) = voice_by_label(conn, meeting_id, label).await? {
        return Ok(existing.id);
    }
    let id = format!("voice-{}", Uuid::new_v4());
    sqlx::query(
        "INSERT INTO meeting_voices (id, meeting_id, label, created_at) \
         VALUES (?, ?, ?, datetime('now'))",
    )
    .bind(&id)
    .bind(meeting_id)
    .bind(label)
    .execute(&mut *conn)
    .await?;
    Ok(id)
}

/// Follows `merged_into_id` to the end of the chain.
pub(crate) async fn effective_voice(
    conn: &mut SqliteConnection,
    voice_id: &str,
) -> Result<VoiceRow, sqlx::Error> {
    let start = voice_by_id(conn, voice_id).await?.ok_or(sqlx::Error::RowNotFound)?;
    let graph = VoiceGraph::load(conn, &start.meeting_id).await?;
    Ok(graph.effective(voice_id)?.clone())
}

/// Replaces a line's slots with one per ` + ` component of `label`, in order.
/// The cache text is not touched: `label` is what the line already says.
pub(crate) async fn write_line_voices(
    conn: &mut SqliteConnection,
    meeting_id: &str,
    transcript_id: &str,
    label: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM transcript_voices WHERE transcript_id = ?")
        .bind(transcript_id)
        .execute(&mut *conn)
        .await?;
    let Some(label) = label else { return Ok(()) };
    for (slot, part) in label_parts(label).into_iter().enumerate() {
        let voice_id = ensure_voice(conn, meeting_id, part).await?;
        sqlx::query(
            "INSERT INTO transcript_voices (transcript_id, slot, detected_voice_id) VALUES (?, ?, ?)",
        )
        .bind(transcript_id)
        .bind(slot as i64)
        .bind(voice_id)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Gives voices to lines that carry a label but no slots (a writer that
/// predates the voice tables). Idempotent and cheap when nothing is missing.
pub(crate) async fn ensure_line_voices(
    conn: &mut SqliteConnection,
    meeting_id: &str,
) -> Result<(), sqlx::Error> {
    let missing = sqlx::query_as::<_, (String, String)>(
        "SELECT t.id, t.speaker FROM transcripts t \
         WHERE t.meeting_id = ? AND t.speaker IS NOT NULL AND length(trim(t.speaker)) > 0 \
           AND NOT EXISTS (SELECT 1 FROM transcript_voices tv WHERE tv.transcript_id = t.id)",
    )
    .bind(meeting_id)
    .fetch_all(&mut *conn)
    .await?;
    for (id, speaker) in missing {
        write_line_voices(conn, meeting_id, &id, Some(&speaker)).await?;
    }
    Ok(())
}

/// A line's slots with the label each one currently resolves to, in slot order.
pub(crate) async fn slot_labels(
    conn: &mut SqliteConnection,
    meeting_id: &str,
    transcript_id: &str,
) -> Result<Vec<(i64, String)>, sqlx::Error> {
    let graph = VoiceGraph::load(conn, meeting_id).await?;
    let mut labels = Vec::new();
    for slot in load_slots(conn, meeting_id).await?.into_iter().filter(|s| s.transcript_id == transcript_id) {
        labels.push((slot.slot, graph.effective(slot.chosen())?.label.clone()));
    }
    Ok(labels)
}

/// Dedup keeping the first, `You` first, joined with ` + `. A line of at most
/// three slots (everything written now) cannot exceed three parts. A legacy line
/// with more slots keeps every distinct part, so an edit to a fourth name is not
/// dropped from the label.
pub(crate) fn compose_label(resolved: &[String]) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for label in resolved {
        if !parts.contains(&label.as_str()) {
            parts.push(label);
        }
    }
    if let Some(index) = parts.iter().position(|part| *part == YOU_LABEL) {
        let you = parts.remove(index);
        parts.insert(0, you);
    }
    if resolved.len() <= MAX_LABEL_PARTS {
        parts.truncate(MAX_LABEL_PARTS);
    }
    parts.join(" + ")
}

/// Rebuilds `transcripts.speaker` from the slots of the given lines (or the
/// whole meeting). Lines with no slots keep their text. Returns the number of
/// lines recomputed.
pub(crate) async fn recompute_cache(
    conn: &mut SqliteConnection,
    meeting_id: &str,
    transcript_ids: Option<&[String]>,
) -> Result<u64, sqlx::Error> {
    let graph = VoiceGraph::load(conn, meeting_id).await?;
    let wanted: Option<HashSet<&str>> =
        transcript_ids.map(|ids| ids.iter().map(String::as_str).collect());
    let mut lines: Vec<(String, Vec<String>)> = Vec::new();
    for slot in load_slots(conn, meeting_id).await? {
        if wanted.as_ref().is_some_and(|set| !set.contains(slot.transcript_id.as_str())) {
            continue;
        }
        let label = graph.effective(slot.chosen())?.label.clone();
        match lines.last_mut() {
            Some((id, labels)) if *id == slot.transcript_id => labels.push(label),
            _ => lines.push((slot.transcript_id.clone(), vec![label])),
        }
    }
    for (id, labels) in &lines {
        sqlx::query("UPDATE transcripts SET speaker = ? WHERE id = ? AND meeting_id = ?")
            .bind(compose_label(labels))
            .bind(id)
            .bind(meeting_id)
            .execute(&mut *conn)
            .await?;
    }
    Ok(lines.len() as u64)
}

/// Lines with a slot whose resolution passes through any of `voice_ids`.
pub(crate) async fn lines_through(
    conn: &mut SqliteConnection,
    meeting_id: &str,
    voice_ids: &[String],
) -> Result<Vec<String>, sqlx::Error> {
    let graph = VoiceGraph::load(conn, meeting_id).await?;
    let targets: HashSet<&str> = voice_ids.iter().map(String::as_str).collect();
    let mut lines: Vec<String> = Vec::new();
    for slot in load_slots(conn, meeting_id).await? {
        if graph.chain(slot.chosen())?.iter().any(|id| targets.contains(id))
            && lines.last() != Some(&slot.transcript_id)
        {
            lines.push(slot.transcript_id);
        }
    }
    Ok(lines)
}

/// Recomputes only the lines that resolve through `voice_ids`; returns how many.
pub(crate) async fn recompute_through(
    conn: &mut SqliteConnection,
    meeting_id: &str,
    voice_ids: &[String],
) -> Result<u64, sqlx::Error> {
    let lines = lines_through(conn, meeting_id, voice_ids).await?;
    if lines.is_empty() {
        return Ok(0);
    }
    recompute_cache(conn, meeting_id, Some(&lines)).await
}

/// Points `source` at the effective voice of `target`. Rejected when that would
/// make a cycle. Returns the effective target. Does not recompute the cache.
pub(crate) async fn merge_voice(
    conn: &mut SqliteConnection,
    meeting_id: &str,
    source_id: &str,
    target_id: &str,
    kind: &str,
) -> Result<VoiceRow, sqlx::Error> {
    let graph = VoiceGraph::load(conn, meeting_id).await?;
    let source = graph
        .voices
        .get(source_id)
        .ok_or_else(|| protocol("The voice to merge is not in this meeting"))?;
    if source.merged_into_id.is_some() {
        return Err(protocol("This voice is already merged into another"));
    }
    let target = graph
        .effective(target_id)
        .map_err(|_| protocol("The voice to merge into is not in this meeting"))?
        .clone();
    if target.id == source.id {
        return Err(protocol("A voice cannot be merged into itself"));
    }
    sqlx::query(
        "UPDATE meeting_voices SET merged_into_id = ?, merged_at = ?, merge_kind = ? WHERE id = ?",
    )
    .bind(&target.id)
    .bind(now_stamp())
    .bind(kind)
    .bind(source_id)
    .execute(&mut *conn)
    .await?;
    Ok(target)
}

/// Clears a user merge. Only that voice's pointer moves: voices merged into it
/// later stay merged into it, and its own lines get their own label back.
/// Returns the number of lines recomputed.
pub(crate) async fn undo_voice_merge(
    conn: &mut SqliteConnection,
    meeting_id: &str,
    voice_id: &str,
) -> Result<u64, sqlx::Error> {
    let voice = voice_by_id(conn, voice_id).await?.filter(|v| v.meeting_id == meeting_id);
    let Some(voice) = voice else {
        return Err(protocol("This merge no longer exists"));
    };
    let Some(target_id) = voice.merged_into_id.as_deref() else {
        return Err(protocol("This voice is not merged"));
    };
    if voice.merge_kind.as_deref() != Some(MERGE_KIND_VOICE) {
        return Err(protocol("Only a speaker merge can be undone"));
    }
    if voice_by_id(conn, target_id).await?.is_none() {
        return Err(protocol("The voice this was merged into no longer exists"));
    }
    sqlx::query(
        "UPDATE meeting_voices SET merged_into_id = NULL, merged_at = NULL, merge_kind = NULL WHERE id = ?",
    )
    .bind(voice_id)
    .execute(&mut *conn)
    .await?;
    recompute_through(conn, meeting_id, &[voice_id.to_string()]).await
}

/// Points one slot of one line at `voice_id` and recomputes that line only.
pub(crate) async fn reassign_slot(
    conn: &mut SqliteConnection,
    meeting_id: &str,
    transcript_id: &str,
    slot: i64,
    voice_id: &str,
) -> Result<(), sqlx::Error> {
    let in_meeting = voice_by_id(conn, voice_id).await?.is_some_and(|v| v.meeting_id == meeting_id);
    if !in_meeting {
        return Err(protocol("The speaker is not in this meeting"));
    }
    let result = sqlx::query(
        "UPDATE transcript_voices SET assigned_voice_id = ? WHERE transcript_id = ? AND slot = ? \
         AND transcript_id IN (SELECT id FROM transcripts WHERE meeting_id = ?)",
    )
    .bind(voice_id)
    .bind(transcript_id)
    .bind(slot)
    .bind(meeting_id)
    .execute(&mut *conn)
    .await?;
    if result.rows_affected() == 0 {
        return Err(sqlx::Error::RowNotFound);
    }
    recompute_cache(conn, meeting_id, Some(&[transcript_id.to_string()])).await?;
    Ok(())
}

/// Gives back every slot of the line that was moved to the same voice as `slot`,
/// since one move can reassign several slots that resolved to the same speaker.
pub(crate) async fn undo_reassignment(
    conn: &mut SqliteConnection,
    meeting_id: &str,
    transcript_id: &str,
    slot: i64,
) -> Result<(), sqlx::Error> {
    let result = sqlx::query(
        "UPDATE transcript_voices SET assigned_voice_id = NULL \
         WHERE transcript_id = ? AND assigned_voice_id IS NOT NULL \
           AND assigned_voice_id = (SELECT assigned_voice_id FROM transcript_voices \
                                    WHERE transcript_id = ? AND slot = ?) \
           AND transcript_id IN (SELECT id FROM transcripts WHERE meeting_id = ?)",
    )
    .bind(transcript_id)
    .bind(transcript_id)
    .bind(slot)
    .bind(meeting_id)
    .execute(&mut *conn)
    .await?;
    if result.rows_affected() == 0 {
        return Err(protocol("This line was not moved to another speaker"));
    }
    recompute_cache(conn, meeting_id, Some(&[transcript_id.to_string()])).await?;
    Ok(())
}

/// User merges that still have lines to give back, newest first.
pub(crate) async fn recent_merges(
    pool: &SqlitePool,
    meeting_id: &str,
) -> Result<Vec<RecentMerge>, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    let graph = VoiceGraph::load(&mut conn, meeting_id).await?;
    let slots = load_slots(&mut conn, meeting_id).await?;
    let mut merges: Vec<&VoiceRow> = graph
        .voices
        .values()
        .filter(|v| v.merged_into_id.is_some() && v.merge_kind.as_deref() == Some(MERGE_KIND_VOICE))
        .collect();
    merges.sort_by(|a, b| {
        b.merged_at.cmp(&a.merged_at).then_with(|| b.id.cmp(&a.id))
    });
    let mut result = Vec::new();
    for voice in merges {
        let mut lines: HashSet<&str> = HashSet::new();
        for slot in &slots {
            if graph.chain(slot.chosen())?.contains(&voice.id.as_str()) {
                lines.insert(slot.transcript_id.as_str());
            }
        }
        if lines.is_empty() {
            continue;
        }
        let target = graph.effective(&voice.id)?;
        result.push(RecentMerge {
            voice_id: voice.id.clone(),
            label: voice.label.clone(),
            target_voice_id: target.id.clone(),
            target_label: target.label.clone(),
            merged_at: voice.merged_at.clone().unwrap_or_default(),
            line_count: lines.len() as u64,
        });
    }
    Ok(result)
}

/// Removes the meeting's voice rows, dependents first.
pub(crate) async fn delete_meeting_voices(
    conn: &mut SqliteConnection,
    meeting_id: &str,
) -> Result<(), sqlx::Error> {
    delete_line_voices(conn, meeting_id).await?;
    sqlx::query("DELETE FROM meeting_voices WHERE meeting_id = ?")
        .bind(meeting_id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Removes the slots of every line of the meeting; voices stay.
pub(crate) async fn delete_line_voices(
    conn: &mut SqliteConnection,
    meeting_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM transcript_voices WHERE transcript_id IN \
         (SELECT id FROM transcripts WHERE meeting_id = ?)",
    )
    .bind(meeting_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Deletes voices that no line uses and no person owns. A voice that something
/// still uses keeps the voices it merges into, so no pointer is left dangling.
pub(crate) async fn prune_unused_voices(
    conn: &mut SqliteConnection,
    meeting_id: &str,
) -> Result<(), sqlx::Error> {
    let graph = VoiceGraph::load(conn, meeting_id).await?;
    let mut keep: HashSet<String> = HashSet::new();
    for slot in load_slots(conn, meeting_id).await? {
        keep.extend(graph.chain(&slot.detected_voice_id)?.into_iter().map(str::to_string));
        if let Some(assigned) = &slot.assigned_voice_id {
            keep.extend(graph.chain(assigned)?.into_iter().map(str::to_string));
        }
    }
    for voice in graph.voices.values().filter(|v| v.person_id.is_some()) {
        keep.extend(graph.chain(&voice.id)?.into_iter().map(str::to_string));
    }
    for id in graph.voices.keys().filter(|id| !keep.contains(*id)) {
        sqlx::query("DELETE FROM meeting_voices WHERE id = ?").bind(id).execute(&mut *conn).await?;
    }
    Ok(())
}

/// A voice's track is the one every line it was detected on was captured on;
/// NULL when mixed or unknown. Capture provenance on the lines is never changed.
pub(crate) async fn refresh_source_types(
    conn: &mut SqliteConnection,
    meeting_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE meeting_voices SET source_type = (\
             SELECT CASE \
                 WHEN COUNT(*) = 0 THEN NULL \
                 WHEN SUM(t.source_type = 'mic') = COUNT(*) THEN 'mic' \
                 WHEN SUM(t.source_type = 'system') = COUNT(*) THEN 'system' \
             END \
             FROM transcript_voices tv JOIN transcripts t ON t.id = tv.transcript_id \
             WHERE tv.detected_voice_id = meeting_voices.id) \
         WHERE meeting_id = ?",
    )
    .bind(meeting_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Closing step for writers that regenerate a meeting's lines (save,
/// retranscription, rerun). A voice that has detected lines again shows its own
/// label, so any merge pointing away from it is dropped: regenerated labels
/// (`Speaker 2`) no longer mean what they meant when the user merged them.
/// Voices nothing uses any more go away unless a person owns them.
pub(crate) async fn finish_rebuild(
    conn: &mut SqliteConnection,
    meeting_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE meeting_voices SET merged_into_id = NULL, merged_at = NULL, merge_kind = NULL \
         WHERE meeting_id = ? AND merged_into_id IS NOT NULL AND id IN \
         (SELECT detected_voice_id FROM transcript_voices)",
    )
    .bind(meeting_id)
    .execute(&mut *conn)
    .await?;
    prune_unused_voices(conn, meeting_id).await?;
    refresh_source_types(conn, meeting_id).await
}

/// Links the voice named `label` to `person_id` when it has no person yet and
/// the contact still exists. Used for voiceprint matches after a rerun.
pub(crate) async fn link_person_if_unlinked(
    conn: &mut SqliteConnection,
    meeting_id: &str,
    label: &str,
    person_id: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        "UPDATE meeting_voices SET person_id = ? \
         WHERE meeting_id = ? AND label = ? AND person_id IS NULL \
         AND EXISTS (SELECT 1 FROM people WHERE id = ?)",
    )
    .bind(person_id)
    .bind(meeting_id)
    .bind(label)
    .bind(person_id)
    .execute(&mut *conn)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// SQL prefix for readers that need "who spoke in this meeting" without the
/// legacy `person_speakers` view. It defines, for the statement that follows:
///
/// - `resolved(start_id, voice_id)`: each voice a line slot points at (its
///   assigned voice, else its detected voice) and the effective voice at the end
///   of its `merged_into_id` chain. A cyclic chain never ends, so it yields no
///   row; the depth cap keeps the recursion bounded.
/// - `live_person_voices(voice_id, meeting_id, label, person_id)`: effective,
///   person-linked voices that at least one existing line currently resolves to.
///   A person-linked voice left without lines (after a reassignment) or merged
///   away is not listed, so presence, owner links and voice learning never
///   count someone who no longer speaks in the meeting.
///
/// Cross-meeting identity stays `person_id`; the label is only the display name.
///
/// The recursion is seeded only from lines in the scope, so a query does not walk
/// every voice in the database. The scope contributes exactly one `?`, which is the
/// first bind of the statement that uses the CTE.
pub(crate) fn live_person_voices_cte(scope: LiveScope) -> String {
    format!("WITH RECURSIVE \
    chain(start_id, id, depth) AS ( \
        SELECT x, x, 0 FROM ( \
            SELECT DISTINCT COALESCE(tv.assigned_voice_id, tv.detected_voice_id) AS x \
            FROM transcript_voices tv JOIN transcripts t ON t.id = tv.transcript_id \
            WHERE {}) \
        UNION ALL \
        SELECT c.start_id, v.merged_into_id, c.depth + 1 \
        FROM chain c JOIN meeting_voices v ON v.id = c.id \
        WHERE v.merged_into_id IS NOT NULL AND c.depth < 32), \
    resolved(start_id, voice_id) AS ( \
        SELECT c.start_id, c.id FROM chain c \
        JOIN meeting_voices v ON v.id = c.id WHERE v.merged_into_id IS NULL), \
    live_person_voices(voice_id, meeting_id, label, person_id) AS ( \
        SELECT DISTINCT v.id, v.meeting_id, v.label, v.person_id \
        FROM resolved r JOIN meeting_voices v ON v.id = r.voice_id \
        WHERE v.person_id IS NOT NULL)", scope.seed_filter())
}

/// Which lines seed [`live_person_voices_cte`]; the bound value is named per variant.
#[derive(Clone, Copy)]
pub(crate) enum LiveScope {
    /// Bind a meeting id.
    Meeting,
    /// Bind a person id: the meetings holding a voice linked to that person.
    Person,
    /// Bind a group id: the meetings in that group.
    Group,
}

impl LiveScope {
    fn seed_filter(self) -> &'static str {
        match self {
            Self::Meeting => "t.meeting_id = ?",
            Self::Person => "t.meeting_id IN (SELECT meeting_id FROM meeting_voices WHERE person_id = ?)",
            Self::Group => "t.meeting_id IN (SELECT id FROM meetings WHERE group_id = ?)",
        }
    }
}

/// Labels of the meeting's live person-linked voices (see
/// [`live_person_voices_cte`]); the names a diarization rerun must keep.
pub(crate) async fn live_person_labels(
    pool: &SqlitePool,
    meeting_id: &str,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(&format!(
        "{} SELECT label FROM live_person_voices WHERE meeting_id = ? ORDER BY label",
        live_person_voices_cte(LiveScope::Meeting)
    ))
    .bind(meeting_id)
    .bind(meeting_id)
    .fetch_all(pool)
    .await
}

#[cfg(test)]
pub(crate) mod test_support {
    use sqlx::{sqlite::SqliteConnectOptions, SqlitePool};
    use std::str::FromStr;

    /// A database at the real schema head, with foreign keys off like a
    /// legacy install that opened connections before enforcement.
    pub(crate) async fn migrated_pool() -> SqlitePool {
        let options = SqliteConnectOptions::from_str("sqlite::memory:").unwrap().foreign_keys(false);
        let pool = sqlx::sqlite::SqlitePoolOptions::new().connect_with(options).await.unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        pool
    }

    pub(crate) async fn add_meeting(pool: &SqlitePool, id: &str) {
        sqlx::query(
            "INSERT INTO meetings (id, title, created_at, updated_at) VALUES (?, 'T', '2026-09-01', '2026-09-01')",
        )
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    }

    pub(crate) async fn add_person(pool: &SqlitePool, id: &str, name: &str) {
        sqlx::query(
            "INSERT INTO people (id, display_name, normalized_name, created_at, updated_at) \
             VALUES (?, ?, lower(?), 'now', 'now')",
        )
        .bind(id)
        .bind(name)
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
    }

    /// Inserts lines through the real writer so voices and slots exist.
    pub(crate) async fn add_line(pool: &SqlitePool, meeting: &str, id: &str, speaker: &str, source: Option<&str>) {
        let mut conn = pool.acquire().await.unwrap();
        sqlx::query(
            "INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_start_time, audio_end_time, speaker, source_type) \
             VALUES (?, ?, ?, '2026-09-01T00:00:00Z', 1.0, 2.0, ?, ?)",
        )
        .bind(id)
        .bind(meeting)
        .bind(format!("words {id}"))
        .bind(speaker)
        .bind(source)
        .execute(&mut *conn)
        .await
        .unwrap();
        super::write_line_voices(&mut conn, meeting, id, Some(speaker)).await.unwrap();
    }

    pub(crate) async fn voice_id(pool: &SqlitePool, meeting: &str, label: &str) -> String {
        sqlx::query_scalar("SELECT id FROM meeting_voices WHERE meeting_id = ? AND label = ?")
            .bind(meeting)
            .bind(label)
            .fetch_one(pool)
            .await
            .unwrap_or_else(|_| panic!("no voice {label}"))
    }

    pub(crate) async fn speaker(pool: &SqlitePool, line: &str) -> Option<String> {
        sqlx::query_scalar("SELECT speaker FROM transcripts WHERE id = ?")
            .bind(line)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// Meeting `m1` for the phase 2 readers. Live person-linked voices: Alice
    /// (person `p-alice`, also holds Speaker 5's line after a merge) and Bob.
    /// Not live, though each is linked to a contact: Carol (merged into the
    /// unlinked Speaker 2), Dave (no lines at all) and Erin (her only line was
    /// reassigned to Alice).
    pub(crate) async fn people_scenario(pool: &SqlitePool) {
        add_meeting(pool, "m1").await;
        for (id, name) in [("p-alice", "Alice"), ("p-bob", "Bob"), ("p-carol", "Carol"), ("p-dave", "Dave"), ("p-erin", "Erin")] {
            add_person(pool, id, name).await;
        }
        for (line, label) in [("l1", "Alice"), ("l2", "Bob"), ("l3", "Carol"), ("l4", "Speaker 2"), ("l5", "Speaker 5"), ("l6", "Erin")] {
            add_line(pool, "m1", line, label, Some("system")).await;
        }
        let mut conn = pool.acquire().await.unwrap();
        super::ensure_voice(&mut conn, "m1", "Dave").await.unwrap();
        for (label, person) in [("Alice", "p-alice"), ("Bob", "p-bob"), ("Carol", "p-carol"), ("Dave", "p-dave"), ("Erin", "p-erin")] {
            sqlx::query("UPDATE meeting_voices SET person_id = ? WHERE meeting_id = 'm1' AND label = ?")
                .bind(person)
                .bind(label)
                .execute(&mut *conn)
                .await
                .unwrap();
        }
        for (from, to) in [("Carol", "Speaker 2"), ("Speaker 5", "Alice")] {
            let (source, target) = (voice_id(pool, "m1", from).await, voice_id(pool, "m1", to).await);
            super::merge_voice(&mut conn, "m1", &source, &target, super::MERGE_KIND_VOICE).await.unwrap();
            super::recompute_through(&mut conn, "m1", &[source]).await.unwrap();
        }
        let alice = voice_id(pool, "m1", "Alice").await;
        super::reassign_slot(&mut conn, "m1", "l6", 0, &alice).await.unwrap();
    }

    /// Everything a speaker edit must leave alone.
    pub(crate) async fn line_facts(pool: &SqlitePool) -> Vec<(String, String, String, Option<f64>, Option<f64>, Option<String>)> {
        sqlx::query_as(
            "SELECT id, transcript, timestamp, audio_start_time, audio_end_time, source_type FROM transcripts ORDER BY id",
        )
        .fetch_all(pool)
        .await
        .unwrap()
    }

    /// Every non-NULL speaker has slots, and composing their resolved labels
    /// gives back exactly that speaker. Dangling pointers fail too.
    pub(crate) async fn assert_cache_consistent(pool: &SqlitePool) {
        let mut conn = pool.acquire().await.unwrap();
        let meetings: Vec<String> = sqlx::query_scalar("SELECT DISTINCT meeting_id FROM transcripts")
            .fetch_all(&mut *conn)
            .await
            .unwrap();
        for meeting in meetings {
            let graph = super::VoiceGraph::load(&mut conn, &meeting).await.unwrap();
            let slots = super::load_slots(&mut conn, &meeting).await.unwrap();
            let lines: Vec<(String, Option<String>)> =
                sqlx::query_as("SELECT id, speaker FROM transcripts WHERE meeting_id = ?")
                    .bind(&meeting)
                    .fetch_all(&mut *conn)
                    .await
                    .unwrap();
            for (id, speaker) in lines {
                let Some(speaker) = speaker.filter(|s| !s.trim().is_empty()) else { continue };
                let resolved: Vec<String> = slots
                    .iter()
                    .filter(|slot| slot.transcript_id == id)
                    .map(|slot| graph.effective(slot.chosen()).unwrap().label.clone())
                    .collect();
                assert!(!resolved.is_empty(), "line {id} ({speaker}) has no voice slots");
                assert_eq!(super::compose_label(&resolved), speaker, "line {id}");
            }
        }
        let dangling: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM transcript_voices WHERE detected_voice_id NOT IN (SELECT id FROM meeting_voices) \
                        OR (assigned_voice_id IS NOT NULL AND assigned_voice_id NOT IN (SELECT id FROM meeting_voices)) \
                        OR transcript_id NOT IN (SELECT id FROM transcripts)) \
                  + (SELECT COUNT(*) FROM meeting_voices WHERE merged_into_id IS NOT NULL AND merged_into_id NOT IN (SELECT id FROM meeting_voices))",
        )
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        assert_eq!(dangling, 0, "orphaned voice rows");
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;

    async fn merge(pool: &SqlitePool, meeting: &str, from: &str, to: &str) -> sqlx::Result<()> {
        let mut tx = pool.begin().await?;
        let (source, target) = (voice_id(pool, meeting, from).await, voice_id(pool, meeting, to).await);
        merge_voice(&mut tx, meeting, &source, &target, MERGE_KIND_VOICE).await?;
        recompute_through(&mut tx, meeting, &[source]).await?;
        tx.commit().await
    }

    async fn undo(pool: &SqlitePool, meeting: &str, voice: &str) -> sqlx::Result<u64> {
        let mut tx = pool.begin().await?;
        let id = voice_id(pool, meeting, voice).await;
        let count = undo_voice_merge(&mut tx, meeting, &id).await?;
        tx.commit().await?;
        Ok(count)
    }

    async fn speakers(pool: &SqlitePool) -> Vec<(String, Option<String>)> {
        sqlx::query_as("SELECT id, speaker FROM transcripts ORDER BY id").fetch_all(pool).await.unwrap()
    }

    async fn fixture() -> SqlitePool {
        let pool = migrated_pool().await;
        add_meeting(&pool, "m1").await;
        add_line(&pool, "m1", "a", "Speaker 3", Some("system")).await;
        add_line(&pool, "m1", "b", "You + Speaker 3", Some("mic")).await;
        add_line(&pool, "m1", "c", "Speaker 4", Some("system")).await;
        add_line(&pool, "m1", "d", "You", Some("mic")).await;
        pool
    }

    #[tokio::test]
    async fn live_person_labels_are_effective_linked_and_have_lines() {
        let pool = migrated_pool().await;
        people_scenario(&pool).await;
        assert_eq!(live_person_labels(&pool, "m1").await.unwrap(), ["Alice", "Bob"]);
        assert!(live_person_labels(&pool, "other").await.unwrap().is_empty());

        // Undoing the merge gives Carol her line back, and she is live again.
        let carol = voice_id(&pool, "m1", "Carol").await;
        assert_eq!(undo(&pool, "m1", "Carol").await.unwrap(), 1);
        assert_eq!(carol, voice_id(&pool, "m1", "Carol").await);
        assert_eq!(live_person_labels(&pool, "m1").await.unwrap(), ["Alice", "Bob", "Carol"]);

        // Undoing Erin's reassignment does the same for her.
        let mut conn = pool.acquire().await.unwrap();
        undo_reassignment(&mut conn, "m1", "l6", 0).await.unwrap();
        drop(conn);
        assert_eq!(live_person_labels(&pool, "m1").await.unwrap(), ["Alice", "Bob", "Carol", "Erin"]);
    }

    #[test]
    fn cache_rules_dedup_you_first_and_keep_legacy_parts() {
        let labels = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(compose_label(&labels(&["Alice", "Alice"])), "Alice");
        assert_eq!(compose_label(&labels(&["Bob", "You", "Alice"])), "You + Bob + Alice");
        // Lines of more than three slots are legacy rows and keep every distinct part.
        assert_eq!(compose_label(&labels(&["A", "B", "C", "D"])), "A + B + C + D");
        assert_eq!(compose_label(&labels(&["A", "B", "C", "You"])), "You + A + B + C");
        assert_eq!(compose_label(&labels(&["A", "B", "B", "C"])), "A + B + C");
    }

    #[tokio::test]
    async fn merge_then_undo_restores_values_and_changes_only_the_speaker_cache() {
        let pool = fixture().await;
        let before = speakers(&pool).await;
        let facts = line_facts(&pool).await;

        merge(&pool, "m1", "Speaker 3", "Speaker 4").await.unwrap();
        assert_eq!(speaker(&pool, "a").await.as_deref(), Some("Speaker 4"));
        assert_eq!(speaker(&pool, "b").await.as_deref(), Some("You + Speaker 4"));
        assert_eq!(speaker(&pool, "d").await.as_deref(), Some("You"));
        assert_eq!(line_facts(&pool).await, facts);
        assert_cache_consistent(&pool).await;

        let recomputed = undo(&pool, "m1", "Speaker 3").await.unwrap();
        assert_eq!(recomputed, 2);
        assert_eq!(speakers(&pool).await, before);
        assert_eq!(line_facts(&pool).await, facts);
        assert_cache_consistent(&pool).await;
    }

    #[tokio::test]
    async fn untouched_legacy_lines_are_never_rewritten() {
        let pool = migrated_pool().await;
        add_meeting(&pool, "m1").await;
        add_line(&pool, "m1", "legacy", "Speaker 3 + You", None).await;
        add_line(&pool, "m1", "long", "A + B + C + D", None).await;
        add_line(&pool, "m1", "x", "Speaker 4", None).await;
        add_line(&pool, "m1", "y", "Speaker 5", None).await;
        merge(&pool, "m1", "Speaker 4", "Speaker 5").await.unwrap();
        undo(&pool, "m1", "Speaker 4").await.unwrap();
        assert_eq!(speaker(&pool, "legacy").await.as_deref(), Some("Speaker 3 + You"));
        assert_eq!(speaker(&pool, "long").await.as_deref(), Some("A + B + C + D"));
    }

    #[tokio::test]
    async fn chained_merges_undo_independently() {
        let pool = migrated_pool().await;
        add_meeting(&pool, "m1").await;
        for (id, label) in [("a", "A"), ("b", "B"), ("c", "C")] {
            add_line(&pool, "m1", id, label, None).await;
        }
        merge(&pool, "m1", "A", "B").await.unwrap();
        merge(&pool, "m1", "B", "C").await.unwrap();
        assert_eq!(speaker(&pool, "a").await.as_deref(), Some("C"));
        assert_eq!(speaker(&pool, "b").await.as_deref(), Some("C"));

        // Undoing B->C leaves A merged into B.
        undo(&pool, "m1", "B").await.unwrap();
        assert_eq!(speaker(&pool, "a").await.as_deref(), Some("B"));
        assert_eq!(speaker(&pool, "b").await.as_deref(), Some("B"));
        assert_eq!(speaker(&pool, "c").await.as_deref(), Some("C"));

        // Undoing A->B afterwards is independent.
        undo(&pool, "m1", "A").await.unwrap();
        assert_eq!(speaker(&pool, "a").await.as_deref(), Some("A"));
        assert_eq!(speaker(&pool, "b").await.as_deref(), Some("B"));
        assert_cache_consistent(&pool).await;

        // The other order: undo A->B first, then B->C.
        merge(&pool, "m1", "A", "B").await.unwrap();
        merge(&pool, "m1", "B", "C").await.unwrap();
        undo(&pool, "m1", "A").await.unwrap();
        assert_eq!(speaker(&pool, "a").await.as_deref(), Some("A"));
        assert_eq!(speaker(&pool, "b").await.as_deref(), Some("C"));
        undo(&pool, "m1", "B").await.unwrap();
        assert_eq!(speaker(&pool, "b").await.as_deref(), Some("B"));
        assert!(undo(&pool, "m1", "B").await.is_err(), "a merge can only be undone once");
    }

    #[tokio::test]
    async fn cycles_are_rejected_and_targets_resolve_to_the_effective_voice() {
        let pool = migrated_pool().await;
        add_meeting(&pool, "m1").await;
        for (id, label) in [("a", "A"), ("b", "B"), ("c", "C")] {
            add_line(&pool, "m1", id, label, None).await;
        }
        merge(&pool, "m1", "A", "B").await.unwrap();
        // B into A: A already resolves to B, so this is B into itself.
        assert!(merge(&pool, "m1", "B", "A").await.is_err());
        assert!(merge(&pool, "m1", "B", "B").await.is_err());
        // C into A lands on B, the effective voice.
        merge(&pool, "m1", "C", "A").await.unwrap();
        let (c, b): (Option<String>, String) = (
            sqlx::query_scalar("SELECT merged_into_id FROM meeting_voices WHERE label = 'C'")
                .fetch_one(&pool)
                .await
                .unwrap(),
            voice_id(&pool, "m1", "B").await,
        );
        assert_eq!(c, Some(b));
        assert_eq!(speaker(&pool, "c").await.as_deref(), Some("B"));
        assert!(merge(&pool, "m1", "A", "C").await.is_err(), "already merged");
    }

    #[tokio::test]
    async fn reassignment_and_its_undo_touch_one_slot() {
        let pool = fixture().await;
        let facts = line_facts(&pool).await;
        let before = speakers(&pool).await;
        let target = voice_id(&pool, "m1", "Speaker 4").await;
        let mut tx = pool.begin().await.unwrap();
        reassign_slot(&mut tx, "m1", "b", 1, &target).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(speaker(&pool, "b").await.as_deref(), Some("You + Speaker 4"));
        assert_eq!(speaker(&pool, "a").await.as_deref(), Some("Speaker 3"));
        let assigned: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM transcript_voices WHERE assigned_voice_id IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(assigned, 1);
        assert_cache_consistent(&pool).await;

        let mut tx = pool.begin().await.unwrap();
        undo_reassignment(&mut tx, "m1", "b", 1).await.unwrap();
        assert!(undo_reassignment(&mut tx, "m1", "b", 1).await.is_err());
        tx.commit().await.unwrap();
        assert_eq!(speakers(&pool).await, before);
        assert_eq!(line_facts(&pool).await, facts);
    }

    #[tokio::test]
    async fn legacy_lines_with_more_than_three_voices_keep_every_part() {
        let pool = fixture().await;
        add_line(&pool, "m1", "four", "A + B + C + D", None).await;
        let d = voice_id(&pool, "m1", "D").await;
        sqlx::query("UPDATE meeting_voices SET label = 'Erin' WHERE id = ?").bind(&d).execute(&pool).await.unwrap();
        let mut conn = pool.acquire().await.unwrap();
        recompute_through(&mut conn, "m1", &[d]).await.unwrap();
        drop(conn);
        assert_eq!(speaker(&pool, "four").await.as_deref(), Some("A + B + C + Erin"));
        // Lines with at most three slots never exceed three parts.
        let three: Vec<String> = ["A", "B", "C"].map(String::from).to_vec();
        assert_eq!(compose_label(&three), "A + B + C");
        assert_eq!(compose_label(&["A".into(), "B".into(), "C".into(), "D".into()]), "A + B + C + D");
    }

    #[tokio::test]
    async fn rolled_back_edit_leaves_every_row_unchanged() {
        let pool = fixture().await;
        let before = speakers(&pool).await;
        let voices_before: Vec<(String, Option<String>, Option<String>)> =
            sqlx::query_as("SELECT id, merged_into_id, person_id FROM meeting_voices ORDER BY id").fetch_all(&pool).await.unwrap();
        let slots_before: Vec<(String, i64, Option<String>)> =
            sqlx::query_as("SELECT transcript_id, slot, assigned_voice_id FROM transcript_voices ORDER BY 1, 2").fetch_all(&pool).await.unwrap();
        let (a, c) = (voice_id(&pool, "m1", "Speaker 3").await, voice_id(&pool, "m1", "Speaker 4").await);
        {
            let mut tx = pool.begin().await.unwrap();
            merge_voice(&mut tx, "m1", &a, &c, MERGE_KIND_VOICE).await.unwrap();
            recompute_through(&mut tx, "m1", &[a.clone()]).await.unwrap();
            reassign_slot(&mut tx, "m1", "d", 0, &c).await.unwrap();
            // A failing last step drops the transaction.
            assert!(reassign_slot(&mut tx, "m1", "d", 9, &c).await.is_err());
        }
        assert_eq!(speakers(&pool).await, before);
        let voices_after: Vec<(String, Option<String>, Option<String>)> =
            sqlx::query_as("SELECT id, merged_into_id, person_id FROM meeting_voices ORDER BY id").fetch_all(&pool).await.unwrap();
        let slots_after: Vec<(String, i64, Option<String>)> =
            sqlx::query_as("SELECT transcript_id, slot, assigned_voice_id FROM transcript_voices ORDER BY 1, 2").fetch_all(&pool).await.unwrap();
        assert_eq!(voices_after, voices_before);
        assert_eq!(slots_after, slots_before);
    }

    #[tokio::test]
    async fn recent_merges_list_user_merges_with_lines_newest_first() {
        let pool = fixture().await;
        add_line(&pool, "m1", "e", "Speaker 5", None).await;
        merge(&pool, "m1", "Speaker 3", "Speaker 4").await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        merge(&pool, "m1", "Speaker 5", "Speaker 4").await.unwrap();
        let listed = recent_merges(&pool, "m1").await.unwrap();
        assert_eq!(listed.iter().map(|m| m.label.as_str()).collect::<Vec<_>>(), ["Speaker 5", "Speaker 3"]);
        assert_eq!(listed[1].line_count, 2);
        assert_eq!(listed[1].target_label, "Speaker 4");

        // Contact merges are not offered, and neither are voices with no lines.
        sqlx::query("UPDATE meeting_voices SET merge_kind = 'contact' WHERE label = 'Speaker 5'").execute(&pool).await.unwrap();
        sqlx::query("DELETE FROM transcript_voices WHERE transcript_id = 'e'").execute(&pool).await.unwrap();
        assert_eq!(recent_merges(&pool, "m1").await.unwrap().len(), 1);
        let mut tx = pool.begin().await.unwrap();
        let contact = voice_id(&pool, "m1", "Speaker 5").await;
        assert!(undo_voice_merge(&mut tx, "m1", &contact).await.is_err());
    }

    #[tokio::test]
    async fn prune_keeps_what_lines_people_and_merge_targets_need() {
        let pool = fixture().await;
        add_person(&pool, "p1", "Alice").await;
        let mut conn = pool.acquire().await.unwrap();
        let named = ensure_voice(&mut conn, "m1", "Alice").await.unwrap();
        sqlx::query("UPDATE meeting_voices SET person_id = 'p1' WHERE id = ?").bind(&named).execute(&mut *conn).await.unwrap();
        ensure_voice(&mut conn, "m1", "Spare").await.unwrap();
        prune_unused_voices(&mut conn, "m1").await.unwrap();
        let labels: Vec<String> = sqlx::query_scalar("SELECT label FROM meeting_voices ORDER BY label").fetch_all(&mut *conn).await.unwrap();
        assert_eq!(labels, ["Alice", "Speaker 3", "Speaker 4", "You"]);
    }
}
