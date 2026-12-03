# Microphone diarized like system audio — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The microphone is diarized like system audio, both in post-call "Identify speakers" and in live Pyannote labeling, so several people in the room get separate labels. Only voices identified as the user become "You".

**Architecture:** The dual-track path in `diarization/mod.rs::diarize_meeting` stops collapsing mic output to speaker 0. Mic and system results are merged into one contiguous index space (mic first), with a `TrackLayout` recording which indices came from which track. Each transcript row is labeled only from segments of its own capture track, read from a new durable `transcripts.source_type` column, because the label "You" can no longer carry provenance. "You" is chosen per mic cluster by voiceprint, with a busiest-voice fallback and a same-voice merge.

**Tech Stack:** Rust (Tauri backend, sqlx/SQLite, ONNX Nemotron Sortformer + Pyannote/WeSpeaker); one frontend field (`source_type`) passed through to save. No UI changes.

**Spec:** Decisions from the 2026-12-03 design conversation, restated here because no separate spec file exists:
1. Treat local (mic) and system audio the same: no speaker-count guessing, no thresholds for "multiple people on mic", no new UI.
2. Scope = post-call Identify Speakers **and live Pyannote** (Task 6). **Live Nemotron mic diarization is out of scope.** It needs a second streaming session and is tracked in https://github.com/erlendfh/meetily/issues/2. With live Nemotron selected, mic turns stay "You" during the call.
3. Echo (remote voices leaking into the mic) is explicitly out of scope; tracked in https://github.com/erlendfh/meetily/issues/3.
4. "You" is decided by voiceprint, never by a model speaker number. Fallback when there is no voiceprint/match: the mic voice with the most speech.
5. Capture provenance must survive relabeling → persist `source_type` (`mic` / `system`).

## Global Constraints

- Rerunning speaker identification preserves transcript text, row identity and timestamps (`docs/DEVELOPMENT_MAP.md` §3); labels only.
- Do not mix mic and system audio before attribution; each track is diarized from its own file.
- `source_type` values are exactly `'mic'` and `'system'`, or NULL (unknown). These are already the values used by the test schema in `database/repositories/person.rs:1720`.
- Diarization never writes `source_type`. It is set only by the migration backfill, recording save and retranscription. NULL means unknown, and those rows are labeled without a track filter. The label rule (`source_from_label`) is used only by the migration backfill, mirrored in SQL. It is never applied at save or rerun time: after this feature relabels a mic row "Speaker 3", the rule would wrongly call it `system`.
- A missing WeSpeaker model, a missing voiceprint, or an embedding failure must never fail the rerun; fall back and log.
- Only enroll the user voiceprint from clusters chosen by being the only mic voice or by a voiceprint match. Never enroll from a busiest-voice guess. Also keep today's consistency gate before `update_from_embeddings`: ≥3 vectors, and `clustering::agglomerative(&vectors, None, DEFAULT_THRESHOLD)` yields one cluster.
- Keep `labels.truncate(3)` and the existing overlap cutoff rules (`max(primary * 0.20, 0.08)` seconds plus a ≥0.08 s simultaneous check).
- Named (non-generated) labels on rows are still preserved as today.
- Native tests run from `frontend/src-tauri`: `cargo test -p meetily --lib <filter>`.

## Review Focus

1. **Solo mic split by Nemotron, no voiceprint:** a one-person mic that Nemotron splits into two channels should still read only "You". This is covered by the same-voice merge test in Task 4. Real-meeting confirmation is in Task 5, Step 6.
2. **Mic line while a remote person talks longer:** the row's label comes only from mic speakers (Task 2: `mic_row_ignores_longer_system_overlap`).
3. **Second rerun after the first relabel:** mic rows now say "Speaker 2", but their stored `source_type` keeps them on the mic track. A second run gives identical labels (Task 5: `rerun_twice_keeps_track_assignment`). An ambiguous legacy row stays NULL across both runs (`ambiguous_row_stays_unknown_across_reruns`).
4. **WeSpeaker/voiceprint unavailable:** the rerun completes, the busiest mic voice becomes "You", and nothing is enrolled (Task 4: `no_centroids_falls_back_to_busiest_without_enrolling`).
5. **Live recovery without the field:** a meeting recovered from IndexedDB before this change saves with `source_type` NULL instead of guessing from labels (Task 1 test: `save_without_source_type_stores_null`).
6. **Pyannote manual count:** count 3 with two mic voices sends 1 to the system track. Count 1 keeps the mic as one voice and skips system (Task 3: `remote_count_splits_manual_total`).

