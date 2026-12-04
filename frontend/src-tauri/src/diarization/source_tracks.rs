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

/// True for one " + "-separated label component the app generates for a
/// remote voice: "Guest", "Unknown" or "Speaker <digits>" (trimmed,
/// case-insensitive). "You" is deliberately not one of them.
pub fn is_generated_remote_part(part: &str) -> bool {
    let part = part.trim().to_ascii_lowercase();
    if part == "guest" || part == "unknown" {
        return true;
    }
    part.strip_prefix("speaker ")
        .is_some_and(|digits| !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()))
}

/// Infers provenance from a speaker label. Valid only for labels written
/// before this feature; it is the Rust mirror of the backfill in
/// `migrations/20261203000000_add_transcript_source_type.sql` (keep the two
/// in sync). Never use it at save or rerun time: a mic row can legitimately be
/// labelled "Speaker 2".
///
/// - a lone "You" is the microphone;
/// - a label made only of generated remote components ("Guest", "Unknown",
///   "Speaker N") is system audio;
/// - anything else is unknown: the pre-feature UI let a person rename a "You"
///   line to "Bob", so a typed name says nothing about the track, and "You"
///   plus another speaker is an overlap.
pub fn source_from_label(label: Option<&str>) -> Option<SourceTrack> {
    let label = label?.trim();
    if label.is_empty() {
        return None;
    }
    if label.eq_ignore_ascii_case("you") {
        return Some(SourceTrack::Mic);
    }
    if label.split(" + ").all(is_generated_remote_part) {
        return Some(SourceTrack::System);
    }
    None
}

use super::{DiarizationResult, DiarizationSegment};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Speaker-index ownership after the mic and system files are diarized
/// separately and their clusters concatenated: `0..mic_speakers` are mic
/// clusters, `mic_speakers..total_speakers` are system clusters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrackLayout {
    pub mic_speakers: usize,
    pub total_speakers: usize,
}

impl TrackLayout {
    pub fn track_of(&self, speaker: usize) -> SourceTrack {
        if speaker < self.mic_speakers {
            SourceTrack::Mic
        } else {
            SourceTrack::System
        }
    }
}

/// Remote-speaker count for the system file when the user fixed a total of `k`
/// speakers: whatever the mic track did not already account for, at least one.
/// Callers only invoke it for `k >= 2`; `Some(1)` means "just me" and skips the
/// system track entirely.
pub fn remote_count_for(num_speakers: Option<usize>, mic_voices: usize) -> Option<usize> {
    num_speakers.map(|k| k.saturating_sub(mic_voices).max(1))
}

/// Concatenates independently diarized mic and system results into one speaker
/// space (mic clusters first). Engines may return sparse cluster indices, so each
/// track is compacted separately, ordered by first appearance, before the system
/// indices are offset. `user_speaker` stays `None`: which mic cluster is the
/// user is decided later, not here.
pub fn merge_track_results(
    mic: DiarizationResult,
    system: DiarizationResult,
) -> (DiarizationResult, TrackLayout) {
    fn compact(segments: Vec<DiarizationSegment>) -> (Vec<DiarizationSegment>, usize) {
        let mut first_start: BTreeMap<usize, f32> = BTreeMap::new();
        for s in &segments {
            let e = first_start.entry(s.speaker).or_insert(s.start);
            if s.start < *e {
                *e = s.start;
            }
        }
        let mut order: Vec<(usize, f32)> = first_start.into_iter().collect();
        // Stable sort: equal starts keep ascending original index.
        order.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        let remap: HashMap<usize, usize> =
            order.iter().enumerate().map(|(i, (spk, _))| (*spk, i)).collect();
        let count = remap.len();
        let segments = segments
            .into_iter()
            .map(|mut s| {
                s.speaker = remap[&s.speaker];
                s
            })
            .collect();
        (segments, count)
    }

    let duration = mic.duration.max(system.duration);
    let (mut segments, mic_speakers) = compact(mic.segments);
    let (system_segments, system_speakers) = compact(system.segments);
    segments.extend(system_segments.into_iter().map(|mut s| {
        s.speaker += mic_speakers;
        s
    }));
    segments.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal));

    // Same-speaker overlap is not overlap; cross-track speech at once is.
    let snapshot = segments.clone();
    for seg in &mut segments {
        seg.overlapped = snapshot
            .iter()
            .any(|o| o.speaker != seg.speaker && o.start < seg.end && o.end > seg.start);
    }

    let layout = TrackLayout { mic_speakers, total_speakers: mic_speakers + system_speakers };
    (
        DiarizationResult { segments, num_speakers: layout.total_speakers, duration, user_speaker: None },
        layout,
    )
}

