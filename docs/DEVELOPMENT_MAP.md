# Development map: how the recording and speaker paths connect

This is an orientation map for contributors and coding agents, not a substitute
for reading the owning code. The map describes this branch's implementation;
release availability and qualification are separate facts documented below.

### Public website and downloads

The [project site](https://tylerbuza.github.io/Meetily-ActuallyFree/) is static
HTML/CSS in `site/`, separate from the desktop WebView. `scripts/build-pages.py`
stages an allowlist of site files, the app icon and the demo workspace screenshot
into an empty directory. `.github/workflows/pages.yml` publishes that directory
from `main`. To preview, run `python scripts/build-pages.py <empty-directory>`,
then `python -m http.server --bind 127.0.0.1 --directory <that-directory>`.
For a release, check the platform links in both `README.md` and `site/index.html`:
`releases/latest` is Windows only; macOS and Linux preview links use their own
published tags. If the public URL changes, update canonical, social and
structured-data URLs and `site/sitemap.xml` together.

## 1. Keep these three responsibilities separate

| Responsibility | Owner | Meaning |
| --- | --- | --- |
| Transcription | Parakeet, Whisper, or configured provider | Produces words and transcript timing. |
| Diarization | Selected Pyannote/WeSpeaker or Nemotron engine | Assigns meeting-local speaker labels to audio/transcript turns. |
| Capture provenance | Independent microphone/system tracks | Persisted per row as `transcripts.source_type` (`mic`/`system`/NULL), not inferred from the `You` label or speaker channel 0. After the call, mic voices are diarized and `You` is chosen by voiceprint ([LOCAL_MULTI_SPEAKER.md](LOCAL_MULTI_SPEAKER.md)). |

Nemotron is diarization, not voice isolation. Its overlapping activity predictions
do not produce separate audio tracks for each remote voice. Names, voiceprints,
and a model's anonymous speaker channels are also different concepts.

## 2. Recording data flow

See the [November issues, PRs and upstream release review](OPEN_REPORTS_AND_UPSTREAM_2026_11.md)
for the per-app scope check, capture resampler/queue timing fixes, local drift
measurement tool, revised Parakeet sources, and hardware qualification limits.

Speech-start pre-roll, live system speech sensitivity, and real-call replay
qualification are documented in [LIVE_SPEECH_RETENTION.md](LIVE_SPEECH_RETENTION.md).
Sample continuity across jittered capture callbacks and issue #40 qualification
are documented in [AUDIO_CALLBACK_CONTINUITY.md](AUDIO_CALLBACK_CONTINUITY.md).
That note also covers the Windows/shared-mixer and macOS follow-ups for #42:
Windows CPAL mic/system blocks and macOS CPAL mic blocks use bounded workers, with
capture timestamps, queued mute state, and stop/drain ordering owned by
`audio/stream.rs`, `audio/pipeline.rs`, and `audio/recording_manager.rs`.
CPAL capture age is converted to block-end recording seconds before processing.
The shared mixer uses its full 400 ms missing-source allowance and drains input
before enforcing further waiting; it no longer pops queued samples off the front.
Per-instance local logs count inserted silence and discarded late samples.
Timeline resets save both pending source tails before replacing the mixer origin.
Windows Stop gates new callbacks and bounds native cleanup to three seconds per
stream; new capture is blocked while timed-out cleanup still owns a native stream.
Twenty-two pipeline regressions passed on Windows, including ten-minute dual
source skew/stall replays, bounded missing-source output, and queued mute state.
The ignored `audio::pipeline::hardware_qualification` test opens explicitly named
Windows endpoints and exercises the production mic worker, dual VAD, mixer, and
native Stop without saving audio. See the continuity note for its opt-in command,
results, and limitations (especially silent microphones and omitted ASR).
The corrected 11-minute G733 capture-only soak passed with 35 ms native Stop and
all nonzero system samples preserved. The microphone supplied silence; speech
retention remains unqualified. The native suite passed 370 tests (ten opt-in tests
ignored normally), including 22 pipeline and eight worker regressions.
Published previews predate these corrections; see the linked continuity note
for verification and limits.
The #42 follow-up uses `audio/capture_worker.rs` for explicit close/drain and a
bounded wait independent of retained native callbacks. Its five std-only
regressions passed on synthetic inputs; physical Mac Stop, missing microphone
audio, and live-text gaps remain unqualified (see the linked continuity note).
`AudioMixerRingBuffer` also recovers a source clock left behind emitted silence
or a full-window callback loss, but only once fresh capture timestamps reach the
un-emitted timeline. Old queued frames still cannot overwrite saved silence.
All 17 native pipeline regressions passed on Windows. Mac candidate builds run
worker and source-continuity regressions before upload.
The separate macOS system tap in `audio/capture/core_audio.rs` now survives
ring-buffer pressure and closes its async wake registration race; neither path
has a physical macOS reproduction/qualification yet. Its aggregate device keeps
`tapautostart` off: with it on, the HAL ran no IO until something played, so a
meeting started in silence stopped after five seconds (issue #42; physical
reproduction and local fix check in [OCTOBER_PR_INTEGRATION.md](OCTOBER_PR_INTEGRATION.md)).
A later tap stall warns the user (`RecordingState::report_warning` →
`recording-audio-route-warning`) and keeps the microphone recording.
The home screen's macOS computer-audio banner (`hooks/usePermissionCheck.ts`,
`components/PermissionWarning.tsx`) reads Audio Capture authorization from TCC
through `get_system_audio_permission_status` in `audio/permissions.rs`. That uses
the private `TCCAccessPreflight`, resolved with `dlopen` at runtime, because Apple
has no public query and a tap returns zeros both when denied and in silence.
Granted means no banner, with no audible proof needed on each launch. Denied and
not-yet-asked get their own advice. TCC answers from a per-process cache: on
macOS 26.6.2 a grant from the prompt that "Check again" triggers kept reading
not-yet-asked in that process until restart (checked with an ad-hoc build).
Readable permission states are therefore asked again in a short-lived copy of the
app binary. `main.rs` handles `--audio-capture-status` by printing the code and
exiting before Tauri starts. Audible samples from the session-scoped probe also
clear the banner unless TCC explicitly denies access. If the symbol is missing,
the status is `unknown` and only the probe decides. Covered by
`tests/hooks/permission-check.test.tsx` and two native tests in `permissions.rs`;
the native check that the symbol resolves only runs on macOS.

