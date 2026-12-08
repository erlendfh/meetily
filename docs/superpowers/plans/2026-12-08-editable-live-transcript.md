# Editable Live Transcript Implementation Plan

> **For agentic workers:** Use superpowers:executing-plans to implement these tasks.

**Goal:** Correct completed live segments directly, preserving changes through Stop and recovery.

**Architecture:** A recording/sequence-scoped synchronous text correction overlay
feeds TranscriptContext and final-save/recovery inputs. Editable segment rows keep
their own focus/draft and pause automatic scrolling while focused.

**Tech Stack:** React, TypeScript, localStorage, Bun.

**Spec:** `docs/superpowers/specs/2026-12-08-editable-live-transcript-design.md`

## Global Constraints

No Edit/Save/Cancel actions. Preserve IDs, speaker, provenance, and timestamps.
Capture stays nonblocking. Do not combine mock-heavy Bun tests in one process.

## Review Focus

Stop before blur; late native history; new segments remounting a focused editor;
storage failure; partial recognition mistakenly editable.

### Task 1: Durable corrections and recorder integration

Files: `src/lib/live-transcript-edits.ts`, `src/contexts/TranscriptContext.tsx`,
`src/hooks/useRecordingStop.ts`, `src/hooks/useTranscriptRecovery.ts`,
`tests/lib/live-transcript-edits.test.ts`, `tests/transcript-editing/context.test.tsx`.

- [x] Write and run failing tests for per-recording corrections, reload, Stop,
  recovery, empty text, sequence zero, storage failure, and partial gating.
- [x] Implement `persistTranscriptText(meetingId, sequence, text)`,
  `applyTranscriptTextEdits(meetingId, lines)`, and `saveWithTranscriptEdits`.
  Add synchronous `editTranscriptText(segmentId, text)` to TranscriptContext.
- [x] Verify isolated tests; correction cleanup happens only after successful save.

### Task 2: Editable segment rendering

Files: `src/components/EditableTranscriptText.tsx`,
`src/components/VirtualizedTranscriptView.tsx`,
`src/components/recording/LiveSession.tsx`, `src/types/index.ts`,
`tests/transcript-editing/view.test.tsx`.

- [x] Write/run failing tests for direct input, raw focused text, read-only partials,
  focus preserved on incoming segments and across virtualization threshold,
  inline failures, multiline text and scroll suppression.
- [x] Add a plain textarea styled as transcript text, with auto height and
  immediate correction callback. Render original segments whenever editing is enabled.
- [x] Wire LiveSession to context and copy `is_partial` into display segments.
- [x] Verify focused tests and existing isolated frontend suite.

### Task 3: Document limits and verify

Files: `docs/DEVELOPMENT_MAP.md`, post-call handoff copy.

- [x] Explain that explicit enhancement replaces text corrections.
- [x] Update development map with ownership, data flow, tests, and limits.
- [x] Run frontend production build after tests; review complete diff.

## Verification and review

All 43 frontend test files passed as separate Bun processes. The final production
Next build passed compilation, lint/type validation and static export. The local
pnpm wrapper tried to reinstall dependencies and stopped for lack of a TTY, so
the equivalent installed `node node_modules/next/dist/bin/next build` ran instead.

A fresh reviewer identified two important issues. Regression tests first failed,
then passed after pinning all unsaved drafts separately from the focused row, and
merging late native history with current live rows by sequence without replacing
their UI IDs or dropping newer lines. Browser QA uses synthetic preview events;
physical recording, installation, and publication are separate.

Browser interaction check passed with the existing synthetic recording preview:
typed into the first completed segment, continued typing with the same field
focused after ten segments arrived, pressed Stop, chose Keep live transcript,
and observed the corrected text on the saved meeting page. Native screenshot
capture returned a blank image, so layout was not visually qualified; browser
accessibility state established text, controls, and focus. The preview server
needed `WATCHPACK_POLLING=true` because local watchers hit EMFILE.
