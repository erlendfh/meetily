//! Capture provenance of a transcript row, independent of its speaker label.

/// Which capture device produced a transcript row. Stored in
/// `transcripts.source_type`; set only at recording save, retranscription, and
/// the migration backfill. Diarization must never change it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SourceTrack {
    Mic,
    System,
}

impl SourceTrack {
    pub fn as_db(self) -> &'static str {
        match self {
            SourceTrack::Mic => "mic",
            SourceTrack::System => "system",
        }
    }

    pub fn from_db(value: &str) -> Option<Self> {
        match value {
            "mic" => Some(SourceTrack::Mic),
            "system" => Some(SourceTrack::System),
            _ => None,
        }
    }
}

/// Infers provenance from a speaker label. Valid only for labels written
/// before this feature, while mic rows always carried a lone "You" component;
/// it is the Rust mirror of the backfill in
/// `migrations/20261203000000_add_transcript_source_type.sql`. Never use it at
/// save or rerun time: a mic row can legitimately be labelled "Speaker 2".
pub fn source_from_label(label: Option<&str>) -> Option<SourceTrack> {
    let label = label?.trim();
    if label.is_empty() {
        return None;
    }
    if label.eq_ignore_ascii_case("you") {
        return Some(SourceTrack::Mic);
    }
    if label.split(" + ").any(|part| part.trim().eq_ignore_ascii_case("you")) {
        return None;
    }
    Some(SourceTrack::System)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::TranscriptSegment;
    use crate::database::repositories::transcript::TranscriptsRepository;
    use sqlx::sqlite::SqlitePoolOptions;

    #[test]
    fn label_rule_matches_pre_feature_provenance() {
        assert_eq!(source_from_label(Some(" you ")), Some(SourceTrack::Mic));
        assert_eq!(source_from_label(Some("You + Speaker 2")), None);
        assert_eq!(source_from_label(Some("Speaker 1 + You")), None);
        assert_eq!(source_from_label(Some("Guest")), Some(SourceTrack::System));
        assert_eq!(source_from_label(Some("Alice + Speaker 3")), Some(SourceTrack::System));
        assert_eq!(source_from_label(Some("Youssef")), Some(SourceTrack::System));
        assert_eq!(source_from_label(Some("  ")), None);
        assert_eq!(source_from_label(None), None);
    }

    #[test]
    fn db_values_round_trip_and_reject_unknown() {
        for track in [SourceTrack::Mic, SourceTrack::System] {
            assert_eq!(SourceTrack::from_db(track.as_db()), Some(track));
        }
        assert_eq!(SourceTrack::from_db("Mic"), None);
        assert_eq!(SourceTrack::from_db(""), None);
    }

    async fn memory_pool() -> sqlx::SqlitePool {
        SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap()
    }

    #[tokio::test]
    async fn migration_backfills_source_type_with_the_same_rule() {
        let pool = memory_pool().await;
        sqlx::query("CREATE TABLE transcripts(id TEXT PRIMARY KEY, meeting_id TEXT, speaker TEXT)")
            .execute(&pool).await.unwrap();
        let cases: [(&str, Option<&str>, Option<&str>); 6] = [
            ("a", Some("You"), Some("mic")),
            ("b", Some("You + Speaker 2"), None),
            ("c", Some("Guest"), Some("system")),
            ("d", Some("Alice + Speaker 3"), Some("system")),
            ("e", Some("Youssef"), Some("system")),
            ("f", None, None),
        ];
        for (id, speaker, _) in cases {
            sqlx::query("INSERT INTO transcripts(id, meeting_id, speaker) VALUES (?, 'm', ?)")
                .bind(id).bind(speaker).execute(&pool).await.unwrap();
        }
        sqlx::raw_sql(include_str!("../../migrations/20261203000000_add_transcript_source_type.sql"))
            .execute(&pool).await.unwrap();
        for (id, speaker, expected) in cases {
            let stored: Option<String> = sqlx::query_scalar("SELECT source_type FROM transcripts WHERE id = ?")
                .bind(id).fetch_one(&pool).await.unwrap();
            assert_eq!(stored.as_deref(), expected, "row {id}");
            // The SQL backfill must agree with the Rust rule.
            assert_eq!(stored.as_deref(), source_from_label(speaker).map(SourceTrack::as_db), "row {id}");
        }
    }

    #[tokio::test]
    async fn save_without_source_type_stores_null() {
        let pool = memory_pool().await;
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let segment = |speaker: &str, source_type: Option<&str>| TranscriptSegment {
            id: "unused".into(),
            text: "Hello".into(),
            timestamp: "2026-09-27T00:00:00Z".into(),
            audio_start_time: Some(0.0),
            audio_end_time: Some(2.0),
            duration: Some(2.0),
            speaker: Some(speaker.into()),
            source_type: source_type.map(str::to_string),
        };
        let meeting = TranscriptsRepository::save_transcript(
            &pool,
            "Test",
            &[
                segment("Speaker 2", Some("mic")),
                segment("You", None),
                segment("Guest", Some("bogus")),
            ],
            None,
            None,
        )
        .await
        .unwrap();
        let stored: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT speaker, source_type FROM transcripts WHERE meeting_id = ? ORDER BY rowid",
        )
        .bind(meeting).fetch_all(&pool).await.unwrap();
        assert_eq!(
            stored,
            vec![
                ("Speaker 2".to_string(), Some("mic".to_string())),
                ("You".to_string(), None),
                ("Guest".to_string(), None),
            ]
        );
    }
}