October 22 follow-up: all readable TCC states, including granted, are rechecked
in the short-lived helper to avoid trusting a cached grant after revocation.
An explicit denial clears earlier session probe evidence; unknown status retains
the audible-probe fallback. Candidate CI tests the packaged helper with a timeout
and runs the full native library suite. See [MACOS_OCT22_STABILITY.md](MACOS_OCT22_STABILITY.md).
`frontend/src/app/layout.tsx` now loads packaged Inter font files from
`@fontsource-variable/inter` rather than fetching Google CSS during a Next
production build. `globals.css` owns `--font-sans`, and `frontend/pnpm-lock.yaml`
pins the bundled font package; this removes a network-dependent build step.

Meeting details layout lives in `frontend/src/app/meeting-details/page-content.tsx`:
the transcript/notes separator stores its width locally and supports pointer and
keyboard resizing. Pane stacking now responds to the actual content width (which
the sidebar can reduce), not just viewport width; this retains the minimum
transcript and notes widths from issue #25. The existing wrapped toolbars and
Export access remain in `components/meeting/MeetingHeader.tsx` and
`MeetingDocument.tsx`. Narrow-content browser checks are still required.

```text
recording_commands.rs: start command
  -> initialize selected live diarizer before capture (blocking work off Tokio)
  -> recording_manager.rs: devices + recording state + capture/pipeline
     -> pipeline.rs: align microphone and system audio into windows
        -> echo cancellation (Labs switch, macOS): clean each aligned mic window
           against the same system window before mic VAD; saved tracks stay raw
        -> separate VAD processors for microphone and system
           -> vad.rs: resample to 16 kHz
              -> continuous observer BEFORE silence removal
                 -> system only: live_nemotron::feed(recording_sample, audio)
              -> VAD speech turns -> transcription queue
        -> persist mic/system source tracks and mixed playback audio
     -> transcription/worker.rs: transcribe each source's speech turn
        -> microphone: Pyannote anchor/Speaker N (a voiceprint-seeded anchor is confirmed or moved by the first embedded mic turn); Nemotron selected: You (post-call Identify Speakers diarizes mic voices and picks You by voiceprint)
        -> Pyannote selected: online embedding/centroid speaker matching
        -> Nemotron selected: query streaming timeline by turn start + duration
        -> transcript-update event
           -> frontend TranscriptContext + live transcript view
           -> native recording transcript accumulator/save path
```

### Source files to read together

Paths below are relative to `frontend/src-tauri/src/` unless marked frontend.

| File | Owns / why it matters |
| --- | --- |
| `audio/recording_commands.rs` | Start/stop orchestration, selected-engine initialization, task lifetime, and transcript-update saving. Both recording start entry points need consistent behavior. |
| `audio/recording_manager.rs` | Starts capture and the audio pipeline, coordinates source state and recording storage. |
| `audio/pipeline.rs` | Alignment, independent source VAD, queueing completed turns, source/mixed track persistence, final audio drain. |
| `audio/vad.rs` | Resampling and VAD clocks. `process_audio_observed` supplies continuous 16 kHz audio before speech segmentation. |
| `audio/transcription/worker.rs` | ASR execution and the final speaker/source string carried by transcript updates. |
| `diarization/online.rs` | Selects the live engine at recording start; retains the existing Pyannote/WeSpeaker online clustering implementation. |
| `diarization/live_nemotron.rs` | Dedicated streaming inference thread, bounded queue, timestamped history, overlap lookup, error notification, and input-close/stop distinction. |
| `diarization/nemotron.rs` | Validates the pinned model and adapts the attributed Sortformer API to Meetily. Live configuration must not change offline defaults. |
| `diarization/sortformer/` | Attributed model implementation, including speaker cache, feed/flush, streaming profiles, and ORT session construction. Preserve license/attribution. |
| `audio/recording_saver.rs`, `audio/incremental_saver.rs` | Persistent transcript/source hints and recording tracks. A displayed rename alone does not update every save path. |
| `frontend/src/contexts/TranscriptContext.tsx` | Frontend transcript events, ordering/buffering, local recovery, and live state. |

Completed live segments are directly editable in `recording/LiveSession.tsx` →
`VirtualizedTranscriptView.tsx` → `EditableTranscriptText.tsx`, including while
paused. Editable views visually group consecutive same-speaker segments with gaps
from zero through 2.5 seconds, showing one speaker/timestamp header and a connected
bubble surface. They retain individual segment boundaries and virtualize from
the first row: each field stays keyed by its original segment ID, rather than
being moved under a merged parent when new speech or speaker changes regroup the
run. Edits therefore retain their original text/timing owner, caret, and failure
state. Overlapping turns and longer gaps start another bubble. Playback marks the
shared group border; deep links still target an individual row. To correct a
continuation's speaker, focus its text and use the shared speaker header; the
header remembers that selection through blur and targets that segment, defaulting
to the first member when no segment in that group was selected. Fractional row
measurements and a one-pixel overlap with opaque bubble fills prevent rendering
seams between virtualized pieces. Transcript fields
use the blinking caret as their focus cue, with
no field outline or focus ring. Focused rows and failed drafts stay pinned in
the virtualizer range and automatic scrolling pauses until blur. The live
`transcript-update` event is
emitted once per completed VAD chunk under a new native sequence ID. Whisper's
legacy `is_partial` flag only means its input window is shorter than 15 seconds;
it does not mean the emitted words will be revised. `TranscriptContext` normalizes
these completed events to `is_partial: false` at both ingestion entry points.
Treating that provider flag as UI finality previously made short Whisper segments
read-only; the earlier synthetic preview always emitted false and missed it.
True UI partial rows (if supplied separately) remain read-only. Editing
shows the full original words even when the unfocused display hides fillers.
Both default and Labs cleanup preserve Norwegian `er`; the English hesitation
list previously hid that substantive word until focus. See the clean-transcript
note in [LABS_MACWHISPER_FEATURES.md](LABS_MACWHISPER_FEATURES.md) and the Labs/view
regressions for the display and derived-summary contract.
`TranscriptContext.editTranscriptText` persists each input synchronously through
`lib/live-transcript-edits.ts`, keyed by recovery meeting ID/native sequence ID,
before updating state and the immediate Stop snapshot. This browser-local overlay
also applies to native history after reload and to incoming events, so changing
UI IDs cannot lose corrections. Late history merges by sequence, retaining the
existing UI IDs and newer live lines to preserve an active editor.
`useRecordingStop` and `useTranscriptRecovery`
apply it before the existing speaker-edit save and clear it only after successful
SQLite save; recovery previews also show corrected text. Speaker/source labels,
row identity and recording-relative seconds are untouched. Native history and
the recording folder's raw `transcripts.json` keep the recognition output; the
saved SQLite transcript contains corrections. Explicit post-call enhancement
replaces text corrections, as the handoff explains; Keep live transcript retains
them.

