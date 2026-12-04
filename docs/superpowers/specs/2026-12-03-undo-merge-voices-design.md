# Undo merge voices: meeting voices as rows — design

Status: implemented (phases 1–2), 2026-12-04; phase 3 pending. Tracks erlendfh/meetily#4. It replaces the
merge-history-table design in that issue: merges become reversible pointers
on voice rows instead of before/after records.

## Problem

"Merge into …" (post-call `mergeSpeakers` in
`frontend/src/app/meeting-details/page-content.tsx` → IPC
`rename_meeting_speaker` → `PeopleRepository::rename_meeting_speaker`) rewrites
the label component on every transcript row and then reconciles
`person_speakers`. The only record of which lines used to say the source label
is the label itself, and the merge overwrites it. Single-line reassignment
(`reassign_transcript_speaker`) has the same problem. Since in-room voices on
the microphone now get their own labels (`docs/LOCAL_MULTI_SPEAKER.md`), wrong
merges are more likely and the only recovery is to re-run Identify Speakers.

The root cause is that a speaker is not a row. `person_speakers` already lists
the meeting's labels (`UNIQUE (meeting_id, speaker_label)`), but transcripts
refer to speakers by string and the merge destroys the original string.

## Decisions

1. **Voices are rows.** `person_speakers` becomes `meeting_voices`: one row per
   voice per meeting, with or without a linked person.
2. **Lines refer to voices by id.** A new `transcript_voices` table stores, for
   each line and voice slot, the voice the diarizer detected and an optional
   manual reassignment. Overlap lines (`You + Speaker 3`) have one row per
   voice, at most 3, in display order.
3. **Two kinds of merge, both pointers:**
   - whole-meeting merge: `meeting_voices.merged_into_id` on the source voice;
   - single-line reassignment: `transcript_voices.assigned_voice_id`.
   Undo clears the pointer. Nothing is rewritten, so nothing has to be
   recovered.
4. **`transcripts.speaker` stays as a cache** of the resolved display label,
   written in the same transaction as every change it depends on. Readers that
   use it today (summaries, search, export, `transcripts.json`, the frontend)
   keep working unchanged.
5. **Migration route A: replace the table and leave a read-only view.** Move the rows
   to `meeting_voices`, add the new columns, and create a `person_speakers`
   view for readers that move later. Views are read-only in SQLite, so **every
   writer moves in phase 1**. This is cheap: of the 11 production writers, 9
   are in `database/repositories/person.rs`; the others are
   `meeting.rs:599` (meeting delete) and `diarization/mod.rs:1377` (rerun
   contact links). Route B (rebuild in place) would have to move all readers at
   once, as well as the `manager.rs` startup repair check.
6. **No reliance on `ON DELETE CASCADE`.** The app does not enforce foreign
   keys reliably (see `docs/DATABASE_SCHEMA.md`). Every path that deletes
   transcripts, voices, people or meetings deletes the dependent rows
   explicitly.

## Data model

```sql
-- meeting_voices: replaces person_speakers
id              TEXT PRIMARY KEY,        -- new; uuid
meeting_id      TEXT NOT NULL,
label           TEXT NOT NULL,           -- renamed from speaker_label
source_type     TEXT,                    -- 'mic' | 'system' | NULL (unknown/both)
person_id       TEXT,                    -- now nullable; NULL = unnamed voice
merged_into_id  TEXT,                    -- self-reference, same meeting
merged_at       TEXT,
merge_kind      TEXT,                    -- 'voice' (user merge) | 'contact'
created_at      TEXT NOT NULL,
UNIQUE (meeting_id, label)

-- transcript_voices: new
transcript_id     TEXT NOT NULL,
slot              INTEGER NOT NULL,      -- 0 = primary voice; display order
detected_voice_id TEXT NOT NULL,         -- what diarization (or backfill) said
assigned_voice_id TEXT,                  -- single-line reassignment
PRIMARY KEY (transcript_id, slot)
```

