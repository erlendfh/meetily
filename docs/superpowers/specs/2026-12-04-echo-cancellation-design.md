# Echo cancellation for the microphone track — design

Status: implemented and unit-tested (2026-12-04). Not qualified on real meetings. Not released. Tracks erlendfh/meetily#3.

## Problem

On a call without headphones the microphone hears the remote participants
through the laptop speakers. Mic and system audio are transcribed separately
(`frontend/src-tauri/src/audio/pipeline.rs`, STEP 3), so every remote sentence
is transcribed twice: once on the system track under the remote speaker, and
again as a mic row. Before mic diarization those rows read "You"; with mic
diarization (`docs/LOCAL_MULTI_SPEAKER.md`) they become extra "Speaker N"
voices. Summaries see each remote sentence twice.

Evidence: meeting "Sample meeting with echo" (2026-12-04, C920 webcam mic,
MacBook Pro speakers, installed build that still labels all mic rows "You").
55 rows; about 18 of the 26 "You" rows repeat a system row nearly word for
word, starting 0.1–0.9 s after it. The user confirmed they did not speak in
that meeting, so every mic row there is echo.

The issue (#3) framed this as a labeling problem. It is a transcription
problem: the echoed rows must not exist. Relabeling them would leave each
remote line in the transcript twice.

## Intent

When echo cancellation is on, a remote sentence appears once, under the remote
speaker. The user's own speech survives, including when they talk over a
remote participant. Raw audio is kept so the pipeline can be improved and
re-run later.

## Decisions (made with the user)

1. **Acoustic echo cancellation on the mic signal, using the captured system
   audio as the far-end reference.** WebRTC AEC3 is the canceller (see
   "Spike results"). Not plain subtraction: the echo is delayed, filtered by
   speaker and room, and time-varying.
2. **No macOS voice-processing IO** (`setVoiceProcessingEnabled`). It only
   yields processed audio (no raw track), cannot be toggled while the engine
   runs, can conflict with the meeting app's own voice processing, ducks other
   audio, and it is unclear whether it cancels other apps' playback at all.
3. **`mic.mp4` stays raw.** Only audio sent to transcription and other
   analysis is cleaned. `system.mp4`, `audio.mp4` and `mic.mp4` are written
   exactly as today.
4. **A global switch in Settings > Labs, "Echo cancellation".** Off by default,
   like the other Labs features. Off means today's behavior, byte for byte;
   that is what satisfies the issue's "no silent change for headphone users"
   (the spike shows AEC3 still lowers no-echo background noise by about 9 dB,
   so on-by-default is not neutral).
5. **Mic and system transcription stay separate.** Row provenance
   (`source_type`), timestamps, and speaker-label rules work as today; the mic
   simply produces fewer (echo) rows.
6. **macOS first.** Windows gets the same treatment once it qualifies
   separately (binding builds in `build-universal-windows.ps1`,
   `verify-windows-release.mjs` passes, real-meeting check). Until then the
   Labs switch is hidden on Windows (a capability check in
   `lib/labs-features.ts`/`LabsSettings.tsx`, backed by a native `cfg` gate),
   and a Windows build problem does not block the macOS release.
7. **No text-based duplicate filter in the first version.** Add one only if
   real meetings show residual echo rows.
8. **Muting system audio keeps its meaning.** Mute zero-fills system samples at
   capture (`audio/pipeline.rs`, `deliver`), before the ring buffer. The
   canceller does not get a hidden pre-mute reference; while the system track
   is muted, echo of the still-playing call can produce mic rows again.
   Accepted for this version.

## Calls made by the designer (check these)

- **Post-call consumers use a cleaned mic too.** Live transcription and live
  Pyannote speaker matching (`audio/transcription/worker.rs` →
  `diarization::online::assign_speaker`) see cleaned audio automatically. The
  post-call paths do not: `diarize_dual_tracks` and `identify_dual_track_users`
  (`diarization/mod.rs`), "Learn voice" `voice_profiles::meeting_share`, and
  retranscription (`audio/retranscription.rs`, `find_retranscription_sources`)
  all read raw `mic.mp4`. In a meeting where the user never spoke, raw
  `mic.mp4` holds only echo, which can form exactly one mic cluster; rule 1 in
  LOCAL_MULTI_SPEAKER.md ("one mic cluster: it is the user; enrollment is
  allowed") would then enroll a remote voice as "You". The issue forbids that.
  So: when echo cancellation applies to a meeting (see next point), every
  post-call reader of `mic.mp4` goes through one shared helper that produces
  the cleaned mic from `mic.mp4` + `system.mp4`. It is a derived temporary
  file or buffer; it never replaces `mic.mp4`.
- **Which setting a meeting follows.** The flag is snapshotted at recording
  start and written to the meeting's `metadata.json` (e.g.
  `"echo_cancellation": true`). Identify Speakers and Learn voice follow the
  meeting's recorded flag, so labels are computed from the same audio that
  produced the rows. Retranscription follows the *current* setting (it
  replaces the rows anyway) and updates the recorded flag. Meetings without the
  field were recorded without AEC.
- **The flag takes effect at the next recording.** Toggling it mid-recording
  does not change the running pipeline.
- **The flag persists natively**, following `parakeet_engine/labs.rs` (file in
  `install_data_root`, `get_`/`set_` Tauri commands, mirrored in
  `lib/labs-features.ts` and `LabsSettings.tsx`), so the pipeline worker never
  depends on the WebView.
- **No rows are deleted by this feature.** Echo rows are simply not created
  live. Retranscription replaces rows as it already does. Identify Speakers
  stays labels-only.
- **When system capture is disabled for the recording, AEC is skipped** and the
  raw mic goes to VAD. A *muted* system track is not special-cased: AEC keeps
  running on its zero reference, live and post-call alike, because
  `system.mp4` holds the same zeros. That keeps live and post-call behavior
  identical without recording mute spans.
- **"No remote voice enrolled as You" is measured, not a committed fixture.**
  Run Identify Speakers with the flag on against the private sample meeting
  locally and report the result; cover the rule with a synthetic test.
  Add an extra enrollment guard (e.g. reject mic clusters that match a system
  cluster) only if real meetings show residue forming a cluster.

## How it fits the live pipeline

`AudioPipeline::run` pulls aligned 50 ms windows from `AudioMixerRingBuffer`
(`extract_window` → `(mic_window, sys_window)`), feeds each to its own VAD
(`emit_source_speech`), then sends both raw windows to
`recording_sender_for_mixed` (STEP 4), which is the only writer of
`mic.mp4`/`system.mp4` (flush path at the end of `run` included). The
canceller goes between `extract_window` and the mic `emit_source_speech`:

```text
extract_window ─▶ (mic_window, sys_window)
   sys_window ─▶ AEC far-end (reverse stream) ─┐
   mic_window ─▶ AEC near-end ─▶ cleaned mic ──┴▶ mic VAD ─▶ transcription
   sys_window ────────────────────────────────────▶ system VAD ─▶ transcription
   raw mic_window, sys_window ─▶ mic.mp4, system.mp4, audio.mp4 (unchanged)
```

Constraints:

- Runs on the pipeline worker, never in the capture callback. AEC3 works in
  10 ms frames; 50 ms windows split evenly. The pipeline's sample rate must be
  one AEC3 accepts (16/32/48 kHz); resample around it if not.
- Because the saved tracks come from the same windows, running AEC on the
  saved files with zero added shift reproduces the live alignment. The spike
  did exactly that on the sample meeting, and it worked.
- System gain (`apply_system_gain`, user gain plus peak limiting) is applied
  before the ring buffer. The limiter is nonlinear; the builder should check
  whether the far-end reference should be taken before gain, and decide.
- Mixer continuity events (padding/discarding in `MixerContinuity`,
  `needs_timeline_reset`, pause/resume) need a defined rule: either keep the
  canceller's state or reset it. Resetting costs a few hundred ms of
  reconvergence during which echo leaks; that is acceptable.
- One canceller instance per recording, created at start and dropped at
  shutdown by the pipeline that owns it. No global state.

## Spike results (throwaway, 2026-12-04)

Scripts and audio lived in the session scratchpad, not the repo. AEC3 was run
through livekit's Python bindings (`rtc.AudioProcessingModule`, echo
cancellation only), and transcription used the app's
`ggml-nb-whisper-large-q5_0` with a crude energy gate standing in for VAD.

