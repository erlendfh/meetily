# Editable Transcript Follow-up

**Goal:** Direct editing must work both during recording and on saved meeting pages.

**Root causes:** Saved meeting pages never supplied an edit callback. Live editing
mistook Whisper's `<15 s` audio-window `is_partial` flag for unfinished recognition,
although each emitted VAD chunk has its own sequence and is not later revised.
The original preview always emitted `false`, masking the native-input mismatch.

- [x] Reproduce live failure using completed events with `is_partial: true`.
- [x] Normalize completed chunk events at both TranscriptContext ingestion paths.
- [x] Add saved-row native compare-and-set, text-only transactional updates,
  idempotent retries and best-effort folder mirroring.
- [x] Add direct saved-page text editing with durable drafts, debounced serialized
  autosave, blur/navigation flush, inline errors and explicit conflict discard.
- [x] Cover late pagination/refetch and uncertain native commits across reload.
- [x] Update preview to use short-window Whisper flags and saved-row writes.
- [x] Update the architecture map and original design to include both screens.
- [x] Full native suite: 504 passed, 11 audio/model-dependent tests ignored.
  All fixtures used for this work were synthetic or temporary SQLite databases;
  no real audio, model inference, or private meeting data was used in tests.
- [x] Final frontend production build after review fixes.
- [x] Verify actual live and saved editor behavior in the synthetic browser preview.

Integration uses the requested no-fast-forward merge workflow; Git history records
the feature and merge commits separately.

## Review fixes

A fresh reviewer identified a lost-response race during rapid typing: native could
commit A→B while the persisted newest draft was A→C. Reload then conflicted forever.
The draft now durably records the uncertain A→B transition before IPC and replays
it idempotently before saving C. A genuine external conflict retains the draft
and offers explicit discard/reload rather than silently replacing other words.
Failing regression tests reproduced both cases before the fixes passed.

The view/controller and persistence tests use mocked IPC and real React state;
native tests separately exercise the actual SQLite update and preserved metadata.
Browser preview events remain synthetic. None of these establish physical
capture, speech accuracy, or an installed desktop upgrade.

Final isolated frontend suite: all 46 files passed. The browser preview now emits
`is_partial: true` for completed short chunks. A correction was typed directly
during recording, retained through Stop, then changed on the saved meeting page;
navigating to another meeting and back retained the saved correction. No Edit or
Save action was needed. The four native text-update regressions were re-run and
passed after the final conflict-message adjustment.