/// Speakers (ascending) heard in the row `[start, end]` seconds. When the row's
/// track and a layout are both known, only that track's clusters compete, so a
/// long system voice cannot out-weigh the microphone user (and vice versa).
/// The primary speaker has the most overlap; another joins only if it has a
/// meaningful share and is actually simultaneous with the primary.
pub fn overlap_speakers(
    start: f32,
    end: f32,
    segments: &[DiarizationSegment],
    track: Option<SourceTrack>,
    layout: Option<&TrackLayout>,
) -> Vec<usize> {
    let relevant: Vec<&DiarizationSegment> = segments
        .iter()
        .filter(|seg| match (track, layout) {
            (Some(t), Some(l)) => l.track_of(seg.speaker) == t,
            _ => true,
        })
        .filter(|seg| seg.end.min(end) - seg.start.max(start) > 0.0)
        .collect();

    // BTreeMap keeps tie-breaking deterministic across runs.
    let mut overlap_by_speaker: BTreeMap<usize, f32> = BTreeMap::new();
    for seg in &relevant {
        *overlap_by_speaker.entry(seg.speaker).or_insert(0.0) +=
            seg.end.min(end) - seg.start.max(start);
    }

    let Some((&primary, _)) = overlap_by_speaker
        .iter()
        .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
    else {
        return Vec::new();
    };

    let cutoff = (overlap_by_speaker[&primary] * 0.20).max(0.08);
    let mut speakers = vec![primary];
    for (&other, &other_ov) in &overlap_by_speaker {
        if other != primary && other_ov >= cutoff {
            let has_simultaneous = relevant.iter().any(|a| {
                a.speaker == primary
                    && relevant.iter().any(|b| {
                        b.speaker == other
                            && a.end.min(b.end).min(end) - a.start.max(b.start).max(start) >= 0.08
                    })
            });
            if has_simultaneous {
                speakers.push(other);
            }
        }
    }
    speakers.sort_unstable();
    speakers
}

/// Display names for diarization clusters. Precedence: user -> "You", manual
/// name, voice-profile name, then `Speaker N`.
#[derive(Debug, Clone)]
pub struct SpeakerNaming {
    user: BTreeSet<usize>,
    manual: HashMap<usize, String>,
    profiles: HashMap<usize, String>,
    generic: HashMap<usize, usize>,
}

impl SpeakerNaming {
    pub fn new(
        segments: &[DiarizationSegment],
        user: BTreeSet<usize>,
        manual: HashMap<usize, String>,
        profiles: HashMap<usize, String>,
    ) -> Self {
        // Only speakers that appear in the output are numbered, so sparse
        // cluster indices still read "Speaker 1, Speaker 2, ...".
        let present: BTreeSet<usize> = segments
            .iter()
            .map(|s| s.speaker)
            .filter(|s| !user.contains(s))
            .collect();
        let generic = present.into_iter().enumerate().map(|(i, s)| (s, i + 1)).collect();
        Self { user, manual, profiles, generic }
    }

    pub fn label(&self, speaker: usize) -> String {
        if self.user.contains(&speaker) {
            return "You".to_string();
        }
        if let Some(name) = self.manual.get(&speaker) {
            return name.clone();
        }
        if let Some(name) = self.profiles.get(&speaker) {
            return name.clone();
        }
        match self.generic.get(&speaker) {
            Some(n) => format!("Speaker {n}"),
            None => format!("Speaker {}", speaker + 1),
        }
    }

    pub fn row_label(&self, speakers: &[usize]) -> Option<String> {
        if speakers.is_empty() {
            return None;
        }
        let mut labels: Vec<String> = speakers.iter().map(|&s| self.label(s)).collect();
        // Stable sort on the boolean moves "You" first without reordering others.
        labels.sort_by_key(|l| l != "You");
        let mut seen = BTreeSet::new();
        labels.retain(|l| seen.insert(l.clone()));
        labels.truncate(3);
        Some(labels.join(" + "))
    }
}

/// Cosine similarity that tolerates unnormalised vectors (centroids are means of
/// unit vectors, so their norm is below one).
pub(crate) fn unit_cosine(a: &[f32], b: &[f32]) -> f32 {
    let norm = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>().sqrt();
    let (na, nb) = (norm(a), norm(b));
    if na < 1e-8 || nb < 1e-8 {
        return 0.0;
    }
    super::voiceprint::cosine(a, b) / (na * nb)
}