Indexes: `meeting_voices(meeting_id)`, `meeting_voices(person_id)`,
`transcript_voices(detected_voice_id)`, `transcript_voices(assigned_voice_id)`.

### What `label` means

- For a voice with no person: the generated or user-typed name shown for it
  (`You`, `Speaker 3`, `Guest 2`, `Unknown`, or a typed name not yet saved as a
  contact).
- For a person-linked voice: the person's current display name.
  `relabel_person` keeps updating it on rename, as it updates
  `person_speakers.speaker_label` today. This keeps the meaning that every
  current reader relies on: they match the label against transcript label
  components (`voice_profiles.rs:421/437`), `action_items.owner_label`
  (`action_item.rs:143`) or a meeting's people (`group.rs:372`). On unlink,
  "Remove name" gives the voice a generated label.
- `UNIQUE (meeting_id, label)` stays. Generated labels come from
  `next_available_speaker_label`, which must consider `meeting_voices.label`
  as well as transcript labels.

## Resolution

For one `transcript_voices` row:

```
voice     = assigned_voice_id ?? detected_voice_id
effective = follow voice.merged_into_id until NULL      -- chain, same meeting
name      = effective.label    -- equals people.display_name when linked
```

A line's cached `transcripts.speaker` is built from its slots in `slot` order:
resolve each, drop duplicates (keep the first), keep `You` first if it is
present, take at most 3, and join with ` + `. A line with no
`transcript_voices` rows keeps its existing `speaker` value (NULL or a legacy
label).

Merges and reassignments must not create cycles. A merge target is first
resolved to its effective voice, and the merge is rejected if that is the
source itself.

## Operations

All operations run in one transaction and end by recomputing the cache for the
affected lines, then re-mirroring `transcripts.json` as they do today.