---

## File Structure

| File | Responsibility |
| --- | --- |
| Create `frontend/src-tauri/migrations/20261203000000_add_transcript_source_type.sql` | Column + backfill from pre-feature labels. |
| Create `frontend/src-tauri/src/diarization/source_tracks.rs` | Pure: `SourceTrack`, label→source rule, `TrackLayout`, track merge, per-row overlap speakers, `SpeakerNaming`, `choose_user_speakers`. No I/O. |
| Modify `frontend/src-tauri/src/diarization/mod.rs` | Declare module; extract `diarize_dual_tracks`; rewire row labeling in `diarize_meeting`; delete `apply_source_track_hint` and its 5 tests (behavior re-covered in `source_tracks` tests). |
| Modify `frontend/src-tauri/src/diarization/voice_profiles.rs` | Split `match_offline_speakers` into `cluster_embeddings` + `names_for_embeddings`. |
| Modify `frontend/src-tauri/src/diarization/voiceprint.rs` | Add `cosine` visibility (`pub(crate)`). |
| Modify `frontend/src-tauri/src/database/repositories/transcript.rs:64` | Write `source_type` on recording save. |
| Modify `frontend/src-tauri/src/audio/retranscription.rs:~600,654` | Write `source_type` from the source hint before manual-name overlay. |
| Modify `docs/DEVELOPMENT_MAP.md`; Create `docs/LOCAL_MULTI_SPEAKER.md` | New data flow, invariants, tests, limits. |

---

### Task 1: Durable capture provenance (`source_type`)

**Files:**
- Create: `frontend/src-tauri/migrations/20261203000000_add_transcript_source_type.sql`
- Create: `frontend/src-tauri/src/diarization/source_tracks.rs` (only `SourceTrack` + `source_from_label` in this task)
- Modify: `frontend/src-tauri/src/diarization/mod.rs` (`pub mod source_tracks;`)
- Modify: `frontend/src-tauri/src/database/repositories/transcript.rs:64`
- Modify: `frontend/src-tauri/src/audio/retranscription.rs` (segment loop ~597 and INSERT ~654)
- Test: `source_tracks.rs` `#[cfg(test)]`, plus a migration test next to `summary/llm_client.rs:473`'s pattern (`sqlx::migrate!("./migrations").run(&pool)`), placed in `source_tracks.rs` tests

**Interfaces:**
- Produces:
  - `TranscriptUpdate.source_type: &'static str` (`"mic"` / `"system"`), set from `chunk.device_type` in `worker.rs`.
  - Frontend `Transcript.source_type?: 'mic' | 'system'` (`frontend/src/types/index.ts`), copied from the update in `TranscriptContext.tsx:~282` and `:~398`.
  - `api::TranscriptSegment.source_type: Option<String>` with `#[serde(default)]`.
  - `pub enum SourceTrack { Mic, System }` (`Clone, Copy, Debug, PartialEq, Eq, Hash`)
  - `impl SourceTrack { pub fn as_db(self) -> &'static str; pub fn from_db(value: &str) -> Option<Self> }`
  - `pub fn source_from_label(label: Option<&str>) -> Option<SourceTrack>`. This rule is valid only for labels written before this feature relabels anything, i.e. while mic rows always carried a lone "You" component:
    - a trimmed, case-insensitive lone `you` → `Mic`;
    - any `" + "`-separated component equal to `you` → `None` (ambiguous overlap);
    - any other non-empty label → `System`;
    - empty or None → `None`.