1. **Sample meeting (echo only, user silent).** AEC3 with default settings and
   no added shift: echo reduced by 10–60 dB over echo-only stretches. Raw mic
   transcribed to ~30 lines of remote speech; cleaned mic to none at the usual
   gate (one stray "Nei." at a much lower gate).
2. **Controlled test.** 60 s of the sample meeting's system track played
   through the MacBook speakers while recording the C920; the user spoke into
   gaps and over remote speech ("Dette er en prøve", "En, to, tre", "Tre, to,
   én"). With the reference aligned: all remote lines removed, overall level
   −15 dB, the user's lines kept, including speech overlapping remote "Hallo!"
   and "Skal han…?".
3. **Alignment sensitivity.** When the reference arrived 88 ms *after* the
   echo (a fault of the test rig, not the app), AEC3 removed ~1 dB, i.e.
   nothing. The far end must reach the canceller before its echo appears on
   the mic.

Measured echo lag in the sample meeting drifted from about 65 to 194 ms within
one meeting. (The 0.1–0.9 s offsets between duplicate rows are Whisper row
timings, not acoustic delay.)

## Risks for the builder to address

- **Rust binding (gating first task).** The spike used livekit's Python FFI.
  Choose how the app links AEC3 (e.g. the `webrtc-audio-processing` crate,
  which builds the C++ library, or a prebuilt such as livekit's `webrtc-sys`)
  and prove it builds in the macOS release build before any pipeline work.
  The Windows build (`frontend/scripts/build-universal-windows.ps1`,
  `node frontend/scripts/verify-windows-release.mjs`) is a parallel track; it
  must not break, so if the binding is macOS-only for now it is gated out of
  the Windows build.
- **Negative or large delay.** A system tap with more latency than the mic
  (the 88 ms case) or high-latency outputs such as Bluetooth headsets/speakers
  must be checked against AEC3's delay search range. If live alignment can put
  the reference late, delay the mic path by a fixed margin before AEC.
- **Detecting failure.** Log a periodic, cheap AEC health line (e.g. echo
  return loss enhancement or AEC3's own delay estimate) so a bad alignment
  shows up in diagnostics instead of as silent echo.
- **Double-talk.** AEC3's suppressor can attenuate the local voice while a
  remote person talks. The controlled test kept the user's speech, but one test
  is thin.

## Acceptance

- **Synthetic Rust tests** for the AEC stage: a delayed, filtered copy of a
  far-end signal mixed into the mic, plus an independent local signal. Assert
  echo reduction of at least a chosen dB, local signal is attenuated by at most
  15 dB during double-talk (attenuated, not erased), and with no echo the
  output stays within a stated bound of the input. Also: setting off is a
  passthrough; system capture off skips AEC.
- **Real-speech check (ignored test):** Microsoft AEC-Challenge synthetic
  clips (github.com/microsoft/AEC-Challenge, `datasets/synthetic`, fileids 25,
  43, 45, 111, 112, 134, 154, 162; downloaded locally, never committed). On
  2026-12-04, an earlier Python spike with livekit's default AEC3 measured: double-talk near-end retention −5.6 to
  −13.4 dB, near-end-alone −1.3 to −3.6 dB, echo reduction 9–32 dB; Whisper
  large-v3 still transcribed the near-end speech after AEC3 (on clip 111 the
  raw mic transcribed only the far end). A 6 dB double-talk bound is not
  achievable with AEC3 at these signal-to-echo ratios (−7 to +8 dB). The Rust ignored test `aec_challenge_double_talk_clips` (best-lag projection) measured retention −2.5 to −6.9 dB and ERLE 11.1–33.3 dB.
- **Post-call helper tests:** with the flag on, diarization/enrollment/Learn
  voice/retranscription read the cleaned mic and `mic.mp4` is unchanged on
  disk; with the flag off or absent in `metadata.json`, they read raw.
- **Real meetings (macOS):** one on laptop speakers and one on headphones, both
  with the flag on. Report echo rows removed versus a run with the flag off,
  any lost local speech, that the headphone meeting is unaffected, and the
  Identify Speakers enrollment result on the sample echo-only meeting. Model-
  or audio-dependent tests stay ignored by default; report whether they ran.
- **Windows:** the switch is not offered, and the Windows build and
  `verify-windows-release.mjs` still pass.
- **Docs:** update `docs/LOCAL_MULTI_SPEAKER.md` (replace the "Echo … is not
  handled" limit), `docs/DEVELOPMENT_MAP.md` (pipeline data flow, post-call
  mic source), and `docs/LABS_MACWHISPER_FEATURES.md` (Labs switch list).

## Non-goals

- Removing echo rows from meetings recorded before this feature, except by
  retranscribing them with the flag on.
- Platform voice processing (macOS VPIO, Windows communications AEC).
- Cancelling echo while the system track is muted (decision 8).
- Windows in the first release (decision 6).
- Live Nemotron mic diarization (#2) and carrying merges over reruns (#5).
- Noise suppression or automatic gain control; only echo cancellation is
  enabled in the processing module.

## Left to the builder

AEC binding choice, the far-end tap point relative to system gain, the reset
rule for continuity events, the exact health metric and log cadence, the
helper's caching (temporary file vs. in-memory), and test thresholds.