| Operation | Writes | Undo |
|-----------|--------|------|
| Merge voice A into B (whole meeting) | `A.merged_into_id = effective(B)`, `merged_at = now`, `merge_kind = 'voice'` | Set `A.merged_into_id = NULL`. Allowed only if A still exists and `merged_into_id` still points where the merge set it. Voices merged into A later stay merged into A. |
| Reassign one line's slot to voice B | `assigned_voice_id = B`. Typing a name not yet in the meeting creates a voice row first. | Set `assigned_voice_id = NULL`. |
| Rename a voice (no person) | `label` (must stay unique in the meeting) | Not in scope. |
| Link to a person / name a voice | `person_id`; `ensure_label_identity` finds or creates the person as today | Unlink: `person_id = NULL`. |
| Remove name (today `delete_person`'s per-meeting unlink) | `person_id = NULL`; `label = next_available_speaker_label` if the old label was the person's name | Not in scope. |
| Rename a person (`relabel_person`) | `people.display_name` and the `label` of every voice linked to the person (a clash with another voice's label in a meeting merges that voice into the linked one, as today's rename merges labels). Recompute the cache in those meetings; `action_items.owner_label` as today | No change. |
| Merge two contacts (`merge_people`) | Repoint `meeting_voices.person_id`. If both people have voices in one meeting, merge one voice into the other with `merged_into_id` and `merge_kind = 'contact'` | Out of scope (contacts merge also merges voice profiles). "Recent merges" lists only `merge_kind = 'voice'`, so the dialog cannot partly undo a contact merge. |
| Delete a person | Unlink their voices (`person_id = NULL`, generated label), then delete the person | No change. |
| Delete a meeting | Delete `transcript_voices` for its transcripts, then `meeting_voices`, then the rest as today | No change. |

The frontend gets an `undo_voice_merge(meeting_id, voice_id)` command and an
`undo_transcript_reassignment(transcript_id, slot)` command. "Recent merges"
is a query: voices in the meeting with `merge_kind = 'voice'`, ordered by
`merged_at DESC`. No history table is needed.

Names stay the only cross-meeting identity: the voiceprint matcher and
`active_person_links` link by `person_id`, never by the model's speaker number.

## Every speaker writer goes through the voice tables

A line with no `transcript_voices` rows keeps its old `speaker` value, so a
writer that skips the voice tables would make merge and undo silently do
nothing for its lines. A writer that updates `transcripts.speaker` directly
would be overwritten the next time the cache is recomputed. Phase 1 moves all
of these (production code, from a grep of `INSERT INTO transcripts` and
`UPDATE transcripts` in `frontend/src-tauri/src`):

| Path | Today | Phase 1 |
|------|-------|---------|
| `transcript.rs:65` save (live save, recovery via `recording_saver`) | inserts `speaker` | create or reuse voices for the label parts; insert `transcript_voices` |
| `retranscription.rs:694/702` | deletes, re-inserts with `speaker` | delete `transcript_voices` first; re-inserts as for save |
| `audio/import.rs:744` | inserts without `speaker` | no change; a later diarization creates voices |
| `diarization/mod.rs:1467` `persist_speaker_labels` | updates `speaker` per row | rebuild voices and `transcript_voices` (rerun rules below) |
| `person.rs:762` `merge_people` | relabels rows | voice merge with `merge_kind = 'contact'` |
| `person.rs:837` `delete_person` | relabels rows | voice gets a generated label |
| `person.rs:911` `rename_meeting_speaker` | rewrites components | voice merge (or voice rename if the target is new) |
| `person.rs:980` `reassign_transcript_speaker_component` | rewrites one row | `assigned_voice_id` |
| `person.rs:1355` `relabel_person` | relabels rows | voice label update |
| `meeting.rs:632` meeting delete | deletes transcripts | delete `transcript_voices` and `meeting_voices` first |

`meeting.rs:216` updates only `timestamp`. Test-only inserts in `person.rs`,
`meeting.rs`, `diarization/mod.rs` and `source_tracks.rs` fixtures need
matching voice rows where the test exercises merges.

## Diarization rerun and retranscription

Both regenerate the meeting's lines and voices, so pointers into the old voices
cannot all survive. Rules:

- **Rerun (`diarize_meeting`)** builds a new set of detected voices from the
  clusters. Before it replaces the old ones, it collects the names it has to
  keep, as it does today: each effective voice that is person-linked or has a
  user-typed label is passed to `match_manual_names` as a manual name, together
  with its lines' time ranges and track. After labelling, the old
  `transcript_voices` and `meeting_voices` rows are deleted, and new voices are
  inserted for the new labels, linked to the same people.
- Merges between generated voices (`Speaker 2` into `Speaker 4`) are dropped:
  their numbers no longer mean the same thing. Undo for them is gone after a
  rerun. The UI hides it. Carrying such merges over when the old and new
  clusters map cleanly is deferred to erlendfh/meetily#5.
- **Retranscription** (`audio/retranscription.rs`) deletes and re-inserts the
  meeting's transcript rows. It must also delete their `transcript_voices` rows.
  The track-aware name overlay (`ManualNameRange` / `apply_manual_names`) reads
  the effective names before the delete, so the named-voice rule above holds for
  it too. Voices that end up with no lines are deleted unless they are
  person-linked.

`source_type` on transcripts stays capture provenance and is never written by
these paths. `meeting_voices.source_type` is set from the track of the cluster
that produced the voice, and NULL when the voice is heard on both tracks or the
track is unknown.

## Live meetings

Live merges and renames are stored in localStorage
(`meetily-speaker-edits:<id>`, `{aliases, turns}` in
`frontend/src/lib/live-speaker-edits.ts`) and baked into labels when the meeting
is saved.

The two kinds of edit map directly onto the voice model. `aliases` records
whole-meeting renames and merges (`from` → `to`, already flattened so there are
no chains), and `turns` records single-line reassignments by sequence number.
The native labels on the lines are never changed during the call.

**Live merges are replayed when the meeting is saved, so they can be undone
after the call** like any other merge:

- The save (`transcript.rs` save, and the recovery save through
  `recording_saver` / `useTranscriptRecovery`) receives the native label for
  each line, plus the meeting's `aliases` and `turns`. It no longer receives
  labels with the edits baked in.
- The save creates voices for the native labels and `transcript_voices` with
  those as `detected_voice_id`. It then replays the aliases. If `to` names
  another voice in the meeting, the alias becomes a merge
  (`merged_into_id`, `merge_kind = 'voice'`, `merged_at` = save time). If it
  doesn't, the alias renames the `from` voice, and a name that is a person is
  linked by `ensure_label_identity`. Each `turns` entry becomes
  `assigned_voice_id` on that line's slots (and creates the voice if needed).
- Then the cache is computed. It must equal what `editedSpeaker` showed
  during the call, and a test checks that.
- Undo during the call still removes the alias from localStorage. After the
  save, the alias list is cleared, and the meeting's "Recent merges" list
  offers the undo instead.
- Older saves and meetings saved before this change have only baked labels,
  and get voices by the backfill rule.

This changes the save interface, so it ships in phase 2, together with the
Undo UI. Until then, phase 1 saves voices from the baked labels.

## Migration and backfill

A single new migration, `20261204000000_meeting_voices.sql`, pinned to LF in
`.gitattributes` like the other migrations:

1. Create `meeting_voices` with the schema above, copy every `person_speakers`
   row into it (new uuid `id`, same `person_id`, `label = speaker_label`), then
   drop `person_speakers` and its two indexes. SQLite cannot drop NOT NULL or
   add a primary key with `ALTER TABLE`, so this is the usual
   create-copy-drop.
2. For each meeting, insert a voice for every distinct label component in
   `transcripts.speaker` (split on ` + `) that does not have one.
3. For each transcript with a speaker, insert one `transcript_voices` row per
   component (slot = position, `detected_voice_id` = that voice). This is the
   only point where a guessed "detected" voice is written; it equals the label
   at migration time. Undo can only go back to there.
4. `meeting_voices.source_type`: `mic` if every line containing the voice has
   `source_type = 'mic'`, `system` if every one is `system`, otherwise NULL.
5. Registered names with no lines keep their row with no `transcript_voices`;
   the roster and undo list skip voices with no lines.
6. `CREATE VIEW person_speakers AS SELECT person_id, meeting_id, label AS
   speaker_label FROM meeting_voices WHERE person_id IS NOT NULL AND
   merged_into_id IS NULL`. Merged-away voices are hidden: their lines show
   the target's name, so a reader matching on the label would find no lines
   (`voice_profiles.rs:537` would collect no audio), and `group.rs:372` would
   still list the merged-away person as a participant.

The startup repair in `database/manager.rs` (`repair_people_migration_checksum`)
is left as is. It runs only when sqlx reports a checksum mismatch for
`20260811000000_add_people.sql`, accepts only the two known checksums of that
file, checks that `people` and `person_speakers` still have their original
schema, and rewrites the stored checksum to the LF one. sqlx checks applied
checksums before it applies new migrations, so a 0.2.6 database (CRLF checksum)
is repaired while `person_speakers` is still a table, and then migrates to head.
After that its stored checksum is LF, so the repair never runs against a
database where `person_speakers` is a view. A test must show this with a
0.2.6-shaped fixture: links intact at head, and a second startup does not run
the repair.

## Phases

1. **Tables and writers.** Migration and backfill; cache computation; all
   writers in the table above moved to `meeting_voices` / `transcript_voices`;
   merge, undo and reassign commands; rerun and retranscription rules;
   explicit deletes. Readers still read the view or `transcripts.speaker`.
2. **Readers and UI.** Move readers to `meeting_voices`: `action_item.rs:143`,
   `group.rs:372`, `voice_profiles.rs:421/437/537`, `diarization/mod.rs:1302`.
   Add the Undo toast and the "Recent merges" list. Replay live
   aliases and turns at save (see Live meetings).
3. **Drop the view** once nothing reads `person_speakers`.

Each phase is releasable on its own.

## Tests required

Native (`database/repositories/person.rs` and diarization tests):

- Merge then undo restores the exact `transcripts.speaker` values, including
  overlap labels (`You + Speaker 3`), and the person links.
- Chained merges (A→B, then B→C): undoing B→C leaves A merged into B; undoing
  A→B afterwards is independent.
- Cycles are rejected; a merge into a voice that is itself merged resolves to
  the effective voice.
- Reassignment and its undo touch only the one line and slot.
- Cache rules: dedup after a merge (`Alice + Alice` → `Alice`), `You` first,
  at most 3 parts, recomputed after a person rename in every linked meeting.
- Transcript text, timestamps, row ids and `source_type` are byte-identical
  before and after merge, undo, reassignment and their rollbacks.
- A failure part way through leaves every row unchanged (transaction).
- Rerun keeps person-linked and user-typed names, drops generated merges, and
  leaves no `transcript_voices` rows pointing at deleted voices.
- Retranscription leaves no orphan `transcript_voices` rows.
- Coverage: after save, recovery save, retranscription, rerun, rename, reassign,
  relabel, contact merge and person delete, every transcript row with a
  non-NULL `speaker` has `transcript_voices` rows whose resolved label equals
  `speaker`.
- Person rename updates linked voice labels, and the `person_speakers` view
  then returns the new name; merged-away voices do not appear in the view.
- Meeting delete and person delete leave no orphans with
  `PRAGMA foreign_keys = OFF`.
- Migration: backfill from a fixture database with overlap labels, named voices
  with no lines, and labels heard on both tracks; the 0.2.6 CRLF-checksum
  database repairs and migrates to head.

Frontend (separate Bun invocations, as the map requires for mock-heavy groups):
the Undo toast, the "Recent merges" list, live in-call undo, and that a saved
live meeting's cache equals what `editedSpeaker` showed during the call
(rename, merge, merge into a renamed voice, and a turn reassignment).

Native: a save with aliases and turns produces undoable merges and
reassignments; a recovery save produces the same result.

## Affected files

- `frontend/src-tauri/migrations/20261204000000_meeting_voices.sql` (new),
  `.gitattributes`
- `frontend/src-tauri/src/database/repositories/person.rs` (writers 755, 770,
  830, 917, 992, 1018, 1287, 1334, 1344; `next_available_speaker_label`)
- `frontend/src-tauri/src/database/repositories/meeting.rs` (delete, 599)
- `frontend/src-tauri/src/database/repositories/transcript.rs` (save writes
  `transcript_voices`)
- `frontend/src-tauri/src/database/repositories/action_item.rs`, `group.rs`
  (phase 2 readers; `action_item.rs:557` test pool)
- `frontend/src-tauri/src/database/manager.rs` (test only)
- `frontend/src-tauri/src/diarization/mod.rs` (rerun 1302, 1377; IPC 729, 758)
- `frontend/src-tauri/src/diarization/voice_profiles.rs` (phase 2 readers)
- `frontend/src-tauri/src/audio/retranscription.rs`, `audio/import.rs` (check
  only), `audio/recording_saver.rs` (via the transcript save)
- `frontend/src-tauri/src/lib.rs` (register new commands)
- `frontend/src/app/meeting-details/page-content.tsx`,
  `frontend/src/contexts/TranscriptContext.tsx`,
  `frontend/src/lib/live-speaker-edits.ts`,
  `frontend/src/hooks/useTranscriptRecovery.ts` (phase 2: send native labels,
  aliases and turns at save)
- `docs/DATABASE_SCHEMA.md`, `docs/DEVELOPMENT_MAP.md`, `ARCHITECTURE.md`

## Out of scope

- Undo for contact merges (`MergeContactsDialog`), which also merge voice
  profiles.
- Undo for renames and name removal.
- Splitting one voice into two (the opposite of a wrong cluster). Reassignment
  per line is the workaround.

## Decisions on earlier open questions (2026-12-03)

1. **Live merges:** they are replayed as voice merges when the meeting is
   saved, so they can be undone after the call (see Live meetings). This ships
   in phase 2.
2. **Generated merges on rerun:** dropped for now. Carrying them over is
   deferred to erlendfh/meetily#5.
3. **`transcripts.speaker`:** kept for good as a cache. Readers that only
   display labels keep reading it. The coverage test keeps it consistent with
   the voice tables.

## Implementation notes (2026-12-04)

Phases 1 and 2 are implemented on `spec/undo-merge-voices`. Where the code
differs from the sections above, the code is authoritative. The tables, the
resolution rule and the no-cascade rule are documented in
[DATABASE_SCHEMA.md](../../DATABASE_SCHEMA.md).

1. **Legacy order.** Merge or undo on a line saved in the old order (for
   example `Speaker 3 + You`) recomputes that line with the cache rule, so it
   becomes `You + Speaker 3`. Lines the operation does not touch stay
   byte-identical.
2. **Rerun keeps linked voices.** `persist_speaker_labels` deletes the slots,
   but keeps person-linked, unmerged voice rows, so carried-forward names land
   on the same row instead of a deleted and reinserted one. Unlinked voices and
   merged-away voices are deleted.
3. **`relabel_person` clash.** Because of `UNIQUE (meeting_id, label)`, when the
   new name is already another voice's label in a meeting, the renamed
   person's voice is merged into the voice holding the name
   (`merge_kind = 'contact'`), and that voice gets the person link.
4. **Last line reassigned.** Moving a person's last line to someone else keeps
   the linked voice, so the move can be undone. Phase 2 readers
   (`live_person_voices_cte`) ignore voices with no lines; the `person_speakers`
   view still lists them.
5. **`transcripts.json`.** `rename_meeting_speaker` and
   `reassign_transcript_speaker` now re-mirror `transcripts.json` like the new
   undo commands (they did not before).
6. **Live replay.** `replay_speaker_edits` runs after `finish_rebuild`, which
   would otherwise drop the merges it creates. An edit that fails with a
   `Protocol` error is skipped with a warning rather than failing the save. A
   turn that clears a line, or whose label has a different number of voices
   than the line, rewrites the line's slots and has no undo. Aliases arrive
   flattened, so a merge followed by a rename of the target replays as a rename
   of the first voice and a merge of the second into it; undo then splits the
   other voice.
7. **Undo precondition.** `undo_voice_merge` checks that the voice is a
   `voice`-kind merge in that meeting and that its target still exists, not
   that the pointer is unchanged since the merge.
8. **Phase 3.** The `PeopleRepository` readers in `person.rs` (`global_search`,
   `list_people`, `get_profile`, `load_person_context`, `person_groups`) still
   read the `person_speakers` view. They must move to `meeting_voices` before
   the view is dropped.
9. **Typed names and hidden voices.** When the name typed in a rename or a
   single-line reassignment belongs to a merged-away voice, that hidden voice is
   relabelled to the next free `Speaker N` first (it stays merged and
   undoable), then the edit proceeds as a plain rename or a new voice, instead
   of routing to the voice's effective target.
10. **Reassignment moves every slot.** Moving a speaker off a line reassigns
    every slot of the line that resolves to that speaker; the outcome reports
    the first slot, and `undo_transcript_reassignment` clears every slot with
    the same `assigned_voice_id` on that line.
11. **Label cap.** `compose_label` caps at three parts only for lines of at most
    three slots (the cap is then implicit); a legacy line with more slots keeps
    every distinct part. `relabel_person` recomputes only lines through the
    voices it renamed or merged. `live_person_voices_cte(LiveScope)` seeds from
    one meeting, one person's meetings or one group's meetings.
12. **Rerun and contact merges.** `persist_speaker_labels` keeps only effective
    person-linked voices, so a contact merged into an unnamed speaker is
    dropped from that meeting by a rerun.
13. **No in-call undo existed.** The spec assumed that undo during the call
    removes an alias from localStorage, but no in-call undo UI existed before
    this change. `undoSpeakerAlias` in `live-speaker-edits.ts` keeps the
    operation log and the aliases consistent and is tested, but nothing in the
    UI calls it yet. The "live in-call undo" frontend test therefore covers that
    helper only.
