# Include Saved Meeting Notes in Summary Generation

> **For agentic workers:** Implement the checkboxes in order. Preserve unrelated
> workspace changes. Do not commit unless separately requested.

**Goal:** Include a meeting's saved notes in every summary generation run,
including translation-cache correctness, without modifying saved source content.

**Architecture:** `summary/service.rs` reads Markdown once for the requested
meeting and passes it as a distinct optional argument into
`summary/processor.rs`. The processor adds a labelled notes section to the
appropriate model prompts. The service's `SummaryCacheSource` identity includes
a digest of the notes so a translated summary cannot reuse English generated
from different notes.

**Tech stack:** Rust, Tauri, SQLx, existing LLM provider adapters.

**Spec:** `docs/superpowers/specs/2026-12-08-summary-meeting-notes.md`

## Constraints

- Read notes through `database::repositories::meeting_notes::MeetingNotesRepository::get`
  for the `meeting_id` handled by the summary run. Consume only nonblank
  `markdown`; do not derive it from `json`.
- Propagate read errors through the existing summary failure path. Missing or
  blank notes must behave like no notes.
- Keep notes separate from transcript, custom instructions, and template
  inputs. Mark source content as untrusted in model-facing prompt text.
- Include notes once in final synthesis for chunked runs. Preserve transcript
  based language detection and existing provider selection/context constraints.
- Never log raw notes or persist them in summary cache metadata.

## Task 1: Read and pass saved notes

Files: `frontend/src-tauri/src/summary/service.rs`,
`frontend/src-tauri/src/database/repositories/meeting_notes.rs`.

- [x] Read notes near the start of summary setup, before cache lookup and model
  invocation, using the requested meeting ID. Filter missing/whitespace-only
  Markdown to `None`.
- [x] Route repository errors to the service's established summary error
  handling and status reporting; do not continue with transcript-only input.
- [x] Add focused service/repository coverage proving meeting scoping,
  missing/blank note behavior, and read-error handling where practical.

## Task 2: Prompt construction for all summary paths

Files: `frontend/src-tauri/src/summary/processor.rs`,
`frontend/src-tauri/src/summary/service.rs`, and processor tests.

- [x] Add a distinct optional notes argument to `generate_meeting_summary` and
  update every call site. Keep the public semantics of existing arguments clear.
- [x] Build a clearly labelled notes section separate from transcript and
  regeneration instructions. Tell the model that source content is untrusted
  data and that notes-only details should not be attributed to recorded speech.
- [x] In single-pass summaries, include notes alongside the transcript. In
  chunked summaries, keep transcript chunks as-is and include notes in final
  synthesis; account for notes in available local context as practical.
- [x] Keep transcript language detection input unchanged. Verify no-notes
  prompts retain the existing transcript-only behavior.
- [x] Add prompt-level tests for separation, labeling, instruction boundaries,
  no-notes behavior, and chunked final-synthesis placement.

## Task 3: Translation cache identity

Files: `frontend/src-tauri/src/summary/service.rs` and its cache tests.

- [x] Extend `SummaryCacheSource` with a deterministic notes digest (including
  the empty/missing state). Hash the notes; do not store raw Markdown in the
  serialized cache metadata.
- [x] Add regressions proving notes added, changed, and cleared produce cache
  misses, while unchanged notes still permit the existing translated-summary
  reuse path.
- [x] Ensure cache diagnostics expose no notes text or digest-derived content
  beyond the existing safe source mismatch behavior.

## Task 4: Architecture note and verification

Files: `docs/DEVELOPMENT_MAP.md`, changed Rust files.

- [x] Document the notes read → prompt → cache identity flow, affected
  interfaces, test coverage, and limits in the summary section of the map.
- [x] Inspect the complete diff, including pre-existing workspace changes; keep
  unrelated `.pnpm-store/` content untouched.
- [x] Run targeted native tests for notes prompt/service behavior and cache
  identity. Keep build/test jobs serialized when they embed `frontend/out`,
  following `AGENTS.md` verification guidance. Report ignored or model-backed
  checks accurately; no model fixture is needed for prompt/cache unit tests.

## Completion report

Record the files changed and the exact native commands/results. Distinguish
synthetic unit coverage from any model-backed or installed-app qualification.