- [ ] **Step 1: Write failing tests**

```rust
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

#[tokio::test]
async fn migration_backfills_source_type_with_the_same_rule() {
    // in-memory pool; create the pre-feature table
    // `transcripts(id TEXT PRIMARY KEY, meeting_id TEXT, speaker TEXT)`, insert the rows,
    // then run the migration file once:
    // sqlx::raw_sql(include_str!("../../migrations/20261203000000_add_transcript_source_type.sql"))
    // and assert per row:
    // "You"->"mic", "You + Speaker 2"->NULL, "Guest"->"system",
    // "Alice + Speaker 3"->"system", "Youssef"->"system", NULL speaker->NULL.
}

#[tokio::test]
async fn save_without_source_type_stores_null() {
    // TranscriptsRepository::save_transcript on a migrated in-memory pool with
    // two segments: one "Speaker 2" with source_type Some("mic"), one "You"
    // with None. Assert the stored source_type is "mic" and NULL, so the
    // label is never consulted at save time.
}
```

- [ ] **Step 2: Run them and confirm they fail**

Run: `cargo test -p meetily --lib diarization::source_tracks`
Expected: compile error / FAIL (module missing).

- [ ] **Step 3: Write the migration**

`ALTER TABLE transcripts ADD COLUMN source_type TEXT;` followed by one `UPDATE ... WHERE source_type IS NULL` that mirrors `source_from_label`:
- `lower(trim(speaker)) = 'you'` → `'mic'`;
- `(' + ' || lower(trim(speaker)) || ' + ') LIKE '% + you + %'` → NULL;
- `trim(coalesce(speaker,'')) <> ''` → `'system'`.

Put a header comment saying the rule is valid only for pre-feature labels.

- [ ] **Step 4: Implement `SourceTrack`, `as_db`/`from_db`, `source_from_label`**

- [ ] **Step 5: Write `source_type` when transcripts are inserted**

Recording save (`transcript.rs:64`): add the `source_type` column, bound to `segment.source_type.as_deref().and_then(SourceTrack::from_db).map(SourceTrack::as_db)`. Invalid or missing values are stored as NULL.

The source must come from the capture device, **not** from the label. After Task 6 a live mic line can say "Speaker 2". The value travels from `worker.rs` (`TranscriptUpdate.source_type`), through `TranscriptContext` and `storageService.saveMeeting`'s `transcripts` payload (unchanged, the field rides along), to `api_save_transcript`. Transcripts recovered from before this change have no field and are stored as NULL.

Fix every struct-literal construction of `TranscriptSegment` and `TranscriptUpdate` that the compiler flags. Frontend tests: extend the TranscriptContext test that checks `speaker` mapping to assert `source_type` is copied, and run it on its own (`bun test <that file>`).

Retranscription: compute the source from the source hint *before* the manual-name overlay at `retranscription.rs:~597`, which can rename "Guest" rows to a person. Keep the values in a `Vec<Option<SourceTrack>>` parallel to `segments` and bind them in the INSERT at `~654`.

`import.rs:744` stays NULL, because imports are a single mixed file.

- [ ] **Step 6: Update test schemas that create `transcripts` by hand**

`SELECT * FROM transcripts` at `repositories/meeting.rs:82,171` maps by column name through `FromRow`, so the extra column is ignored. Confirm that by running those tests.

Add `source_type TEXT` where a test will hit the new SELECT. Today that is the `transcripts` table in `diarization/mod.rs:1724`; check the schemas in `repositories/transcript.rs:309` and `repositories/meeting.rs:333` too.

- [ ] **Step 7: Run the tests**

Run: `cargo test -p meetily --lib source_tracks` then `cargo test -p meetily --lib repositories` then `cargo test -p meetily --lib retranscription`
Expected: PASS.

- [ ] **Step 8: Commit**

