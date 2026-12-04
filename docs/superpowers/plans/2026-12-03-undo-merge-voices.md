# Undo merge voices — implementation plan

Spec: `docs/superpowers/specs/2026-12-03-undo-merge-voices-design.md` (read it
first; it is authoritative). This plan covers phases 1 and 2. Phase 3 (drop the
`person_speakers` view) is left for a later release, as the spec requires.

Native code lives in `frontend/src-tauri/src`. Run native tests from
`frontend/src-tauri` with `cargo test -p meetily --lib <filter>`. Frontend
tests: from `frontend/`, one Bun process per file
(`pnpm dlx bun@1.3.10 test <file>`, or the full `scripts/test-isolated.mjs`).

## Shared interface: `database/repositories/voices.rs` (Task 2)

All later tasks use this module; nothing else writes `meeting_voices` /
`transcript_voices` directly, except the migration.

```rust
pub(crate) struct VoiceRow { id, meeting_id, label, source_type: Option<String>,
    person_id: Option<String>, merged_into_id: Option<String>,
    merged_at: Option<String>, merge_kind: Option<String> }

// Find the voice with `label` in the meeting or insert one (uuid id). Never
// links a person; callers do that.
async fn ensure_voice(tx, meeting_id, label) -> Result<String /*id*/>
// Follow merged_into_id to the end (bounded by the meeting's voice count).
async fn effective_voice(tx, voice_id) -> Result<VoiceRow>
// Replace a line's slots with one per ` + ` component of `label`
// (detected_voice_id = ensure_voice(component)), assigned = NULL.
async fn write_line_voices(tx, meeting_id, transcript_id, label: Option<&str>)
// Rebuild transcripts.speaker for the given lines (or the whole meeting) from
// their slots: resolve, dedup keep-first, `You` first, max 3, join " + ".
// Lines with no slots are left as they are.
async fn recompute_cache(tx, meeting_id, transcript_ids: Option<&[String]>)
async fn merge_voice(tx, meeting_id, source_id, target_id, kind: &str) // cycle check
async fn undo_voice_merge(tx, meeting_id, voice_id)      // spec's undo rule
async fn reassign_slot(tx, meeting_id, transcript_id, slot, voice_id)
async fn undo_reassignment(tx, transcript_id, slot)
async fn recent_merges(pool, meeting_id) -> Vec<RecentMerge> // kind='voice', has lines, merged_at DESC
async fn delete_meeting_voices(tx, meeting_id)              // transcript_voices then meeting_voices
async fn delete_line_voices(tx, meeting_id)                 // transcript_voices for the meeting's lines
async fn prune_unused_voices(tx, meeting_id)                // no lines and no person
```

`next_available_speaker_label` (in `person.rs`) also considers
`meeting_voices.label`.

## Tasks

1. **Migration + backfill.** `migrations/20261204000000_meeting_voices.sql`
   following spec "Migration and backfill" steps 1–6; add it to
   `.gitattributes`. Tests: backfill from a fixture with overlap labels, named
   voices without lines, both-track labels; 0.2.6 CRLF-checksum fixture repairs
   and migrates to head; a second startup does not run the repair
   (`database/manager.rs` tests). Existing person.rs/other tests that write
   `person_speakers` directly must be moved to `meeting_voices` (view is
   read-only).
2. **Voice core module** (`voices.rs`) per the interface above, with the cache
   and merge tests from the spec (chains, cycles, dedup, You-first, max 3,
   reassignment touches only one slot, undo restores byte-identical rows).
3. **Move `person.rs` writers**: `ensure_label_identity`, `link_named_speakers`,
   `rename_meeting_speaker` (merge if target voice exists, else rename;
   blank = remove name), `reassign_transcript_speaker_component`
   (`assigned_voice_id`), `reconcile_speaker_identity`, `relabel_person`,
   `merge_people` (`merge_kind='contact'`), `delete_person`. Return values the
   frontend uses stay the same. Tests per spec.
4. **Other writers**: `transcript.rs` save writes slots; `meeting.rs` delete
   deletes voice rows explicitly; `retranscription.rs` deletes slots before
   re-insert, writes slots, prunes; `diarization/mod.rs`
   `persist_speaker_labels` + rerun contact links (rerun rules in spec). The
   coverage test (every non-NULL speaker has matching slots) after each path.
5. **IPC**: `undo_voice_merge(meeting_id, voice_id)`,
   `undo_transcript_reassignment(transcript_id, slot)`,
   `list_recent_voice_merges(meeting_id)`; register in `lib.rs`; mirror
   `transcripts.json` as the existing speaker commands do.
6. **Phase 2 readers**: `action_item.rs:143`, `group.rs:372`,
   `voice_profiles.rs:421/437/537`, `diarization/mod.rs:1302` read
   `meeting_voices` (effective, person-linked) instead of the view.
7. **Live save replay**: save receives native labels + `aliases` + `turns`
   (`transcript.rs`, `recording_saver`, `TranscriptContext.tsx`,
   `useTranscriptRecovery.ts`, `live-speaker-edits.ts`); replay as merges /
   renames / reassignments; clear the localStorage edits after save. Native
   test: aliases+turns produce undoable merges; recovery save same. Frontend
   test: saved cache equals `editedSpeaker`.
8. **Undo UI**: Undo toast after "Merge into …" and after single-line
   reassignment; "Recent merges" list in meeting details. Bun tests.
9. **Docs**: `docs/DATABASE_SCHEMA.md` (new), `docs/DEVELOPMENT_MAP.md`,
   `ARCHITECTURE.md`, `docs/LOCAL_MULTI_SPEAKER.md` where it describes merges.

## Execution notes

- Tasks 1–5 are one serial chain (agent A): once the migration turns
  `person_speakers` into a view, every unmoved writer fails, so the full
  `cargo test -p meetily --lib` gate is only expected green at the end of
  task 5. In between, run filters (`voices`, `manager`, `person`, ...). Never
  "fix" red tests by reverting the migration or making the view writable.
- Many test pools hand-write `CREATE TABLE person_speakers` (person.rs,
  transcript.rs:321, action_item.rs:549). Prefer switching them to the real
  migrator (`sqlx::migrate!("./migrations").run(&pool)`, as
  `diarization/source_tracks.rs:566` does) so they exercise the view.
- Undo handles: extend `SpeakerRenameOutcome` (keep existing fields) with
  optional `merged_voice_id` (for "Merge into …") and `transcript_id` + `slot`
  (for line reassignment), so the Undo toast needs no extra lookup.
- Merge, undo and reassign recompute **only the affected lines** (lines whose
  slots resolve through a changed voice). Legacy rows may have orders the new
  rule would rewrite (`Speaker 3 + You`, more than 3 parts); untouched lines
  must stay byte-identical. Only save, rerun, retranscription and
  `relabel_person` recompute wider.
- `next_available_speaker_label` must include merged-away voices' labels
  (UNIQUE covers them).
- `transcripts.json` mirroring: copy the pattern in the existing speaker IPC
  at `diarization/mod.rs` ~729/758.
- 0.2.6 checksum test: reuse the fixture in `database/manager.rs`' existing
  repair tests.
- Changes stay uncommitted; the coordinator reviews diffs between tasks.
- Out of scope: contact-merge undo, rename undo, splitting voices, phase 3.
