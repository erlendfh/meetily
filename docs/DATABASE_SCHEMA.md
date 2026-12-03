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
    meetings ||--o{ person_speakers : "meeting_id, CASCADE"
    people ||--o{ person_speakers : "person_id, CASCADE"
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
    person_speakers {
        TEXT person_id PK,FK
        TEXT meeting_id PK,FK
        TEXT speaker_label PK "UNIQUE with meeting_id"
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
| `speaker` | TEXT | Display label: `You`, `Guest`, `Speaker N`, a person's name, or an overlap label joined by `" + "` (e.g. `You + Speaker 2`, at most three parts). Not identity — see `person_speakers`. |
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
explicit through `person_speakers`; never infer a person from `Speaker N`, `You`,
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

### `person_speakers`

Links a person to the label they carry in one meeting.

| Column | Type | Notes |
| --- | --- | --- |
| `person_id` | TEXT NOT NULL → `people` CASCADE | |
| `meeting_id` | TEXT NOT NULL → `meetings` CASCADE | |
| `speaker_label` | TEXT NOT NULL | A single label component (never an overlap label). |

Keys: PK `(person_id, meeting_id, speaker_label)`; `UNIQUE (meeting_id, speaker_label)`
— a label means one person within a meeting. Indexes on `person_id`, `meeting_id`.

Speaker edits (`rename_meeting_speaker`, `reassign_transcript_speaker_component`,
merges) change `transcripts.speaker` components and reconcile these links in one
transaction; they record no history (see issue #4 for undo). Retranscription
(`audio/retranscription.rs`) deletes and re-inserts the meeting's transcript rows
but leaves its `person_speakers` links in place, so a meeting can hold links for
labels that no line carries any more. ARCHITECTURE.md's people section describes
retranscription as also deleting these links; the code does not.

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

## Keeping this page current

Regenerate the column lists by applying the migrations to a scratch database:

```sh
db="$(mktemp -d)/schema.db"
for f in frontend/src-tauri/migrations/*.sql; do sqlite3 "$db" < "$f"; done
sqlite3 "$db" .schema
```

Update the affected table section (and its owning repository) in the same change
as the migration.