```bash
git add frontend/src-tauri/migrations/20261203000000_add_transcript_source_type.sql frontend/src-tauri/src/diarization/source_tracks.rs frontend/src-tauri/src/diarization/mod.rs frontend/src-tauri/src/database/repositories/transcript.rs frontend/src-tauri/src/audio/retranscription.rs
git commit -m "feat(diarization): persist transcript capture source"
```

---

### Task 2: Track-aware row labeling (pure)

**Files:**
- Modify: `frontend/src-tauri/src/diarization/source_tracks.rs`
- Test: same file

**Interfaces:**
- Consumes: `SourceTrack` (Task 1), `super::DiarizationSegment`.
- Produces:
  - `pub struct TrackLayout { pub mic_speakers: usize, pub total_speakers: usize }`. Indices `0..mic_speakers` came from the mic file; `mic_speakers..total_speakers` came from the system file.
  - `impl TrackLayout { pub fn track_of(&self, speaker: usize) -> SourceTrack }`
  - `pub fn overlap_speakers(start: f32, end: f32, segments: &[DiarizationSegment], track: Option<SourceTrack>, layout: Option<&TrackLayout>) -> Vec<usize>`. It filters segments to the row's track when both `track` and `layout` are `Some`, then applies the existing primary + simultaneous rule moved verbatim from `mod.rs:~1418-1446`. It returns indices sorted ascending, or empty if nothing overlaps.
  - `pub struct SpeakerNaming { user: BTreeSet<usize>, manual: HashMap<usize,String>, profiles: HashMap<usize,String>, generic: HashMap<usize,usize> }`
  - `impl SpeakerNaming { pub fn new(segments: &[DiarizationSegment], user: BTreeSet<usize>, manual: HashMap<usize,String>, profiles: HashMap<usize,String>) -> Self; pub fn label(&self, speaker: usize) -> String; pub fn row_label(&self, speakers: &[usize]) -> Option<String> }`
    - The precedence in `label` is unchanged: user → "You", then manual name, then profile name, then `Speaker N`.
    - Generic numbering counts only non-user speakers that have at least one segment, ordered by index, starting at `1`. Sparse indices therefore number contiguously.
    - `row_label` maps the speakers through `label`, moves "You" first, removes duplicates while keeping order (two user clusters give one "You"), truncates to 3 and joins with `" + "`. It returns `None` for an empty list.

- [ ] **Step 1: Write failing tests**

```rust
fn seg(start: f32, end: f32, speaker: usize) -> DiarizationSegment {
    DiarizationSegment { start, end, speaker, overlapped: false }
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
```

- [ ] **Step 2: Run them and confirm they fail**

Run: `cargo test -p meetily --lib source_tracks`
Expected: FAIL / compile error on the missing items.

