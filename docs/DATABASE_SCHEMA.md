# Database schema: speakers and identity

This note covers the tables that decide who spoke on a transcript line, and the
migration rules that protect them. It is not a full schema reference; read the
files in `frontend/src-tauri/migrations/` for the rest. Design background and
deviations are in
[the undo-merge design](superpowers/specs/2026-12-03-undo-merge-voices-design.md).

## Tables

```text
people(id, display_name, normalized_name, notes, ...)        -- 20260811000000_add_people.sql
meeting_voices(id, meeting_id, label, source_type, person_id,
               merged_into_id, merged_at, merge_kind, created_at)
transcript_voices(transcript_id, slot, detected_voice_id, assigned_voice_id)
                                                              -- both: 20261204000000_meeting_voices.sql
person_speakers(person_id, meeting_id, speaker_label)         -- read-only view
transcripts(..., speaker, source_type)
```

- **`people`** is the cross-meeting identity (a contact). Names are the only
  identity that crosses meetings; a model's speaker number never is.
- **`meeting_voices`** has one row per voice per meeting, with or without a
  person. `UNIQUE (meeting_id, label)`.
  - `label` is the name shown for the voice: a generated or typed name for an
    unlinked voice, the person's current `display_name` for a linked one
    (`relabel_person` keeps it in step).
  - `person_id` is NULL for an unnamed voice.
  - `source_type` is the capture track the voice was detected on (`mic` or
    `system`), NULL when mixed or unknown. `refresh_source_types` recomputes it
    from the lines' `detected_voice_id`.
  - `merged_into_id` / `merged_at` / `merge_kind` make a merge a pointer.
    `merge_kind` is `voice` (a user merge, undoable) or `contact` (caused by a
    contact rename or merge, never listed or undone from the meeting).
- **`transcript_voices`** has one row per voice slot of a line, in display
  order (`slot` 0 first); every writer produces at most three, legacy lines
  may have more. `detected_voice_id` is what diarization
  (or the backfill) said. `assigned_voice_id` is a single-line manual
  reassignment, NULL when none.
- **`person_speakers`** is a view over `meeting_voices`, kept for readers that
  have not moved yet:

  ```sql
  SELECT person_id, meeting_id, label AS speaker_label
  FROM meeting_voices WHERE person_id IS NOT NULL AND merged_into_id IS NULL
  ```

  It is read-only, so no code may write to it. It still lists a linked voice
  that has no lines left (for example after its last line was reassigned); the
  voice readers in `voices.rs` (`live_person_voices_cte(scope)`) skip such
  voices, the view does not. The CTE seeds its recursion only from the lines of
  one meeting, of a person's meetings or of a group's meetings (`LiveScope`),
  never from every voice in the database. The only production readers left are in `person.rs` (see
  below); phase 3 of the design drops the view once they move.
- **`transcripts.speaker`** is a cache of the resolved display label, not the
  source of truth. It is rewritten in the same transaction as any change it
  depends on, and only for the lines that change. Summaries, search, export,
  `transcripts.json` and the frontend still read it. A line with no
  `transcript_voices` rows keeps whatever `speaker` it has (NULL or a legacy
  label); `ensure_line_voices` gives such lines voices before an edit touches
  them.
- **`transcripts.source_type`** (`mic`, `system` or NULL) is capture
  provenance, added by `20261203000000_add_transcript_source_type.sql`. It
  records which device produced the row and is never derived from, or changed
  by, a speaker edit, merge, undo or diarization. Do not confuse it with
  `meeting_voices.source_type`, which is a summary of the lines a voice was
  detected on. (The comment in `20251110000001_add_speaker_field.sql` calling
  `speaker` a `mic`/`system` value is historical; the column holds the label.)

## Resolution rule

Implemented in `database/repositories/voices.rs`.

```text
voice     = assigned_voice_id ?? detected_voice_id
effective = follow voice.merged_into_id until NULL     -- same meeting
name      = effective.label
```