Saved meetings use the same direct text editor. `usePaginatedTranscripts` feeds
`useSavedTranscriptEditing` and the per-meeting `SavedTranscriptEdits` queue;
the corrected text flows to display, copy/export, and meeting data immediately.
Drafts persist synchronously in localStorage by saved meeting/row ID, autosave
after a 400 ms typing pause, and flush on blur and navigation. Each row has one
native request in flight; subsequent edits use the previous successful text as
their expected value. The in-flight transition is persisted before IPC so a
reload after a native commit can replay it idempotently before newer typing.
Save errors remain visible alongside the retained draft; conflicting edits can
be copied or explicitly discarded to reload the latest saved text.
Late pagination/refetch responses cannot restore text older than a local save.
The native `api_update_transcript_text` command holds the shared post-call
operation lock through a transactional compare-and-set and best-effort
`transcripts.json` mirror. The repository changes only `transcripts.transcript`
and `meetings.updated_at`; row identity, source, speaker, timing, and voice links
remain intact. Missing/replaced rows and conflicting text fail without overwriting
the newer transcript; retrying an already-committed value is safe. No schema
migration or release-number change is needed. Existing summaries are not
automatically regenerated when words change.
Synthetic coverage: `tests/lib/live-transcript-edits.test.ts` and the isolated
`tests/transcript-editing/{context,view,recovery}.test.tsx` files cover sequence
zero, meeting isolation, reload, input-before-blur/Stop, recovery, focused-row
retention across incoming speech and the virtualization threshold, grouped headers,
gap/overlap boundaries, regrouped failed drafts, per-member text and speaker edits, partial
gating, short Whisper results with `is_partial: true`, and failed persistence.
`tests/transcript-editing/{saved-text,saved-view-hook}.test.{ts,tsx}` cover saved
draft reload, serialized saves, navigation, stale reads, and errors. Native
`cargo test -p meetily --lib update_text` exercises SQLite reload, search changes,
Unicode/empty text, compare-and-set conflicts, idempotence, rollback, and retained
voice/source/timing metadata. The full native suite passed 504 tests (11 optional
audio/model tests ignored; no real fixture was used). The earlier synthetic
browser preview retained focus as ten
segments arrived and showed the correction on the saved meeting after Stop and
Keep live transcript. These checks do not qualify physical audio capture or an
installed desktop build; native screenshot capture was unavailable for layout QA.
The follow-up browser check uses `is_partial: true` on completed preview chunks,
verifies live typing through Stop, then verifies direct saved-page editing after
navigating away and back. All 46 isolated frontend files passed for this follow-up.

### Time and identity invariants