- [ ] **Step 3: Implement `TrackLayout`, `overlap_speakers`, `SpeakerNaming`** (copy the cutoff and simultaneity logic from `mod.rs`; don't reinvent it)

- [ ] **Step 4: Run the tests and confirm they pass**

Run: `cargo test -p meetily --lib source_tracks`
Expected: PASS.

- [ ] **Step 5: Commit** — `git commit -m "feat(diarization): track-aware row labeling helpers"`

---

### Task 3: Diarize the mic track like the system track

**Files:**
- Modify: `frontend/src-tauri/src/diarization/source_tracks.rs` (pure merge + count helpers)
- Modify: `frontend/src-tauri/src/diarization/mod.rs:1035-1213` (extract the dual-track block into `diarize_dual_tracks`)

**Interfaces:**
- Consumes: `TrackLayout` (Task 2).
- Produces:
  - `pub fn merge_track_results(mic: DiarizationResult, system: DiarizationResult) -> (DiarizationResult, TrackLayout)`
    - Each track's speakers are re-indexed separately into contiguous indices, in order of first segment start; mic indices come first and system indices are offset after them.
    - Segments are sorted by start time. `overlapped` is set when another speaker overlaps, across both tracks, matching today's behavior.
    - `num_speakers` is `layout.total_speakers` and `duration` is the larger of the two. `user_speaker` is `None`, because the user is decided in Task 4.
  - `pub fn remote_count_for(num_speakers: Option<usize>, mic_voices: usize) -> Option<usize>`: `Some(k)` returns `Some(k.saturating_sub(mic_voices).max(1))`, and `None` returns `None`. It is only called when `k >= 2`.
  - In `mod.rs`: `fn diarize_dual_tracks(mic_wav: &Path, system_wav: &Path, engine: &str, num_speakers: Option<usize>, threshold: Option<f32>) -> Result<(DiarizationResult, TrackLayout)>`
    - Nemotron: diarize the mic, call `reset_streaming_state`, diarize the system file, then merge. Both files use the same `max_spks` and threshold as today. **Remove the `s.speaker = 0` collapse.**
    - Pyannote: when `num_speakers == Some(1)`, the mic gets `Some(1)` and the system result is the existing empty result (the "just me" short-circuit is kept). Otherwise the mic gets `None` (the threshold decides), and the system gets `remote_count_for(num_speakers, mic_result.num_speakers)`.
    - Nemotron also keeps the `Some(1)` short-circuit. `num_speakers` is forced to None for Nemotron at `mod.rs:1001`, so in practice it is never hit; leave it consistent.
    - Move the existing Pyannote-only voiceprint enrollment (`mod.rs:1117-1151`) out. Task 4 replaces it.

- [ ] **Step 1: Write failing tests**

```rust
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
```

- [ ] **Step 2: Run them and confirm they fail** — `cargo test -p meetily --lib source_tracks`

- [ ] **Step 3: Implement the helpers, then extract `diarize_dual_tracks`**. The closure in `diarize_meeting` calls it. Until Task 5 rewires the caller, pass `user_speaker: Some(0)` through a temporary shim **only if** that's needed to keep things compiling. Task 5 deletes the shim.

- [ ] **Step 4: Run the tests and confirm they pass** — `cargo test -p meetily --lib diarization`

- [ ] **Step 5: Commit** — `git commit -m "feat(diarization): keep every mic voice in dual-track diarization"`

---

### Task 4: Choose which mic voices are "You"

**Files:**
- Modify: `frontend/src-tauri/src/diarization/source_tracks.rs` (`choose_user_speakers`)
- Modify: `frontend/src-tauri/src/diarization/voice_profiles.rs:183-224`
- Modify: `frontend/src-tauri/src/diarization/voiceprint.rs` (`cosine` → `pub(crate)`)

**Interfaces:**
- Consumes: `TrackLayout`, the merged result (Task 3).
- Produces:
  - `pub struct UserChoice { pub speakers: BTreeSet<usize>, pub enroll: bool }`
  - `pub const SAME_VOICE_THRESHOLD: f32 = 0.45;`. This starts at `voiceprint::MATCH_THRESHOLD` and is to be tuned with the real fixtures in Task 5.
  - `pub fn choose_user_speakers(mic_speakers: &[usize], speech_secs: &HashMap<usize, f32>, centroids: &HashMap<usize, Vec<f32>>, voiceprint: Option<&[f32]>) -> UserChoice`. The rules, in order:
    1. No mic speakers → empty set, `enroll: false`.
    2. Exactly one mic speaker → that speaker, `enroll: true`. This is today's solo behavior.
    3. A voiceprint is present → every mic speaker whose centroid has cosine ≥ `voiceprint::MATCH_THRESHOLD` with the voiceprint; `enroll: true` if any match.
    4. Otherwise (no voiceprint, or no match) → the speaker with the most `speech_secs` (lowest index on a tie), `enroll: false`.
    5. Then add every remaining mic speaker whose centroid has cosine ≥ `SAME_VOICE_THRESHOLD` with the mean centroid of the speakers chosen so far. A speaker without a centroid never joins.
  - `voice_profiles::cluster_embeddings(track: &Path, segments: &[DiarizationSegment]) -> Result<HashMap<usize, Vec<Vec<f32>>>>`: the existing per-segment loop, which keeps segments ≥2 s with no same-track overlap, up to `MATCH_TURNS` vectors per speaker. **Change:** segments longer than 15 s are cut into consecutive windows of 15 s or less, rather than skipped; a remainder shorter than 2 s is dropped. Nemotron emits long monologue runs, and skipping them would leave a solo user's split channel with no centroid, so the same-voice merge could never fire. Put the window arithmetic in a pure `pub(crate) fn embedding_windows(start: f32, end: f32) -> Vec<(f32, f32)>` in `source_tracks.rs`.
  - `voice_profiles::names_for_embeddings(embeddings: &HashMap<usize, Vec<Vec<f32>>>) -> Result<HashMap<usize, String>>`: the existing mean + `best_match` step. It needs at least 2 vectors per speaker.
  - `match_offline_speakers` keeps its signature and becomes `cluster_embeddings` + `names_for_embeddings`.
  - In `mod.rs`: `fn identify_dual_track_users(mic_wav: &Path, system_wav: &Path, result: &DiarizationResult, layout: &TrackLayout, meeting_id: &str) -> (BTreeSet<usize>, HashMap<usize, String>)`. It never fails.
    - It builds mic embeddings, centroids (the mean of each speaker's vectors) and `speech_secs` from the mic segments, then calls `choose_user_speakers`.
    - When `enroll` is true **and** the consistency gate passes (see Global Constraints), it calls `voiceprint::update_from_embeddings` with all vectors of the chosen speakers.
    - It logs, at info level, each mic cluster's speech seconds, its cosine to the voiceprint and its cosine to the chosen centroid. Task 5, Step 6 tunes `SAME_VOICE_THRESHOLD` from these numbers.
    - Profile names come from the mic embeddings for mic speakers outside the user set, and from `match_offline_speakers(system_wav, system segments)` for system speakers. The two maps are merged; their index sets don't overlap.
    - Every error is logged with `log::warn!` and replaced by an empty map or empty set, which leads to fallback 4.
  - Expose `pub fn cosine(a: &[f32], b: &[f32]) -> f32` from `voiceprint.rs` for Task 6 as well.

- [ ] **Step 1: Write failing tests**

```rust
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
```

- [ ] **Step 2: Run them and confirm they fail** — `cargo test -p meetily --lib source_tracks`

- [ ] **Step 3: Implement `choose_user_speakers`; split `match_offline_speakers`; implement `identify_dual_track_users`**

- [ ] **Step 4: Run the tests and confirm they pass** — `cargo test -p meetily --lib diarization`. Existing voice-profile tests must still pass.

- [ ] **Step 5: Commit** — `git commit -m "feat(diarization): identify the user among mic voices by voiceprint"`

---

### Task 5: Wire into `diarize_meeting`, remove the source hint, document

**Files:**
- Modify: `frontend/src-tauri/src/diarization/mod.rs:1030-1475` (and delete `apply_source_track_hint` at `:1687` with its five tests at `:1739-1777`)
- Create: `docs/LOCAL_MULTI_SPEAKER.md`
- Modify: `docs/DEVELOPMENT_MAP.md` (lines 26, 129, 181-182, §3 near line 213: link the new note)

**Interfaces:**
- Consumes everything above. The blocking closure returns `(DiarizationResult, Option<TrackLayout>, BTreeSet<usize> /*user speakers*/, HashMap<usize,String> /*profile names*/)`. On the dual path these come from `diarize_dual_tracks` + `identify_dual_track_users`. On the mixed-file path they are `None`, the set derived from `result.user_speaker` or the existing `user_ranges` overlap logic (unchanged, mixed path only), and an empty map.

Row loop changes:
- The SELECT also reads `source_type`.
- For each row, `source = source_type.as_deref().and_then(SourceTrack::from_db)`. No label fallback: NULL means unknown, so the row is unfiltered. `persist_speaker_labels` is unchanged.
- Labels come from `naming.row_label(&overlap_speakers(s, e, &result.segments, source, layout.as_ref()))`.
- When nothing overlaps, keep the existing label, as today's fallback minus the hint.
- Manual-name cluster matching skips every index in the user set (it currently skips only `Some(user)`). It also only matches a cluster to ranges from rows of the same track when the layout and the row source are known.

- [ ] **Step 1: Write failing tests** in `mod.rs` tests. They exercise the row-labeling path through a pure helper extracted from the loop, `fn label_rows(rows: &[LabelRow], result: &DiarizationResult, layout: Option<&TrackLayout>, naming: &SpeakerNaming) -> Vec<(String, Option<String>)>` with `struct LabelRow { id: String, start: Option<f64>, end: Option<f64>, existing: Option<String>, source_type: Option<String> }`:

```rust
#[test]
fn in_room_voice_on_mic_gets_its_own_label() {
    // layout: mic 0 (user), 1 (colleague); system 2
    // rows: r1 mic 0-3s "You", r2 mic 4-7s "You", r3 system 4-7s "Guest"
    //       (source_type "mic","mic","system")
    // segments: (0,3,0) (4,7,1) (4,7,2)
    // expect labels: r1 "You", r2 "Speaker 1", r3 "Speaker 2"
}

#[test]
fn rerun_twice_keeps_track_assignment() {
    // second pass: same segments, rows now carry the first pass's labels
    // ("Speaker 1" with source_type "mic"); expect identical labels
}

#[test]
fn ambiguous_row_stays_unknown_across_reruns() {
    // row "You + Speaker 2", source_type NULL; segments mic (0,4,0) system (1,4,2)
    // layout mic 1, total 3 (index 0 = user); pass 1 unfiltered -> "You + Speaker 1"
    // pass 2: feed "You + Speaker 1" back with source_type still NULL ->
    //         still unfiltered, same "You + Speaker 1" (not narrowed to one track)
}

#[test]
fn named_row_is_preserved() {
    // row "Alice", source_type "mic" -> label untouched
}
```

Also run the existing `label_reruns_preserve_text_timing_and_rollback_as_a_unit` test unchanged, apart from the schema column added in Task 1. It proves that text and timing are preserved and that rollback still works.

- [ ] **Step 2: Run them and confirm they fail** — `cargo test -p meetily --lib diarization::tests`

- [ ] **Step 3: Implement `label_rows` and rewire `diarize_meeting`; delete `apply_source_track_hint` and its tests; remove any Task 3 shim**

- [ ] **Step 4: Run the full native suite**

Run: `cargo test -p meetily --lib`
Expected: PASS; ignored model tests stay ignored (report that they did not run).

- [ ] **Step 5: Write the docs**

`docs/LOCAL_MULTI_SPEAKER.md` covers:
- the data flow: two tracks → merge/layout → user choice → per-track row labels;
- the `source_type` contract and its backfill rule;
- the user-choice rules and their thresholds;
- what's unchanged: live recording, and echo (an open limit);
- the limit that retranscription's manual-name overlay (`retranscription.rs:~600`) still skips mic rows, so an in-room colleague's name doesn't survive a retranscribe (rerunning Identify Speakers restores it through manual-name matching);
- the limit that the folder `transcripts.json` carries `speaker` only, not `source_type`;
- test names;
- qualification status.

In `DEVELOPMENT_MAP.md`:
- line 26: provenance is now `transcripts.source_type`, not the "You" label;
- lines 129 and 181-182: during live recording the mic is still "You"; after the call, mic voices are diarized and "You" is chosen by voiceprint;
- §3: link the new note.

- [ ] **Step 6: Real-meeting qualification (needs the user)**

Build the app and rerun Identify Speakers on:
- (a) a real solo-mic meeting;
- (b) a real meeting with ≥2 people on the mic.

Do this with both Nemotron and Pyannote, and record before/after label counts in `docs/LOCAL_MULTI_SPEAKER.md`. Report two numbers from these runs, plus the logged cosines:
- solo-meeting mic rows that lost "You";
- multi-person mic rows wrongly merged into "You".

Tune `SAME_VOICE_THRESHOLD` from them. Same-room voices on one mic score higher than voices across mics, so 0.45 may be too loose. Never commit those recordings or databases. State which fixtures were used and that this is not an accuracy benchmark.

- [ ] **Step 7: Commit** — `git commit -m "feat(diarization): label in-room voices on the microphone track"`

---

### Task 6: Live Pyannote labels mic voices too

**Files:**
- Modify: `frontend/src-tauri/src/diarization/online.rs:51-329`
- Modify: `frontend/src-tauri/src/audio/transcription/worker.rs:1-22` (module docs), `:199-221` (microphone arm)
- Test: `online.rs` `#[cfg(test)]` (pure helper only; the ONNX model is not loaded in tests)

**Interfaces:**
- Consumes: `voiceprint::MATCH_THRESHOLD`, `voiceprint::cosine` (Task 4).
- Produces:
  - In `OnlineDiarizer`, a new field `user_anchor: Option<usize>` replaces the mic-ratio `user_speaker()` heuristic. That heuristic stops working once colleagues also arrive on the mic, so delete `user_speaker`, `USER_MIC_RATIO` and `USER_MIN_SEGMENTS`.
  - `fn resolve_user_anchor(current: Option<usize>, speaker: usize, mic: bool, voiceprint_seeded: bool) -> Option<usize>`, a pure function:
    - an existing anchor never changes;
    - if seeded from a voiceprint, the anchor is `0` from `start()`;
    - otherwise the first speaker assigned on the mic path becomes the anchor;
    - the system path never sets it.
  - `LiveSpeaker.is_user == (Some(index) == user_anchor)` on both paths. The system path still skips the anchor centroid when matching (today's `user_idx` skip, now using the anchor).
  - Short or failed-embedding mic segments reuse `last_mic_speaker`. `is_user` is computed from the anchor, not forced `true`. When there is no mic speaker yet, the turn falls back to "You" in `worker.rs` (`None` result).
  - Profile names (`voice_profiles::best_match`) are now computed for non-anchor speakers on **both** paths. The anchor never gets a profile name.

The rule is deliberately stable rather than smart. Live labels are provisional and the post-call pass (Tasks 2–5) relabels with the whole recording. A first-speaker anchor never flips mid-call, while a "busiest so far" rule would.

`worker.rs` microphone arm: use the result like the system arm does.
- `Some(s) if s.is_user` → `"You"`;
- `Some(s)` → `s.profile_name.unwrap_or_else(|| format!("Speaker {}", s.index + 1))`;
- `None` (Pyannote inactive, or live Nemotron selected) → `"You"`, as today.

Update the module doc at `worker.rs:9-22` to describe this.

- [ ] **Step 1: Write failing tests**

```rust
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
```

- [ ] **Step 2: Run them and confirm they fail** — `cargo test -p meetily --lib diarization::online`

- [ ] **Step 3: Implement the anchor in `online.rs` and the microphone arm in `worker.rs`**

- [ ] **Step 4: Run the tests and confirm they pass** — `cargo test -p meetily --lib diarization::online` then `cargo test -p meetily --lib transcription`

- [ ] **Step 5: Update the docs.** In `docs/LOCAL_MULTI_SPEAKER.md`, add a live section covering the anchor rule, the fact that live Nemotron is unchanged, and a link to https://github.com/erlendfh/meetily/issues/2. In `DEVELOPMENT_MAP.md`, change the diagram line `microphone: You` to `microphone: Pyannote anchor/Speaker N; Nemotron selected: You`.

- [ ] **Step 6: Live qualification (needs the user).** Record a short meeting with Pyannote selected and two people on the mic. Report whether the second voice gets its own live label, and whether "You" stays stable. This also covers the frontend live speakers list (`LivePanel.tsx`), which keys off `isUser` and the "You" label.

- [ ] **Step 7: Commit** — `git commit -m "feat(live): label in-room mic voices with live Pyannote"`