A line's cached label is built from its slots in `slot` order: resolve each,
drop duplicates (keep the first), move `You` first, join with ` + `
(`compose_label`). A line with at most three slots cannot exceed three parts; a
legacy line with more than three slots keeps every distinct part, so editing
`A + B + C + D` never drops the edited name. Only lines that resolve through an edited voice,
or that were edited directly, are recomputed. A recomputed line follows the
rule even if it was saved in another order (`Speaker 3 + You` becomes
`You + Speaker 3`); lines nothing touched stay byte-identical.

One edit applies to every slot of a line that shows the selected speaker
(after merges, several slots can resolve to the same name). Reassigning moves all
of them, and `undo_reassignment` clears every slot of that line whose
`assigned_voice_id` equals the given slot's, so one user action is one undo.

A name typed by the user never means a merged-away voice. When the typed label
belongs to one, that hidden voice is first relabelled to the next free
`Speaker N` (`free_merged_away_label`); it stays merged and undoable, and the
edit then proceeds as a plain rename or a new voice. `relabel_person` recomputes
only the lines that resolve through the voices it renamed or merged.

A merge target is first resolved to its effective voice, and a merge that would
make a cycle is rejected. Undo clears only the source voice's pointer; voices
merged into it later stay merged into it.

## No cascade

Foreign keys are not relied on. Older migrations declare some with
`ON DELETE CASCADE`, but the app cannot guarantee enforcement on every
database (connections opened before `foreign_keys` was enabled, legacy imports),
and the new voice tables declare none. Every path that deletes transcripts,
voices, people or meetings deletes the dependent rows itself, in order:

- meeting delete: `transcript_voices`, then `meeting_voices`, then the rest
  (`delete_meeting_voices`);
- retranscription and diarization rerun: `transcript_voices` of the meeting
  first (`delete_line_voices`), then the lines or voices;
- person delete: linked voices are unlinked and given a generated label, then
  the person row goes;
- voices no line and no person uses are removed by `prune_unused_voices`,
  which keeps the target of any merge a kept voice points at.

Tests build the schema with `foreign_keys` off to prove this
(`meeting_and_person_deletes_leave_no_orphans_without_foreign_keys`).

## Migration notes

- **Backfill.** `20261204000000_meeting_voices.sql` copies `person_speakers`
  rows into `meeting_voices`, splits every `transcripts.speaker` on ` + ` into
  slots, creates a voice for each distinct label per meeting, sets
  `detected_voice_id` to the voice with that label, and derives
  `meeting_voices.source_type` from the lines. "Detected" is a guess at
  migration time: undo can only return to the labels that existed then.
- **LF pinning.** SQLx checksums the raw SQL, so line endings matter. Released
  migrations are not normalized retroactively. `.gitattributes` pins each
  migration from `20260811000000_add_people.sql` onward to `text eol=lf`; every
  new migration needs its entry before release (the voices migration has one).
- **0.2.6 `add_people` checksum repair.** Windows 0.2.5 and 0.2.6 embedded LF
  and CRLF variants of `20260811000000_add_people.sql`. When SQLx reports a
  version mismatch for that migration, `repair_people_migration_checksum` in
  `database/manager.rs` accepts only the two known checksums, requires `people`
  and `person_speakers` to still have their original table and index
  definitions (plus the later `people` workspace columns), and rewrites the
  stored checksum to the LF one. It must not be generalized to other
  mismatches. SQLx checks applied checksums before applying new migrations, so
  a CRLF database is repaired while `person_speakers` is still a table, then
  migrates to head; afterwards its checksum is LF and the repair, which would
  refuse a view, never runs again. Covered by
  `crlf_checksum_database_repairs_and_migrates_to_head_with_links_intact`,
  `voices_migration_backfills_voices_slots_and_tracks` and
  `view_hides_merged_away_voices` in `manager.rs`.

## Remaining readers of the view

`PeopleRepository` in `database/repositories/person.rs` still reads
`person_speakers` in `global_search`, `list_people`, `get_profile`,
`load_person_context` and `person_groups`. Move them to `meeting_voices` (and
decide whether a voice with no lines counts) before dropping the view.
