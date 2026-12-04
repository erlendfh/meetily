# Database schema

Orientation reference for the local SQLite database. The migrations in
`frontend/src-tauri/migrations/` are the source of truth; this page describes the
schema they produce, who owns each table, and the invariants that are not visible
in the DDL. Regenerate the column lists when adding a migration (see the end).

The database is `meeting_minutes.sqlite` in the app data directory (location per
platform: [ARCHITECTURE.md](../ARCHITECTURE.md), "Database, templates, models").
`database/manager.rs` opens it and runs migrations at startup; repositories live in
`frontend/src-tauri/src/database/repositories/`.

## Relationships

```mermaid
erDiagram
    groups |o..o{ meetings : "group_id (no FK)"
    meetings ||--o{ transcripts : "meeting_id, CASCADE"
    meetings ||--o{ meeting_voices : "meeting_id (no FK)"
    people |o..o{ meeting_voices : "person_id (no FK)"
    meeting_voices |o..o{ meeting_voices : "merged_into_id (no FK)"
    transcripts ||..o{ transcript_voices : "transcript_id (no FK)"
    meeting_voices ||..o{ transcript_voices : "detected/assigned_voice_id (no FK)"
    meetings ||--o{ action_items : "meeting_id, CASCADE"
    people |o--o{ action_items : "person_id, SET NULL"
    transcripts |o..o{ action_items : "transcript_id (no FK)"
    meetings ||--o| summary_processes : "meeting_id PK"
    meetings ||--o| transcript_chunks : "meeting_id PK"
    meetings ||--o| meeting_notes : "meeting_id PK"
    meetings ||--o| meeting_whisper_vocabulary : "meeting_id PK"

    meetings {
        TEXT id PK
        TEXT title
        TEXT created_at
        TEXT folder_path
        INTEGER title_is_manual
        TEXT group_id
        TEXT action_items_source
    }
    transcripts {
        TEXT id PK
        TEXT meeting_id FK
        TEXT transcript
        TEXT timestamp
        REAL audio_start_time
        REAL audio_end_time
        REAL duration
        TEXT speaker "display label, not identity"
        TEXT source_type "mic | system | NULL"
    }
    people {
        TEXT id PK
        TEXT display_name
        TEXT normalized_name UK
        INTEGER is_manual
        TEXT email
        TEXT company
        TEXT role
        TEXT phone
        TEXT notes
    }
    meeting_voices {
        TEXT id PK
        TEXT meeting_id
        TEXT label "UNIQUE with meeting_id"
        TEXT source_type "mic | system | NULL"
        TEXT person_id "NULL = unnamed voice"
        TEXT merged_into_id
        TEXT merged_at
        TEXT merge_kind "voice | contact"
    }
    transcript_voices {
        TEXT transcript_id PK
        INTEGER slot PK
        TEXT detected_voice_id
        TEXT assigned_voice_id
    }
    action_items {
        TEXT id PK
        TEXT meeting_id FK
        TEXT person_id FK
        TEXT owner_label
        TEXT text
        INTEGER done
        TEXT source "ai | user"
        TEXT transcript_id
        REAL audio_time
        INTEGER position
    }
    groups {
        TEXT id PK
        TEXT name
        TEXT normalized_name UK
        TEXT kind
        TEXT schedule "JSON"
    }
    summary_processes {
        TEXT meeting_id PK,FK
        TEXT status
        TEXT result
        INTEGER user_edited
    }
    transcript_chunks {
        TEXT meeting_id PK,FK
        TEXT transcript_text
        TEXT model_name
    }
    meeting_notes {
        TEXT meeting_id PK,FK
        TEXT notes_markdown
        TEXT notes_json
    }
    meeting_whisper_vocabulary {
        TEXT meeting_id PK,FK
        TEXT vocabulary
    }
```

Dotted lines are links by convention with no foreign-key constraint. The diagram
shows the columns that matter for relationships and identity; the full column
lists are in the sections below. `settings`, `transcript_settings` and
`licensing` are standalone configuration tables with no relationships.

Foreign keys are declared, but code does not rely on SQLite enforcing them:
legacy/portable databases may have had connections opened without
`foreign_keys` enabled. Meeting deletion and retranscription delete dependent rows
explicitly (`repositories/meeting.rs`, "Do not rely on SQLite FK enforcement").

## Meetings and transcripts

### `meetings` — `repositories/meeting.rs`