/// Element-wise sum of vectors; callers only use it for direction or divide.
pub(crate) fn sum_vectors<'a>(vectors: impl IntoIterator<Item = &'a Vec<f32>>) -> Option<Vec<f32>> {
    let mut iter = vectors.into_iter();
    let mut total = iter.next()?.clone();
    for vector in iter {
        for (target, value) in total.iter_mut().zip(vector) {
            *target += *value;
        }
    }
    Some(total)
}

/// Similarity above which two mic clusters are treated as one voice that the
/// engine split (Nemotron channels). Starts at the voiceprint threshold; to be
/// tuned from the logged cosines.
pub const SAME_VOICE_THRESHOLD: f32 = 0.45;

/// Mic clusters judged to be the local user, and whether they are trustworthy
/// enough to enroll as the user's voiceprint.
#[derive(Debug, PartialEq)]
pub struct UserChoice {
    pub speakers: BTreeSet<usize>,
    pub enroll: bool,
}

/// Decides which mic clusters are "You". Enrollment is allowed only when the
/// choice rests on evidence (a lone mic voice or a voiceprint match), never on
/// the busiest-voice guess, so a wrong guess cannot poison the voiceprint.
pub fn choose_user_speakers(
    mic_speakers: &[usize],
    speech_secs: &HashMap<usize, f32>,
    centroids: &HashMap<usize, Vec<f32>>,
    voiceprint: Option<&[f32]>,
) -> UserChoice {
    use super::voiceprint::MATCH_THRESHOLD;
    if mic_speakers.is_empty() {
        return UserChoice { speakers: BTreeSet::new(), enroll: false };
    }
    if mic_speakers.len() == 1 {
        return UserChoice { speakers: BTreeSet::from([mic_speakers[0]]), enroll: true };
    }

    let mut chosen: BTreeSet<usize> = BTreeSet::new();
    if let Some(print) = voiceprint {
        for speaker in mic_speakers {
            if let Some(centroid) = centroids.get(speaker) {
                if unit_cosine(print, centroid) >= MATCH_THRESHOLD {
                    chosen.insert(*speaker);
                }
            }
        }
    }
    let enroll = !chosen.is_empty();
    if chosen.is_empty() {
        let secs = |s: &usize| speech_secs.get(s).copied().unwrap_or(0.0);
        let busiest = mic_speakers.iter().copied().min_by(|a, b| {
            secs(b).partial_cmp(&secs(a)).unwrap_or(std::cmp::Ordering::Equal).then(a.cmp(b))
        });
        chosen.extend(busiest);
    }

    // Fold in channels that carry the same voice as the ones already chosen.
    if let Some(mean) = sum_vectors(chosen.iter().filter_map(|s| centroids.get(s))) {
        for speaker in mic_speakers {
            if chosen.contains(speaker) {
                continue;
            }
            if let Some(centroid) = centroids.get(speaker) {
                if unit_cosine(&mean, centroid) >= SAME_VOICE_THRESHOLD {
                    chosen.insert(*speaker);
                }
            }
        }
    }
    UserChoice { speakers: chosen, enroll }
}

/// Longest span embedded in one piece, and the shortest worth embedding.
const MAX_EMBED_SECS: f32 = 15.0;
const MIN_EMBED_SECS: f32 = 2.0;