- Recording duration uses a single monotonic clock in `audio/recording_state.rs`.
  Stop freezes elapsed/active time (including an open pause in paused time);
  stream cleanup leaves that snapshot for `save_recording_only` and analytics.
  Starting a new recording resets it. Adapted from Simone Scarduzio's
  [PR #58](https://github.com/TylerBuza/Meetily-ActuallyFree/pull/58);
  `duration_survives_stop_and_cleanup_then_resets_for_next_session` covers the
  state transitions independently of transcript availability.
- Recovery-only corrections from reviewing
  [PR #60](https://github.com/TylerBuza/Meetily-ActuallyFree/pull/60):
  `audio/incremental_saver.rs` orders numbered AAC checkpoints numerically,
  explicitly muxes MP4 to the temporary `.recovering` path and renames it over
  the destination only after FFmpeg succeeds. Cleanup requires a success marker
  and preserves incomplete or extra source checkpoints. Tests use synthetic
  audio, out-of-order filenames and partial recovery. This is not a change
  to the normal encoder or a fix for the stepwise track drift in issue #73.
- Capture/pipeline input is currently configured at 48 kHz. The streaming observer
  receives **16 kHz mono**, using the exact same resampled audio as VAD.
- Observer start positions and Sortformer segment boundaries use **16 kHz sample
  indices**. Transcript chunks carry recording-relative **seconds**. VAD speech
  boundaries expose **milliseconds**. Convert explicitly at boundaries.
- The observer position includes the VAD frame buffer, not just processed frames.
  Ignoring that buffer causes timestamp drift between diarization and transcripts.
- Preserve silence and timeline gaps. Concatenating VAD speech turns without
  their gaps is not a continuous recording and corrupts streaming timing.
- Mic and system audio must not be mixed before source attribution. Microphone
  audio is labeled live by the Pyannote anchor rule (`You` or `Speaker N`; `You` with Nemotron); post-call, microphone voices are diarized and `You` is chosen by voiceprint. Remote model channels remain `Speaker N`.
- Speaker channels are meeting-local. The live model/cache is recreated for each
  recording. Changing settings during a call affects the next live session.
- One transcript turn currently gets one greatest-overlap label. Do not split
  text or fabricate word timestamps to represent within-turn speaker changes.

### Worker and shutdown ownership

The capture path only attempts a nonblocking send. A dedicated thread owns the
Nemotron model; ASR workers read its shared timeline rather than running model
inference on the capture/Tokio thread. The queue holds 600 50 ms windows. Full or
disconnected input reports an error and disables that session's labeling.

`finish()` closes streaming input after the pipeline has submitted its remaining
audio. The worker drains, flushes its final lookahead, and publishes a completion
watermark. **Do not destroy the timeline at this point**: final transcription
turns still need it. `stop()` releases the session after transcription processing
has been drained by recording-stop orchestration. Startup failures also clean up
the live session.

The low-latency profile buffers 1.04 s of audio, emits 0.72 s strides, and uses
0.32 s lookahead. These model parameters are not an end-to-end UI latency claim:
VAD boundaries, ASR time, and queue load also contribute. Timeline lookup waits
at most 1.5 s; history is limited to ten minutes. Missing/failed results retain
source labels rather than guessing a speaker or switching engines.

## 3. Post-call processing and model selection

Tables, columns, owners and migration rules are in
[DATABASE_SCHEMA.md](DATABASE_SCHEMA.md); update it with every migration.

Summary-generated title ownership, placeholder rejection and completion refresh
are documented in [SUMMARY_GENERATED_TITLES.md](SUMMARY_GENERATED_TITLES.md).

Post-call mic source: for a meeting whose `metadata.json` has
`"echo_cancellation": true`, Identify Speakers and Learn voice rebuild a cleaned mic
offline (`audio/echo_cancel/offline.rs`) instead of reading `mic.mp4` directly;
retranscription follows the current Labs setting and rewrites the flag. Data flow,
interfaces and limits: "Echo cancellation" in
[LABS_MACWHISPER_FEATURES.md](LABS_MACWHISPER_FEATURES.md).

`diarization/mod.rs` owns persisted engine settings and offline command dispatch.
Nemotron is Auto-detect only; manual counts belong to Pyannote. Rerunning speaker
identification must preserve transcript text, row identity, and timestamps.
Read [PR34_NEMOTRON.md](PR34_NEMOTRON.md) before changing that contract. Per-track
labeling, `source_type`, and voiceprint choice of `You` are in
[LOCAL_MULTI_SPEAKER.md](LOCAL_MULTI_SPEAKER.md). That note also covers the
track-aware paths outside diarization: retranscription stores each segment's
capture track and keeps manual names on their track, and "Learn voice" embeds the
track (`mic.mp4`/`system.mp4`) the person was named on. Rows that no cluster
overlaps keep `You`/`Guest` but lose a stale `Speaker N`.
A rerun rebuilds the meeting's voices (`persist_speaker_labels`): person-linked
voices keep their row and contact, unlinked and merged-away voices are replaced.
See [DATABASE_SCHEMA.md](DATABASE_SCHEMA.md).

Frontend post-call sequencing lives in
`frontend/src/components/MeetingDetails/PostCallProcessingWorker.tsx`, owned above
navigation by `frontend/src/contexts/PostCallJobsContext.tsx`. The page's
`PostCallProcessingDialog.tsx` registers/detaches only its view. Completion and
transcript refresh target the matching mounted meeting; inactive meetings refresh
on return. See [OCTOBER_PR_INTEGRATION.md](OCTOBER_PR_INTEGRATION.md) for cancellation
ownership and lifecycle limits. Related
speaker/retranscription dialogs. `useDiarizationEngine.ts` refreshes selected-engine
state for dialogs, including native activation events and stale-response guards.

Built-in AI summary models are a static registry in
`frontend/src-tauri/src/summary/summary_engine/models.rs`; Settings lists it
unfiltered via `builtin_ai_list_models`, and download/scan check the exact
`size_bytes`. A model can be added there only if its prompt format matches a
template that `format_prompt` already knows (`gemma3`, `qwen3.5_nonthinking`).
The Norwegian Borealis models (NbAiLab, NB-license) and Gemma 3 12B are
Gemma 3 based and reuse the `gemma3` template and sampling preset. Onboarding
only auto-selects models ranked in `summary_model_priority` (`commands.rs`), so
new entries stay opt-in. Unit tests in `models.rs` pin names, URLs and byte
sizes. They do not download or run the models.

Live ASR and post-call ASR defaults are independent. Optional Whisper activation
saves the **post-call** default; it must not replace the live Parakeet selection.

## 4. Optional download ownership and UI synchronization

### October integration interfaces

- `speakerUtils.ts` splits overlap labels for display and live aliases. Native
  `PeopleRepository` renames exact components transactionally; optional `from` on
  `reassign_transcript_speaker` selects one component without losing other voices.
  Speaker edits preserve transcript rows, text, timestamps, and source provenance.
  Coverage: `combined-speakers`, `combined-speaker-edit`, `live-speaker-edits`, and
  the native person-repository regressions.
- Speakers are rows. `database/repositories/voices.rs` owns `meeting_voices` and
  `transcript_voices`: a merge sets `merged_into_id` on a voice, a single-line
  move sets `assigned_voice_id` on a slot, and undo clears the pointer.
  `transcripts.speaker` stays as a cache of the resolved label, rewritten in the
  same transaction for the affected lines only. Tables, resolution rule and the
  no-cascade rule: [DATABASE_SCHEMA.md](DATABASE_SCHEMA.md); design and
  deviations: [the spec](superpowers/specs/2026-12-03-undo-merge-voices-design.md).
  Every writer of `transcripts.speaker` (save, retranscription, rerun, rename,
  reassign, relabel, contact merge, person delete) goes through `voices.rs`;
  a new writer must too, or merge and undo silently skip its lines.
  - IPC (`diarization/mod.rs`, registered in `lib.rs`): `rename_meeting_speaker`
    and `reassign_transcript_speaker` now return `mergedVoiceId` or
    `transcriptId` + `slot` when the change is undoable;
    `undo_voice_merge(meetingId, voiceId)`,
    `undo_transcript_reassignment(meetingId, transcriptId, slot)` and
    `list_recent_voice_merges(meetingId)` (user merges with lines, newest
    first; contact merges are never listed). All of them re-mirror
    `transcripts.json`.
  - Live merges: during a call they stay in localStorage
    (`live-speaker-edits.ts`). At Stop and in recovery, `saveWithSpeakerEdits`
    sends the lines' native labels (`native_speaker`, with `sequence_id` on each
    segment) plus `speakerEdits` `{aliases, turns}` to `api_save_transcript`;
    `replay_speaker_edits` in `transcript.rs` replays them after the voices are
    built, so they become undoable merges and reassignments. The edits are
    cleared only after the save succeeds.
  - Undo UI: `src/lib/speaker-undo.ts` (invoke wrappers and the toast action),
    `components/people/RecentMerges.tsx` (list on the meeting page) and the
    toast wiring in `meeting-details/page-content.tsx` and
    `SpeakerIdentityDialog.tsx`. The saved-meeting person card's **This is me**
    shortcut uses the returned merge metadata for its toast too. **Remove name**
    with **Just this line** uses the returned reassignment metadata; removing a
    name across the meeting is a rename/unlink and has no Undo. Successful toast
    Undo refreshes the transcript, people, and Recent merges through the parent.
  - Tests. Native, from `frontend/src-tauri`: `cargo test -p meetily --lib
    voices`, and the same with `person`, `transcript`, `database::manager`,
    `retranscription` and `diarization` as filters (merge/undo/cycles, cache
    rules, writer coverage, replay equals the live labels, backfill from a
    0.2.6-shaped database, no orphans with foreign keys off). Frontend, each in
    its own Bun process like the rest: `tests/diarization/undo-toast.test.tsx`,
    `tests/diarization/recent-merges.test.tsx`,
    `tests/diarization/mark-me-undo.test.tsx` (person-card shortcut, conditional
    Undo, refresh after success, and error handling),
    `tests/lib/save-speaker-edits.test.ts` and the existing
    `tests/lib/live-speaker-edits.test.ts`.
  - Limits: undo covers whole-meeting voice merges and single-line moves, not
    renames, whole-meeting name removal or contact merges. Single-line Undo is
    available only in its toast; Recent merges lists only whole-meeting merges.
    Live edit toasts still have no Undo action. A diarization rerun or
    retranscription drops merges between generated voices. `person.rs` readers
    (`global_search`, `list_people`, `get_profile`, `load_person_context`,
    `person_groups`) still read the `person_speakers` view; move them before
    dropping it (phase 3).
- The meeting header gets line counts for every distinct saved label from
  `api_get_meeting_metadata`, independently of transcript pagination. On first
  open and post-call refresh, `meetingSpeakerRoster` splits those labels into
  people: a shared line contributes once to each voice, never a separate
  participant. Person cards and merge choices use that same roster; transcript
  rows retain their original overlap labels. `combined-speakers.test.ts` covers
  the five-label/three-person case and `speaker_counts_cover_unloaded_pages_and_refresh_after_relabeling`
  covers a later-page voice and a saved label change. The page also checks that
  its loaded meeting ID matches the route before attaching the post-call view.
  A browser preview with 105 synthetic lines showed the same three participants
  on recording handoff, after “Keep live transcript” refreshed that meeting, and
  after navigating away and back. These checks concern the display of assigned
  labels, not diarization accuracy.
- Markdown export uses `exportMarkdownFrontmatter.ts` and the current
  `useCopyOperations` hook. Named overlap components get separate optional links;
  generic labels do not become contacts. Other formats retain their old rendering.
- Vocabulary IPC names are now model-neutral (`api_get_vocabulary`,
  `api_save_global_vocabulary`, `api_save_meeting_vocabulary`). Existing vocabulary
  database tables remain. `parakeet_engine/model.rs` owns glossary token boosts and
  post-decode canonicalization; the seven synthetic regressions are not speech
  accuracy qualification. Import/live/post-call paths pass the saved glossary.
- Linux source builds map transcription `hipblas` to llama-helper `rocm` and
  resolve distro-specific SDK paths. Four ROCm parser regressions and normalized
  shell syntax checks ran; actual AMD build/inference did not.

See [OCTOBER_PR_INTEGRATION.md](OCTOBER_PR_INTEGRATION.md) for reviewed but blocked
PR #22/#38, qualification, and release status. The integrated shared changes are
included in Windows v0.2.23; published v0.2.20 installers do not contain them.

`frontend/src/contexts/OptionalModelDownloadsContext.tsx` owns optional jobs above
onboarding and Settings so normal navigation does not cancel them. This is not an
OS background service. An app exit and a WebView reload are different lifetimes.
The top-right `DownloadProgressToastProvider` consumes these same jobs alongside
Parakeet/summary transfers, including verification and activation progress; it
does not start downloads or duplicate optional completion notifications. See
`tests/download-progress/background.test.tsx` for the panel/provider integration.

For Nemotron, `download_diarization_models` in `diarization/mod.rs` performs the
verified download **and persists engine activation in native code**. On success
it emits `diarization-engine-changed`. This prevents page reloads from discarding
a required preference save in an abandoned JS completion callback.

The native event updates the optional-download card, Diarization Settings, and
open speaker dialogs. The frontend `optional-model-preferences-changed` DOM event
also refreshes preference views for frontend-triggered changes. These events are
different transports; neither is itself the persisted source of truth.

Read [NEMOTRON_NATIVE_ACTIVATION.md](NEMOTRON_NATIVE_ACTIVATION.md) for the regression
and installed-app test. Read [V0219_BACKGROUND_SETUP.md](V0219_BACKGROUND_SETUP.md)
and [V0220_OPTIONAL_ACTIVATION.md](V0220_OPTIONAL_ACTIVATION.md) as historical notes;
later fixes supersede earlier behavior. The post-v0.2.18 follow-up moves optional
Whisper activation into `whisper_download_model(enablePostCall=true)` and adds
native `uninstall_optional_model` ownership in `optional_models.rs`; see the
updated native-activation note for locking, settings events, tests, and limits.

## 5. Acceleration and packaging are separate from ASR selection

Windows Nemotron uses the pinned shared ONNX Runtime/DirectML integration, with
CPU-session recreation when provider initialization fails. It does not inherit
Whisper's CUDA/Vulkan/CPU backend selection. Read `onnx_runtime.rs`,
`frontend/src-tauri/build/onnxruntime.rs`, and the Sortformer session builder before
changing runtime loading or execution-provider settings.

Labs Parakeet GPU acceleration is a separate native preference in
`parakeet_engine/labs.rs`. It reloads the selected Parakeet model and places the
encoder session on DirectML device 0; the decoder and preprocessor remain on
CPU. Provider initialization errors are reported to Settings and the prior
preference/model is restored. This does not change Nemotron or Whisper's
backend. `get_local_stack_status` reports the native preference to the Local
stack UI; its previous Parakeet CPU pill was fixed text. An ignored test with
the installed v3 INT8 model and synthetic silence confirms encoder nodes run
on both DirectML and CPU; real speech performance remains unqualified.

The universal Windows build script is
`frontend/scripts/build-universal-windows.ps1`. It packages CPU/Vulkan/CUDA app
variants; the runtime payload must match the one validated in tests. Validate with
`node frontend/scripts/verify-windows-release.mjs`.
App icons: `frontend/src-tauri/icon-source.png` (gridded) generates `icons/`;
`icons/icon.icon` (from `icon-fullbleed-1024.png`) is precompiled by hand into the
checked-in `icons/Assets.car` (macOS 26+ icon, listed in `tauri.macos.conf.json`);
Tauri's own in-build `actool` call fails. Regeneration steps are in ARCHITECTURE.md
"Branding assets".
For CPAL microphone/loopback format negotiation and the Windows setup backend
handoff, including focused test commands and qualification limits, see
[HARDWARE_SETUP_COMPATIBILITY.md](HARDWARE_SETUP_COMPATIBILITY.md).
The packager reads release notes with .NET `ReadAllText` so Windows PowerShell
does not attach provider/filesystem metadata to updater `notes`. The payload
verifier requires `notes` to be a string. This was caught during v0.2.18 draft
preparation; the manifest/checksums were regenerated and reverified without
changing the signed executable payloads.

## 6. Tests, qualification, and historical notes

Crash diagnostics are mapped in [ARCHITECTURE.md](../ARCHITECTURE.md#crash-reports).
`src-tauri/src/diagnostics.rs` persists a bounded native lifecycle timeline for the
next crash ZIP; `crash_report.rs` owns session recovery and export. Run native
`diagnostics::tests` and `crash_report::tests` for timeline/privacy/rollover coverage.
October 28 verification: the targeted Windows CPU native invocation passed 14
tests (13 journal/crash-report tests plus the existing audio diagnostic test).
It used MSVC and LLVM 18/libclang; local LLVM 22 produced invalid opaque Whisper
bindings, so the Whisper build cache was regenerated with LLVM 18. TypeScript
5.9.3 checking passed using a clean pnpm dlx compiler because the local compiler
package was incomplete. Three isolated combined-speaker/edit/export frontend
files also passed all 14 tests while rechecking #44. These were synthetic/temp-file
tests, not a real Teams/Vulkan freeze reproduction or physical Mac qualification.
Windows v0.2.23 now includes these diagnostics. The full candidate suite passed
389 native tests (ten ignored) and all 34 isolated frontend test files. Packaging,
local upgrade, two launches, persisted startup events, and clean exits passed;
see [RELEASE_V0223_QUALIFICATION.md](RELEASE_V0223_QUALIFICATION.md) for preservation
checks, source/hash provenance, and publication verification.

macOS publication supports an explicitly labeled CI-qualified preview via
`publish-macos.yml` (`preview=true`). It records no physical-test attestation,
publishes a separate non-Latest prerelease, and retains artifact/hash/source
provenance and public launch checks. Stable publication still requires the
physical checklist. Documentation/publishing-only commits may follow a candidate;
application, dependency, and build-workflow changes require a new candidate.
See `.github/workflows/MACOS_RELEASE.md` for dispatch and remaining limitations.
The `v0.2.19-macos` preview packages the #42 callback change; build
`36790029640` and published-asset smoke test `36790877680` passed. It remains
unqualified for physical microphone capture and the reporter's device. The
Windows v0.2.20 release is documented in
[RELEASE_V0220_QUALIFICATION.md](RELEASE_V0220_QUALIFICATION.md) for Windows build,
hardware-capture, installed-upgrade, and public updater verification.
For current downloads, use the [platform links in the README](../README.md#download).
The Windows, macOS and Linux v0.2.24 updates have separate release pages.
The `v0.2.20-macos` follow-up packages explicit worker shutdown and short-gap
source recovery for #42. Apple Silicon build `36876715270` passed all 22 worker
and pipeline regressions plus bundle/launch checks; public smoke test
`36878960910` passed. See [RELEASE_V0220_MACOS.md](RELEASE_V0220_MACOS.md) for
provenance. Physical recording and live-transcription confirmation remain open.
The Windows VirusTotal submission normalizes CRLF checksum manifests before
filename matching and Linux checksum verification.

Live system-meter warnings are documented in
[SYSTEM_AUDIO_LEVEL_ADVICE.md](SYSTEM_AUDIO_LEVEL_ADVICE.md).

See [PR39_INTEGRATION.md](PR39_INTEGRATION.md) for capture-readiness, setup
gating, quiet-speech and meeting-scoped speaker-edit recovery corrections.

### Home meeting library

`components/Sidebar/index.tsx` renders the text-only **Meetily · Norwegian**
wordmark, with the original blue/soft-blue colors on one line. It opens About;
the adjacent collapse control remains separate. The 16px wordmark was visually
checked in browser preview at the default 256px rail width (no clipping or
overlap), and the production frontend build/type validation passed.
The rebuilt v0.2.18 Windows package passed payload/signature verification and was
installed locally; the installed CUDA executable matched its packaged hash.
Installed-WebView inspection confirmed the single-line text, 16px size, no image,
and no overlap with Collapse. Startup, Nemotron availability, database integrity,
all six meetings/68 transcript rows, model hashes and preference values were
verified after upgrade. The app was reopened normally; this is not a publication.

`frontend/src/app/home/page.tsx` renders the date-sorted meeting library and is
the Tauri startup route (`/home`). The recording-ready screen remains `/`; the
sidebar's New Recording action opens it. `SidebarProvider` owns the shared meeting
list and refresh/error state. `api_get_meetings` in `api/api.rs` batches saved
summaries and transcript labels, returning raw summary data, a plain-text preview,
and distinct custom speaker names in first-spoken order alongside date/duration.
Generated/source labels are excluded using `is_person_name`; these names are only
meeting display snapshots, not inferred cross-meeting identities. Home and meeting
details share the legacy/Markdown/BlockNote topic classifier in
`frontend/src/lib/summary-buckets.ts`. Home groups full-width meeting cards by
local date, connects each day's cards with a timeline, and filters title, named
participants, summary, and topics with the search field. Cards show a short
summary paragraph and at most three short Key Topics labels. Topic bullets with
label/explanation markup display only the label; the full summary is retained.
Missing summaries remain an explicit empty state. Cards link to the existing meeting detail route; Home
refreshes its list on entry after a summary is saved. `StartupTranscriptRecovery`
now mounts in the shared layout so IndexedDB recovery checks still run when Home
opens first. Tray/notification start events from Home route to `/` with the
auto-start flag for the recording hook. Topic extraction remains heuristic and
depends on a recognizable Key Topics heading or legacy section. Verification
covers frontend/native builds and the Windows installer payload; a local installer
is not a published release.

### Speaker colors in transcripts

`speakerUtils.ts` supplies the shared dot/text palette for the live and post-call
virtualized transcript, the live speakers list, the person card and the identify
dialog. The Tailwind scan must include `src/utils`, where the palette class names
are declared, or named speakers can render without a dot or text color in
production. A named person is drawn in their avatar's colour (`colorForName`),
so they look the same in the transcript, the meeting header and their contact
page; their transcript bubbles take a faint wash of it (`.af-speaker-bubble`).
Unnamed voices ("Speaker 2") get palette slots by first-spoken meeting order, so
they stay apart until identified; `You` uses the theme accent. The palette has
eight slots, so meetings with more than eight unnamed voices reuse colors.
The focused `tests/lib/speaker-colors.test.mjs` checks slot continuity and the
contact colour; the Next production CSS output must also contain every dot
palette class.

Labs roadmap features 1, 3, 7, 8, and 12 are mapped in
[LABS_MACWHISPER_FEATURES.md](LABS_MACWHISPER_FEATURES.md). Read it before
changing meeting detection, recorded audio seeking, named voice enrollment,
Whisper silence thresholds, or the clean transcript display. Settings > Labs
holds the switches (`LabsSettings.tsx`, `lib/labs-features.ts`); the Whisper,
voice-profile and Parakeet GPU switches also persist in native app data so they
survive a WebView reload. Each feature also appears where it is used: the
automation switch in Meeting detection, the waveform, slower speeds and
Clean/Verbatim switch in the meeting player, voices on each contact's page and
in the speaker card, and per-app capture (not a Labs feature) in Settings >
Recording and the record card's system audio panel. Named profiles use
WeSpeaker embeddings in Pyannote live sessions and as a separate identity
matcher for Nemotron live and both post-call paths. Nemotron remains the selected
diarizer; its channel numbers never establish persistent identity.

Whisper now pins whisper-rs 0.16.0 (whisper-rs-sys 0.15.0 / whisper.cpp 1.8.3).
Both decode entry points use its segment iterator API; prompt token IDs and
external capture timing/provenance remain unchanged. Native binding compilation
requires Rust 1.88 or newer. See [WHISPER_UPGRADE_2026_12.md](WHISPER_UPGRADE_2026_12.md)
for model-dependent silence/speech replay and platform qualification: upstream
no-speech support alone does not eliminate the observed near-silence output.
The follow-up [Whisper audio gate](WHISPER_AUDIO_GATE.md) rejects digital
near-silence in both decode methods before inference, using 30 ms windows at
-70 dBFS RMS. It leaves VAD/capture, the entire accepted audio turn, source
labels and external timing intact; ordinary quiet speech still reaches Whisper.

From `frontend/`, run all frontend test files in separate Bun processes. The
portable runner discovers `tests/**/*.test.{js,mjs,ts,tsx}` and fails if any file
fails. CI uses the same command, including optional-download, diarization, Labs,
and audio-level lifecycle tests. Isolation is required: summary-language tests
define a read-only `window`, while meeting-automation tests install their own
window; combining them in one Bun process caused repeated CI failures.

```text
pnpm dlx bun@1.3.10 scripts/test-isolated.mjs
pnpm run build
```

Native tests containing `live_nemotron` cover timeline attribution, retained tail,
history bounds, and the resampled observer clock. With the project's native build
prerequisites configured, use `cargo test -p meetily --lib live_nemotron` and the
appropriate platform feature flags. Windows qualification uses release binaries
and the packaged shared runtime; local `.build-tools/` scripts are environment-
specific conveniences, not substitutes for documenting prerequisites/results.

Ignored real-model tests require `MEETILY_NEMOTRON_MODEL` and
`MEETILY_NEMOTRON_WAV` (16 kHz WAV). The identity test optionally reads
`MEETILY_NEMOTRON_EXPECTED`, a JSON array of `{voice, start, end}` in seconds.
Run with `--ignored --nocapture --test-threads=1`; a normal unit-test pass does
not mean these model tests ran. Use nonprivate fixtures and report synthetic
throughput separately from real-call accuracy and concurrent-ASR performance.

Do not run Next builds concurrently with native commands embedding `frontend/out`
or with standalone TypeScript checking. Run pnpm locally without
`PNPM_CONFIG_ENABLE_GLOBAL_VIRTUAL_STORE=false`: with an existing `node_modules`
it makes pnpm try to purge and reinstall modules, which aborts in a non-interactive
shell. CI (`.github/workflows/pr-checks.yml`) still sets it on fresh checkouts.

| Note | Purpose |
| --- | --- |
| [LIVE_NEMOTRON_AND_PR36.md](LIVE_NEMOTRON_AND_PR36.md) | Live implementation, qualification, limitations, and assessed PR #36 scope. |
| [PR34_NEMOTRON.md](PR34_NEMOTRON.md) | Model provenance, hardening, DirectML qualification, and release numbering. |
| [V0218_DOWNLOAD_FIX.md](V0218_DOWNLOAD_FIX.md) | Async stack-overflow diagnosis; keep large checksum buffers off the future's inline stack. |
| [NEMOTRON_NATIVE_ACTIVATION.md](NEMOTRON_NATIVE_ACTIVATION.md) | Native download/activation lifetime regression and verification. |
| [UPSTREAM_0_4_1_PORTS.md](UPSTREAM_0_4_1_PORTS.md) | Selective upstream integration decisions. |

The public release documented in README is distinct from a local candidate.
Development labels 0.2.18–0.2.20 in historical notes were consolidated into the
0.2.17 candidate after checking GitHub's published 0.2.16. Re-check the actual
release state before future version work; do not treat this historical statement
as a permanently current release number.

### Echo cancellation: build prerequisite and tests

The `webrtc-audio-processing` crate (`bundled`, macOS only) builds with meson, so
`meson` must be on `PATH` for any macOS `cargo build/test`. CI installs it
(`brew install meson`) in `build-macos.yml`, `build.yml` and `build-devtest.yml`;
locally use `brew install meson` or a git-ignored venv under `.build-tools/`.
Its abseil must be the pinned meson subproject, linked statically: the crate and meson
both ask pkg-config for `absl_*`, and with Homebrew abseil installed they link
`/opt/homebrew/.../libabsl_*.dylib`, which dyld rejects in the signed app (crash at
launch; unsigned test binaries still pass). `.cargo/config.toml` sets `PKG_CONFIG` to
`scripts/pkg-config-without-abseil.sh`, which hides only `absl_*`. The first build
downloads abseil 20240722.0 (hash-pinned) from github.com; meson's downloader fails
behind the agent sandbox proxy, so build outside it. `frontend/scripts/assert-macos-system-dylibs.sh`
fails the local DMG script and the CI bundle check if any executable loads a library
from outside macOS or the bundle.
Native tests, from `frontend/src-tauri`: `cargo test -p meetily --lib echo_cancel`,
and the same with `pipeline` and `retranscription` as filters. Frontend, in its own
Bun process: `tests/labs-echo-cancellation.test.ts` (and `tests/labs.test.ts`
separately). Feature note: [LABS_MACWHISPER_FEATURES.md](LABS_MACWHISPER_FEATURES.md).

### Summary template editing

The meeting document's summary menu opens `TemplateEditorModal.tsx`. Its Edit
action uses `useTemplates.ts` and `api_get_template_details` to load the effective
template, including section prompts and formatting hints. Saves keep the loaded
ID even if the display name changes. The native template loader publishes a
complete JSON file in the local data directory, which takes precedence over
bundled and embedded copies. Deleting a local override reveals the packaged
template again. Section formatting hints survive edits and can be changed in
the template JSON on disk. The editor can move sections up or down and insert
a blank section below an existing one. It saves sections in the displayed order.

The native `summary::templates` tests include a temporary-directory regression
for override precedence, formatting-hint preservation, and fallback after
removing the local file. All 12 native template tests passed on macOS. In the
development browser preview, loading, saving, updating, and deleting an override
restored the original template. The preview also verified the section controls
on hover and focus, both move directions, insertion, and saved order after
reopening. Preview edits are kept in memory.

### Saved meeting notes in generated summaries

`summary/service.rs::SummaryService::process_transcript_background` snapshots
the requested meeting's Markdown through
`MeetingNotesRepository::get` before provider setup and cache lookup. Missing or
blank Markdown behaves as no notes; a read error marks the existing summary
process failed and emits the usual error progress event. `summary/processor.rs`
keeps notes in a separate `<meeting_notes>` section from transcript chunks and
custom context. The final report system prompt treats transcript and notes as
untrusted meeting content, and notes-only details should not be attributed to
recorded speech. Chunked transcript summarization adds notes once to the final
report prompt, not to each transcript chunk. Local summary context budgets cap
notes at approximately 20% of the available threshold, with an explicit
truncation marker. Transcript language detection continues to use transcript
text alone.

`SummaryCacheSource` stores a SHA-256 fingerprint of the normalized notes text,
so adding, editing, or clearing notes invalidates cached English summaries used
for translation without persisting note text in cache metadata. Targeted native
coverage: processor prompt separation, empty-note behavior, local budget limits,
and note-aware chunk selection (`summary::processor::tests::final_report`,
`local_chunk_decision_accounts_for_notes_but_cloud_stays_single_pass`); translation
cache invalidation and raw-text exclusion
(`summary::service::tests::changed_or_cleared_notes_reject_cached_english` and
`test_changed_summary_inputs_reject_cache`). Missing/blank note behavior is
covered by `summary::service::tests::blank_or_missing_saved_notes_preserve_transcript_only_mode`;
repository scoping, missing rows, and read errors are covered by
`database::repositories::meeting_notes::tests`. Run each filter from
`frontend/src-tauri` with `cargo test -p meetily --lib <filter>`. These are
synthetic unit checks and require no model/audio fixtures. Only saved notes
present when the summary run begins are included; unsaved editor drafts and
mid-run edits are outside this path. Provider output quality and existing
provider context limits remain in effect.