| Column | Type | Notes |
| --- | --- | --- |
| `id` | TEXT PK | |
| `title` | TEXT NOT NULL | |
| `created_at`, `updated_at` | TEXT NOT NULL | `created_at` is the recording start; repair re-anchors transcript timestamps from it. |
| `folder_path` | TEXT | Recording folder (`audio.mp4`, `mic.mp4`, `system.mp4`, `transcripts.json`). |
| `title_is_manual` | INTEGER NOT NULL DEFAULT 1, 0/1 | 0 = generated title that summaries may replace ([SUMMARY_GENERATED_TITLES.md](SUMMARY_GENERATED_TITLES.md)). |
| `group_id` | TEXT | References `groups.id` by convention; indexed, no FK. |
| `action_items_source` | TEXT | Fingerprint of the summary text action items were last extracted from. |

### `transcripts` — `repositories/transcript.rs` (save), `audio/retranscription.rs`, `audio/import.rs`, `diarization/mod.rs` (labels), `repositories/person.rs` (speaker edits)

One row per transcript line.

| Column | Type | Notes |
| --- | --- | --- |
| `id` | TEXT PK | Stable across speaker edits and diarization reruns; replaced by retranscription. |
| `meeting_id` | TEXT NOT NULL → `meetings` | |
| `transcript` | TEXT NOT NULL | Line text. Speaker features must never change it. |
| `timestamp` | TEXT NOT NULL | Wall-clock time of the line. |
| `audio_start_time`, `audio_end_time`, `duration` | REAL | Recording-relative **seconds**. |
| `speaker` | TEXT | Display label: `You`, `Guest`, `Speaker N`, a person's name, or an overlap label joined by `" + "` (e.g. `You + Speaker 2`, at most three parts). A cache of the resolved voices, not identity — see `meeting_voices` and `transcript_voices`. |
| `source_type` | TEXT | `'mic'`, `'system'`, or NULL (unknown). Capture provenance; never written by diarization. Contract and backfill rule: [LOCAL_MULTI_SPEAKER.md](LOCAL_MULTI_SPEAKER.md). |
| `summary`, `action_items`, `key_points` | TEXT | Columns from the initial schema; current summary and action-item data live in `summary_processes` and `action_items`. |

### `transcript_chunks` — `repositories/transcript_chunk.rs`

The full transcript text and model settings used for summarization, one row per
meeting: `meeting_id` PK → `meetings`, `meeting_name`, `transcript_text` NOT NULL,
`model` NOT NULL, `model_name` NOT NULL, `chunk_size`, `overlap`, `created_at`.

### `summary_processes` — `repositories/summary.rs`

One summary job/result per meeting: `meeting_id` PK → `meetings`, `status` NOT NULL,
`created_at`, `updated_at`, `error`, `result` (summary content), `start_time`,
`end_time`, `chunk_count`, `processing_time`, `metadata`, `result_backup`,
`result_backup_timestamp`, `user_edited` (0/1; set when the user edits generated
text so regeneration asks before replacing it).

### `meeting_notes` — `repositories/meeting_notes.rs`

User notes per meeting: `meeting_id` PK → `meetings`, `notes_markdown`,
`notes_json` (editor document), `created_at`, `updated_at`.

### `meeting_whisper_vocabulary` — `repositories/vocabulary.rs`

Per-meeting vocabulary terms: `meeting_id` PK → `meetings`, `vocabulary` NOT NULL,
`updated_at`. The global list is `transcript_settings.whisperVocabulary`. (The
table name predates model-neutral vocabulary IPC; see DEVELOPMENT_MAP §4.)

### `action_items` — `repositories/action_item.rs`

| Column | Type | Notes |
| --- | --- | --- |
| `id` | TEXT PK | |
| `meeting_id` | TEXT NOT NULL → `meetings` CASCADE | Items always belong to the meeting they came from; person/group/home views are projections. |
| `text` | TEXT NOT NULL, non-blank | |
| `owner_label` | TEXT | Owner as written (a speaker label or name). |
| `person_id` | TEXT → `people` ON DELETE SET NULL | Resolved owner, when known. Contact merges/renames rewrite `person_id` and `owner_label`. |
| `due_text` | TEXT | Free-text due date. |
| `done`, `done_at` | INTEGER 0/1, TEXT | |
| `source` | TEXT NOT NULL DEFAULT `'user'` | `'ai'` or `'user'`. |
| `edited` | INTEGER 0/1 | User edited an AI item. |
| `audio_time` | REAL | Recording-relative seconds. |
| `transcript_id` | TEXT | Source line; no FK (retranscription replaces transcript rows). |
| `position` | INTEGER NOT NULL | Order within the meeting. |
| `created_at`, `updated_at` | TEXT NOT NULL | |