/// Cuts a segment (seconds) into consecutive windows of at most 15 s for
/// speaker embedding; a remainder under 2 s is dropped. Nemotron emits long
/// monologue runs that would otherwise yield no embedding at all.
pub(crate) fn embedding_windows(start: f32, end: f32) -> Vec<(f32, f32)> {
    let mut windows = Vec::new();
    let mut cursor = start;
    while end - cursor >= MIN_EMBED_SECS {
        let stop = (cursor + MAX_EMBED_SECS).min(end);
        windows.push((cursor, stop));
        cursor = stop;
    }
    windows
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeSet, HashMap};
    use crate::diarization::DiarizationSegment;
    use crate::api::TranscriptSegment;
    use crate::database::repositories::transcript::TranscriptsRepository;
    use sqlx::sqlite::SqlitePoolOptions;

    #[test]
    fn single_mic_voice_is_you_and_enrolls() {
        let c = choose_user_speakers(&[0], &HashMap::from([(0, 30.0)]), &HashMap::new(), None);
        assert_eq!((c.speakers, c.enroll), (BTreeSet::from([0]), true));
    }

    #[test]
    fn voiceprint_selects_every_matching_cluster() {
        let centroids = HashMap::from([(0, vec![1.0, 0.0]), (1, vec![0.0, 1.0]), (2, vec![0.9, 0.1])]);
        let c = choose_user_speakers(&[0, 1, 2], &HashMap::from([(0, 5.0), (1, 50.0), (2, 5.0)]), &centroids, Some(&[1.0, 0.0]));
        assert_eq!((c.speakers, c.enroll), (BTreeSet::from([0, 2]), true));
    }

    #[test]
    fn no_voiceprint_picks_busiest_and_merges_same_voice() {
        // Nemotron split one person into channels 0 and 1; channel 2 is someone else.
        let centroids = HashMap::from([(0, vec![1.0, 0.0]), (1, vec![0.95, 0.05]), (2, vec![0.0, 1.0])]);
        let c = choose_user_speakers(&[0, 1, 2], &HashMap::from([(0, 40.0), (1, 6.0), (2, 20.0)]), &centroids, None);
        assert_eq!((c.speakers, c.enroll), (BTreeSet::from([0, 1]), false));
    }

    #[test]
    fn no_centroids_falls_back_to_busiest_without_enrolling() {
        let c = choose_user_speakers(&[0, 1], &HashMap::from([(0, 3.0), (1, 9.0)]), &HashMap::new(), Some(&[1.0, 0.0]));
        assert_eq!((c.speakers, c.enroll), (BTreeSet::from([1]), false));
    }

    #[test]
    fn no_mic_speakers_is_empty() {
        let c = choose_user_speakers(&[], &HashMap::new(), &HashMap::new(), None);
        assert_eq!((c.speakers, c.enroll), (BTreeSet::new(), false));
    }

    #[test]
    fn long_segments_are_windowed_not_skipped() {
        assert_eq!(embedding_windows(0.0, 40.0), vec![(0.0, 15.0), (15.0, 30.0), (30.0, 40.0)]);
        assert_eq!(embedding_windows(0.0, 31.0), vec![(0.0, 15.0), (15.0, 30.0)]);
        assert_eq!(embedding_windows(3.0, 4.5), vec![]);
        assert_eq!(embedding_windows(3.0, 8.0), vec![(3.0, 8.0)]);
    }

    #[test]
    fn unmatched_voiceprint_does_not_enroll() {
        let centroids = HashMap::from([(0, vec![0.0, 1.0]), (1, vec![-1.0, 0.0])]);
        let c = choose_user_speakers(&[0, 1], &HashMap::from([(0, 9.0), (1, 3.0)]), &centroids, Some(&[1.0, 0.0]));
        assert_eq!((c.speakers, c.enroll), (BTreeSet::from([0]), false));
    }

    #[test]
    fn label_rule_matches_pre_feature_provenance() {
        assert_eq!(source_from_label(Some(" you ")), Some(SourceTrack::Mic));
        assert_eq!(source_from_label(Some("You + Speaker 2")), None);
        assert_eq!(source_from_label(Some("Speaker 1 + You")), None);
        assert_eq!(source_from_label(Some("Guest")), Some(SourceTrack::System));
        assert_eq!(source_from_label(Some("Unknown")), Some(SourceTrack::System));
        assert_eq!(source_from_label(Some("Speaker 1 + Speaker 2")), Some(SourceTrack::System));
        assert_eq!(source_from_label(Some("guest + speaker 12")), Some(SourceTrack::System));
        // A pre-feature UI could rename a "You" line, so a name is not provenance.
        assert_eq!(source_from_label(Some("Alice + Speaker 3")), None);
        assert_eq!(source_from_label(Some("Youssef")), None);
        assert_eq!(source_from_label(Some("Bob")), None);
        assert_eq!(source_from_label(Some("You + Guest")), None);
        assert_eq!(source_from_label(Some("Speaker ")), None);
        assert_eq!(source_from_label(Some("Speaker 2b")), None);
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

    fn seg(start: f32, end: f32, speaker: usize) -> DiarizationSegment {
        DiarizationSegment { start, end, speaker, overlapped: false }
    }

    #[test]
    fn merge_compacts_sparse_channels_mic_first() {
        let mic = DiarizationResult { segments: vec![seg(5.0, 6.0, 3), seg(1.0, 2.0, 1)], num_speakers: 4, duration: 10.0, user_speaker: None };
        let sys = DiarizationResult { segments: vec![seg(1.5, 3.0, 2)], num_speakers: 3, duration: 12.0, user_speaker: None };
        let (merged, layout) = merge_track_results(mic, sys);
        assert_eq!((layout.mic_speakers, layout.total_speakers), (2, 3));
        let spk: Vec<(f32, usize, bool)> = merged.segments.iter().map(|s| (s.start, s.speaker, s.overlapped)).collect();
        assert_eq!(spk, vec![(1.0, 0, true), (1.5, 2, true), (5.0, 1, false)]);
        assert_eq!((merged.num_speakers, merged.duration, merged.user_speaker), (3, 12.0, None));
    }

    #[test]
    fn remote_count_splits_manual_total() {
        assert_eq!(remote_count_for(Some(3), 2), Some(1));
        assert_eq!(remote_count_for(Some(5), 1), Some(4));
        assert_eq!(remote_count_for(Some(2), 4), Some(1));
        assert_eq!(remote_count_for(None, 2), None);
    }

    #[test]
    fn mic_row_ignores_longer_system_overlap() {
        let layout = TrackLayout { mic_speakers: 2, total_speakers: 3 };
        let segs = [seg(0.0, 1.0, 1), seg(0.0, 5.0, 2)];
        assert_eq!(overlap_speakers(0.0, 5.0, &segs, Some(SourceTrack::Mic), Some(&layout)), vec![1]);
        assert_eq!(overlap_speakers(0.0, 5.0, &segs, Some(SourceTrack::System), Some(&layout)), vec![2]);
    }

    #[test]
    fn unknown_source_uses_all_tracks() {
        let layout = TrackLayout { mic_speakers: 1, total_speakers: 2 };
        let segs = [seg(0.0, 4.0, 0), seg(1.0, 4.0, 1)];
        assert_eq!(overlap_speakers(0.0, 4.0, &segs, None, Some(&layout)), vec![0, 1]);
    }

    #[test]
    fn same_track_simultaneous_voices_both_label() {
        let layout = TrackLayout { mic_speakers: 2, total_speakers: 2 };
        let segs = [seg(0.0, 4.0, 0), seg(1.0, 3.0, 1)];
        assert_eq!(overlap_speakers(0.0, 4.0, &segs, Some(SourceTrack::Mic), Some(&layout)), vec![0, 1]);
    }

    #[test]
    fn naming_numbers_sparse_non_user_speakers_contiguously() {
        let segs = [seg(0.0, 1.0, 0), seg(1.0, 2.0, 3), seg(2.0, 3.0, 5)];
        let n = SpeakerNaming::new(&segs, BTreeSet::from([3]), HashMap::new(), HashMap::new());
        assert_eq!(n.label(0), "Speaker 1");
        assert_eq!(n.label(3), "You");
        assert_eq!(n.label(5), "Speaker 2");
    }

    #[test]
    fn row_label_puts_you_first_and_collapses_two_user_clusters() {
        let segs = [seg(0.0, 1.0, 0), seg(0.0, 1.0, 1), seg(0.0, 1.0, 2)];
        let n = SpeakerNaming::new(&segs, BTreeSet::from([1, 2]), HashMap::new(), HashMap::from([(0, "Alice".into())]));
        assert_eq!(n.row_label(&[0, 1, 2]).as_deref(), Some("You + Alice"));
        assert_eq!(n.row_label(&[]), None);
    }

    async fn memory_pool() -> sqlx::SqlitePool {
        SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap()
    }

    #[tokio::test]
    async fn migration_backfills_source_type_with_the_same_rule() {
        let pool = memory_pool().await;
        sqlx::query("CREATE TABLE transcripts(id TEXT PRIMARY KEY, meeting_id TEXT, speaker TEXT)")
            .execute(&pool).await.unwrap();
        let cases: [(&str, Option<&str>, Option<&str>); 16] = [
            ("a", Some("You"), Some("mic")),
            ("b", Some("You + Speaker 2"), None),
            ("c", Some("Guest"), Some("system")),
            ("d", Some("Alice + Speaker 3"), None),
            ("e", Some("Youssef"), None),
            ("f", None, None),
            ("g", Some("Speaker 1 + Speaker 2"), Some("system")),
            ("h", Some("Unknown"), Some("system")),
            ("i", Some(" guest + speaker 12 "), Some("system")),
            ("j", Some("Bob"), None),
            ("k", Some("You + Guest"), None),
            ("l", Some("Speaker "), None),
            ("m", Some("Speaker 2b"), None),
            ("n", Some(""), None),
            ("o", Some(" YOU "), Some("mic")),
            ("p", Some("Guest + Speaker 3 + Unknown"), Some("system")),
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
            sequence_id: None,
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