Indexes: `(meeting_id, position)`, `(person_id)`, `(done, created_at)`.

### `groups` — `repositories/group.rs`

`id` PK, `name` NOT NULL non-blank, `normalized_name` NOT NULL UNIQUE, `created_at`,
`updated_at`, `color`, `kind` (what the group represents), `description`,
`schedule` (JSON: weekdays, time, cadence). Index on `name`.

## People and speaker identity — `repositories/person.rs`

Rules in [ARCHITECTURE.md](../ARCHITECTURE.md) (people section): identity is
explicit through `meeting_voices.person_id`; never infer a person from `Speaker N`, `You`,
`Guest`, capture placeholders, or overlap labels.

### `people`

| Column | Type | Notes |
| --- | --- | --- |
| `id` | TEXT PK | `person-<hex>`. |
| `display_name` | TEXT NOT NULL, non-blank | |
| `normalized_name` | TEXT NOT NULL UNIQUE | `lower(trim(name))`; exact normalized names auto-link across meetings. |
| `notes`, `email`, `company`, `role`, `phone` | TEXT | Contact details. |
| `is_manual` | INTEGER NOT NULL DEFAULT 0, 0/1 | 1 = curated by the user; survives losing its last speaker link. Generated (0) contacts are pruned when orphaned. |
| `created_at`, `updated_at` | TEXT NOT NULL | |

Index on `display_name`.

### Voices: `meeting_voices`, `transcript_voices` — `repositories/voices.rs`

Design background and deviations: [the undo-merge design](superpowers/specs/2026-12-03-undo-merge-voices-design.md).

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

### Resolution rule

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

### No cascade for voices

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

### Remaining readers of the view

`PeopleRepository` in `database/repositories/person.rs` still reads
`person_speakers` in `global_search`, `list_people`, `get_profile`,
`load_person_context` and `person_groups`. Move them to `meeting_voices` (and
decide whether a voice with no lines counts) before dropping the view.

Not in the database: voice profiles (named voiceprints) and the local user
voiceprint are files managed by `diarization/voice_profiles.rs` and
`diarization/voiceprint.rs`.

## Configuration — `repositories/setting.rs`

### `settings`

Summary/LLM configuration (single row by convention): `id` PK, `provider`, `model`,
`whisperModel` (all NOT NULL), `ollamaEndpoint`, `customOpenAIConfig`,
`claudeCliPath`, `summaryMaxTokens`, and provider API-key columns (`groqApiKey`,
`openaiApiKey`, `anthropicApiKey`, `ollamaApiKey`, `openRouterApiKey`,
`geminiApiKey`). Rebuilt once through a temporary `settings_new` table
(`20250920155811_add_openrouter_api_key.sql`).

### `transcript_settings`

Transcription configuration: `id` PK, `provider`, `model` (live; NOT NULL),
`postCallProvider`, `postCallModel` (post-call default — independent of live;
DEVELOPMENT_MAP §3), `whisperVocabulary` (global vocabulary), and provider
API-key columns (`whisperApiKey`, `deepgramApiKey`, `elevenLabsApiKey`,
`groqApiKey`, `openaiApiKey`). Also read by `audio/import.rs`,
`audio/retranscription.rs`, and `optional_models.rs`.

API keys in both tables are stored as plain columns in the local database file.

### `licensing`

Upstream license-activation table (`license_key` PK, `encrypted_key`,
`signature_hash`, activation/expiry/soft-expiry dates, `max_activation_time`,
`duration`, `generated_on`, `is_soft_expired`, `grace_period`). No repository in
this fork reads or writes it.

## Migration rules

From [ARCHITECTURE.md](../ARCHITECTURE.md):

- Migration files are immutable byte-for-byte once released: SQLx checksums the
  raw SQL, line endings included.
- Every new migration needs an explicit `text eol=lf` entry in `.gitattributes`
  before release. Historical migrations keep their platform checkout behavior.
- Startup repairs only the two known people-migration hashes from Windows 0.2.5/0.2.6.
- Test modules that create tables by hand must add new columns their queries
  touch; prefer `sqlx::migrate!("./migrations")` in tests where practical.

### Voice migration and the people checksum repair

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

## Keeping this page current

Regenerate the column lists by applying the migrations to a scratch database:

```sh
db="$(mktemp -d)/schema.db"
for f in frontend/src-tauri/migrations/*.sql; do sqlite3 "$db" < "$f"; done
sqlite3 "$db" .schema
```

Update the affected table section (and its owning repository) in the same change
as the migration.
