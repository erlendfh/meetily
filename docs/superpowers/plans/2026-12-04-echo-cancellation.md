# Echo Cancellation Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** An opt-in Labs switch that runs WebRTC AEC3 on the microphone before transcription (live and post-call), using the system track as reference, so remote speech leaking into the mic stops producing transcript rows, while `mic.mp4` stays raw.

**Architecture:** A small `audio::echo_cancel` module wraps the AEC3 binding behind our own `EchoCanceller` type (macOS only; other platforms get an `Err` constructor). The live pipeline cleans each aligned mic window before mic VAD; the saved tracks keep the raw windows. An offline helper produces a cleaned mic from `mic.mp4` + `system.mp4` for Identify Speakers, Learn voice and retranscription. A per-recording flag in `metadata.json` says which audio produced the rows.

**Tech Stack:** Rust (Tauri 2, tokio), crate `webrtc-audio-processing` 2.x (`bundled`), Next.js/React + Bun tests.

**Spec:** `docs/superpowers/specs/2026-12-04-echo-cancellation-design.md` (read it first; decisions are numbered there).

## Global Constraints

- Work on branch `feat/echo-cancellation`, created from `spec/echo-cancellation`. Commit after every task.
- `mic.mp4`, `system.mp4`, `audio.mp4` contents must not change, flag on or off.
- Flag off (the default) is today's behavior exactly: no canceller is constructed, no extra work on any path.
- Only echo cancellation is enabled in the processing module: no noise suppression, no AGC, no high-pass.
- macOS only. On other targets the switch is hidden, the setter refuses, and `EchoCanceller::new` returns `Err`; the Windows build must still compile.
- Canceller runs on the pipeline worker (`AudioPipeline::run`), never in a capture callback. One instance per recording, owned by `AudioPipeline`.
- Native tests run from `frontend/src-tauri`: `cargo test -p meetily --lib <filter>`. Frontend test files run each in their own `bun test <file>` process (AGENTS.md).
- Sandbox: cargo needs network for new crates; if a download is refused, rerun with `crates.io`, `index.crates.io`, `static.crates.io` as allowed domains. Do not run a Next production build concurrently with native builds.
- Never commit recordings, databases, models, or the scratchpad spike files.
- Keep comments to ownership, units, lifecycle and non-obvious constraints (AGENTS.md).

## Review Focus

1. **Recording without system audio** (`sys_name == "No System Audio"`): no canceller, `metadata.json` has `"echo_cancellation": false`, mic VAD sees raw audio. Test in Task 3.
2. **System muted mid-call** (zero far end): canceller must pass local speech through, not suppress it. Covered by Task 1's zero-far-end test.
3. **Final partial window** from `extract_remaining` (length not a multiple of 10 ms): output length equals input; tail passes through raw. Test in Task 1.
4. **Old meetings** (no `echo_cancellation` key, or no/corrupt `metadata.json`): every post-call path reads raw `mic.mp4`. Test in Task 4.
5. **Canceller construction fails** (unsupported rate, non-macOS): recording proceeds without AEC and metadata says `false`, never `true`. Test in Task 3.

---

### Task 1: AEC3 binding and `EchoCanceller` (gating)

This task decides whether the plan stands. If the crate cannot be built for the macOS release target, stop and report; do not substitute another canceller.

**Files:**
- Modify: `frontend/src-tauri/Cargo.toml` (add under `[target.'cfg(target_os = "macos")'.dependencies]`: `webrtc-audio-processing = { version = "2.1", features = ["bundled"] }`)
- Create: `frontend/src-tauri/src/audio/echo_cancel/mod.rs`
- Modify: `frontend/src-tauri/src/audio/mod.rs` (add `pub mod echo_cancel;`)
- Modify (only if the bundled build needs it): `.github/workflows/build-macos.yml`, `.github/workflows/publish-macos.yml` (install step, e.g. `brew install meson`)

**Interfaces:**
- Produces:
  - `pub struct EchoCanceller` (`Send`; not `Clone`)
  - `impl EchoCanceller { pub fn new(sample_rate: u32) -> anyhow::Result<Self> }`: accepts 16000, 32000, 48000; anything else is `Err`. Non-macOS: always `Err(anyhow!("echo cancellation is macOS-only"))`.
  - `pub fn process(&mut self, mic: &[f32], far_end: &[f32]) -> Vec<f32>`: `mic.len() == far_end.len()` (debug-assert; if they differ in release, return `mic.to_vec()`). Processes whole 10 ms frames: for each frame, render `far_end` frame first, then capture-process the `mic` frame. A trailing partial frame is copied through unprocessed. Output length always equals `mic.len()`. Samples are mono f32 in [-1, 1].
  - `pub fn stats(&self) -> EchoStats` with `pub struct EchoStats { pub erle_db: Option<f64>, pub delay_ms: Option<i32> }` from the crate's statistics.
- Configuration: echo cancellation on; noise suppression, gain control, high-pass off; no fixed stream delay (let AEC3 estimate it).

- [ ] **Step 1: Write the failing tests** in `echo_cancel/mod.rs` (`#[cfg(all(test, target_os = "macos"))] mod tests`). Build signals at 48 kHz, 8 s, deterministic (seeded LCG noise shaped by a 4 Hz on/off envelope to mimic speech bursts):
  - `cancels_delayed_filtered_echo`: `far` = shaped noise; `echo` = `far` delayed 60 ms, convolved with a decaying 3-tap-per-ms impulse response of 20 ms, gain 0.5; `mic = echo`. Feed in 50 ms windows. Over the last 3 s, `10*log10(E(mic)/E(out)) >= 20.0`.
  - `keeps_local_speech_during_double_talk`: same echo, plus `local` (independently seeded shaped noise, gain 0.3) added from 5 s to 8 s. Over 5–8 s, `E(out) >= E(local) * 10^(-6/10)` (local loses at most 6 dB).
  - `zero_far_end_passes_local_through`: `far` all zeros, `mic = local`. Over the last 3 s, output energy within 3 dB of input.
  - `partial_tail_is_passed_through`: `process` on 1000 samples (not a multiple of 480): output length 1000 and `out[960..] == mic[960..]`.
  - `rejects_unsupported_rate`: `EchoCanceller::new(44100).is_err()`.
- [ ] **Step 2: Run** `cargo test -p meetily --lib echo_cancel`. Expected: compile failure (`EchoCanceller` missing).
- [ ] **Step 3: Implement** `EchoCanceller` in `echo_cancel/mod.rs` wrapping `webrtc_audio_processing::Processor` (check the crate's 2.x docs for config/stat names). Non-macOS `cfg` gives a stub with the same API whose `new` returns `Err`.
- [ ] **Step 4: Run** `cargo test -p meetily --lib echo_cancel`. Expected: 5 passed. If a threshold fails, do not loosen it; report the measured values.
- [ ] **Step 5: Prove the release build:** `cargo build --release -p meetily --target aarch64-apple-darwin`, then confirm the binary's minimum macOS version is unchanged versus `main` (`vtool -show-build <binary>` or `otool -l | grep -A3 LC_BUILD_VERSION`; build-macos.yml checks the deployment target). If the bundled build needed a tool (e.g. meson), add the install to both macOS workflows.
- [ ] **Step 6: Commit** `feat(audio): EchoCanceller wrapping WebRTC AEC3 (macOS)`.

### Task 2: Labs switch (native flag and Settings > Labs)

**Files:**
- Create: `frontend/src-tauri/src/audio/echo_cancel/labs.rs` (pattern: `src/parakeet_engine/labs.rs`)
- Modify: `frontend/src-tauri/src/audio/echo_cancel/mod.rs` (`pub mod labs;`)
- Modify: `frontend/src-tauri/src/lib.rs` (register commands next to `parakeet_engine::labs::*`, ~line 700)
- Modify: `frontend/src/lib/labs.ts`, `frontend/src/lib/labs-features.ts`, `frontend/src/components/LabsSettings.tsx`
- Test: `frontend/tests/labs-echo-cancellation.test.ts`

**Interfaces:**
- Produces (Rust):
  - `pub fn enabled() -> bool`: reads `install_data_root()/echo_cancellation_enabled.txt` once (`"true"` → on; missing → off), cached in an `AtomicBool`.
  - `#[tauri::command] pub fn get_echo_cancellation_enabled() -> bool`
  - `#[tauri::command] pub fn set_echo_cancellation_enabled(value: bool) -> Result<(), String>`: on non-macOS with `value == true` returns `Err("Echo cancellation is macOS-only for now".into())`; otherwise persists and updates the cache. No effect on a running recording.
- Produces (TS):
  - `LabsPreferences.echoCancellation: boolean`, default `false`.
  - `syncLabsFromBackend` reads `get_echo_cancellation_enabled`; `setLabsFeature('echoCancellation', v)` calls `set_echo_cancellation_enabled({ value: v })`.
  - `LabsSettings.tsx` feature entry with a new `macOnly?: boolean` field, and `export function labsFeatureVisible(feature: { windowsOnly?: boolean; macOnly?: boolean }, platform: string): boolean`, used by the existing filter at ~line 234.
- Copy (exact). Group "Speech recognition":
  - title `Echo cancellation`
  - description `Remove the call's audio from your microphone before it is transcribed, so people heard through your speakers are not transcribed twice. Your saved recording is not changed. Takes effect from the next recording.`
  - where `Applies to new recordings, Identify speakers and retranscription.`

- [ ] **Step 1: Write the failing test** `labs-echo-cancellation.test.ts`:
  - `defaultLabsPreferences.echoCancellation === false`
  - `labsFeatureVisible({ macOnly: true }, 'macos') === true`, `labsFeatureVisible({ macOnly: true }, 'windows') === false`, `labsFeatureVisible({ windowsOnly: true }, 'macos') === false`, `labsFeatureVisible({}, 'linux') === true`
- [ ] **Step 2: Run** `cd frontend && bun test tests/labs-echo-cancellation.test.ts`. Expected: FAIL.
- [ ] **Step 3: Implement** the TS and Rust pieces above. Use the platform value `LabsSettings.tsx` already gets for `windowsOnly`.
- [ ] **Step 4: Run** the Bun test (PASS), `bun test tests/labs.test.ts` (PASS), and `cargo check -p meetily` from `frontend/src-tauri` (OK).
- [ ] **Step 5: Commit** `feat(labs): echo cancellation switch (macOS)`.

### Task 3: Live pipeline and recording metadata

**Files:**
- Modify: `frontend/src-tauri/src/audio/pipeline.rs` (`AudioPipeline` struct ~1140, `run` STEP 3 ~1505, `flush_remaining_audio` ~1593, `AudioPipelineManager::start` ~1694)
- Modify: `frontend/src-tauri/src/audio/recording_manager.rs` (~95–130)
- Modify: `frontend/src-tauri/src/audio/recording_saver.rs` (`MeetingMetadata` ~38, `initialize_meeting_folder` ~284)
- Modify: `frontend/src-tauri/src/audio/hardware_qualification.rs` (only if `start`'s signature change reaches it; it uses `AudioPipeline::new`, which does not change)

**Interfaces:**
- Consumes: `EchoCanceller::{new, process, stats}` (Task 1), `echo_cancel::labs::enabled()` (Task 2).
- Produces:
  - `pub fn canceller_for_recording(system_enabled: bool, sample_rate: u32) -> Option<EchoCanceller>` in `echo_cancel/mod.rs`: `None` unless `labs::enabled() && system_enabled`; constructor errors are logged with `warn!` and give `None`.
  - `AudioPipeline` field `echo_canceller: Option<EchoCanceller>` (default `None` in `new`), and `fn mic_for_vad(&mut self, mic: &[f32], sys: &[f32]) -> std::borrow::Cow<'_, [f32]>`. Note it borrows `self` mutably, so call sites that also pass `&mut self.mic_vad` must compute the cleaned buffer first (e.g. `let clean = self.mic_for_vad(..).into_owned();`) or make it an associated fn taking `&mut Option<EchoCanceller>`.
  - `AudioPipelineManager::start(..., level_sender, echo_canceller: Option<EchoCanceller>)` (new last parameter), stored on the pipeline before `tokio::spawn`.
  - `MeetingMetadata.echo_cancellation: Option<bool>` with `#[serde(default, skip_serializing_if = "Option::is_none")]`.
  - `RecordingSaver::set_echo_cancellation(&mut self, active: bool)`, called before `pipeline_manager.start`; `initialize_meeting_folder` writes `Some(active)`.
- Behavior:
  - In `recording_manager`, compute `system_enabled = sys_name != "No System Audio"`, call `canceller_for_recording(system_enabled, 48000)`, call `set_echo_cancellation(canceller.is_some())`, then pass the canceller to `start`.
  - All mic `emit_source_speech` calls fed from `extract_window` / `extract_remaining` (in `run` and in `flush_remaining_audio`) receive the cleaned buffer. Everything sent to `recording_sender_for_mixed` (mic, system, mixed) stays the raw windows.
  - The far end is `sys_window` as extracted (after `apply_system_gain`). Muted system audio is zeros and is fed as-is (spec decision 8).
  - Keep canceller state across mixer discontinuities and timeline resets.
  - Every 60 s of pipeline time while a canceller exists, `info!("Echo cancellation: erle={:?}dB delay={:?}ms", ..)` from `stats()`.

- [ ] **Step 1: Write the failing tests** in `pipeline.rs` `mod tests` (macOS-gated where a real canceller is needed), modeled on `timeline_reset_saves_both_pending_source_tails` (~1835):
  - `saved_mic_track_is_raw_with_echo_cancellation`: pipeline with a canceller, feed matching mic/system chunks where mic is a delayed copy of system; collect `tracks_rx` Microphone chunks; their concatenated samples equal the raw mic input exactly.
  - `mic_for_vad_without_canceller_is_identity`: returns `Cow::Borrowed` equal to the input.
  - `mic_for_vad_with_canceller_preserves_length`: output length equals input length (2400 samples, plus a 1000-sample remainder case).
  - In `recording_saver.rs` tests: `metadata_records_echo_cancellation_flag`: after `set_echo_cancellation(false)` and initialization, `metadata.json` contains `"echo_cancellation": false`; after `true`, it contains `true`. Also `metadata_without_flag_deserializes`: a JSON missing the key parses with `echo_cancellation == None`.
  - In `echo_cancel/mod.rs`: `no_canceller_without_system_audio`: `canceller_for_recording(false, 48000).is_none()` even with the flag on (set the cache directly in the test via a `#[cfg(test)]` setter in `labs.rs`); `no_canceller_for_unsupported_rate`: `canceller_for_recording(true, 44100).is_none()`.
- [ ] **Step 2: Run** `cargo test -p meetily --lib pipeline`, then `recording_saver`, then `echo_cancel`. Expected: FAIL (missing items).
- [ ] **Step 3: Implement** the interfaces and behavior above.
- [ ] **Step 4: Run** the same three filters (PASS) and `cargo test -p meetily --lib audio` to catch regressions in the existing pipeline tests (PASS).
- [ ] **Step 5: Commit** `feat(audio): cancel echo on the live mic path; record flag in metadata`.

### Task 4: Offline cleaned mic for Identify Speakers and Learn voice

**Files:**
- Create: `frontend/src-tauri/src/audio/echo_cancel/offline.rs`
- Modify: `frontend/src-tauri/src/diarization/mod.rs` (make `ensure_wav` `pub(crate)`; dual-track branch ~1325–1360)
- Modify: `frontend/src-tauri/src/diarization/voice_profiles.rs` (`meeting_share` ~528–547)

**Interfaces:**
- Consumes: `EchoCanceller` (Task 1), `diarization::dsp::read_wav(path) -> Result<(Vec<f32>, u32)>`, `diarization::ensure_wav(path) -> Result<(PathBuf, bool /*temp*/)>` (16 kHz mono).
- Produces (in `offline.rs`):
  - `pub fn meeting_echo_cancellation(folder: &Path) -> bool`: `true` only if `folder/metadata.json` parses and has `"echo_cancellation": true`; any error or a missing key → `false`.
  - `pub fn cancel_echo_samples(mic: &[f32], system: &[f32], sample_rate: u32) -> anyhow::Result<Vec<f32>>`: shorter input zero-padded to the longer length, processed in 10 ms frames; output length = `mic.len()`.
  - `pub fn write_cleaned_mic_wav(mic_wav: &Path, system_wav: &Path) -> anyhow::Result<PathBuf>`: reads both with `read_wav` (rates must match), cancels, writes a 16-bit PCM mono WAV to a unique file in `std::env::temp_dir()` (naming like `ensure_wav`'s `meetily-diarize-…`), and returns it. The caller deletes it.
- Behavior:
  - Identify Speakers: after both `ensure_wav` calls succeed, if `meeting_echo_cancellation(folder)`, replace `mic_wav` with `write_cleaned_mic_wav(&mic_wav, &system_wav)?` (delete the old temp mic WAV if it was temp; the cleaned one is always temp). The recorded flag decides, not the current setting (spec).
  - Learn voice: when `learn_track == SourceTrack::Mic` and the folder's flag is on, embed from a cleaned temp WAV built from `mic.mp4` + `system.mp4` (via `ensure_wav` on both), deleted after `embed_turns`. A missing `system.mp4` with the flag on is an error with message `This meeting's microphone audio needs the call audio to remove echo, but system.mp4 is missing.`. The system track is never cleaned.

- [ ] **Step 1: Write the failing tests** in `offline.rs`:
  - `flag_missing_or_unreadable_is_false`: no `metadata.json` → false; `{}` → false; invalid JSON → false; `{"echo_cancellation": true}` → true.
  - `cleaned_wav_round_trips` (macOS): write two 16 kHz WAVs (mic = delayed copy of system plus nothing else), call `write_cleaned_mic_wav`, `read_wav` the result: same length and rate as the mic, energy at least 10 dB below the input over the last half; input files byte-identical to before.
  - `mismatched_rates_error`: 16 kHz mic + 48 kHz system → `Err`.
- [ ] **Step 2: Run** `cargo test -p meetily --lib echo_cancel::offline`. Expected: FAIL.
- [ ] **Step 3: Implement** `offline.rs` and wire both consumers.
- [ ] **Step 4: Run** `cargo test -p meetily --lib echo_cancel` and `cargo test -p meetily --lib diarization` and `cargo test -p meetily --lib voice_profiles`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(diarization): identify speakers and learn voice from the echo-cancelled mic`.

### Task 5: Retranscription follows the current setting

**Files:**
- Modify: `frontend/src-tauri/src/audio/retranscription.rs` (`find_retranscription_sources` ~199, decode loop ~386–400, `write_retranscription_metadata` ~1008)

**Interfaces:**
- Consumes: `labs::enabled()` (Task 2), `offline::cancel_echo_samples` (Task 4), `decode_audio_file`, `DecodedAudio::to_whisper_format` (16 kHz mono).
- Produces:
  - `RetranscriptionSource` gains `echo_reference: Option<PathBuf>`: `Some(system_path)` for the mic source when the flag is on now and both files exist, else `None`. Build it via `find_retranscription_sources(folder, fallback, echo_cancellation: bool)`.
  - In the decode loop, when `echo_reference` is `Some`, decode it too, convert both with `to_whisper_format`, and replace `audio_samples` with `cancel_echo_samples(&mic, &system, 16000)?` (on a blocking task). An error fails the retranscription with its message; it does not silently fall back to raw (AGENTS.md: report the failure).
  - `write_retranscription_metadata` gains `echo_cancellation: bool` and sets the key to that value, preserving other fields. It is `true` only if the mic source was actually cleaned.

- [ ] **Step 1: Write the failing tests** in `retranscription.rs` `mod tests`, next to `dual_track_sources_preserve_deterministic_speaker_hints`:
  - `echo_reference_only_for_mic_when_enabled`: with both files and `true` → mic has `Some(system.mp4)`, system has `None`; with `false` → both `None`; with only `mic.mp4` and `true` → mixed fallback with `None`.
  - Extend `retranscription_repairs_duration_and_preserves_metadata` (or add `retranscription_metadata_records_echo_flag`): after writing with `true`, the key is `true` and the existing fields are preserved; with `false`, it is `false`.
- [ ] **Step 2: Run** `cargo test -p meetily --lib retranscription`. Expected: FAIL.
- [ ] **Step 3: Implement** the interfaces above.
- [ ] **Step 4: Run** `cargo test -p meetily --lib retranscription`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(retranscription): cancel mic echo when the Labs switch is on`.

### Task 6: Documentation and verification report

**Files:**
- Modify: `docs/LOCAL_MULTI_SPEAKER.md` (replace the "Echo … is not handled" limit with a pointer to the new note and the post-call cleaned-mic rule)
- Modify: `docs/DEVELOPMENT_MAP.md` (pipeline diagram: AEC between `extract_window` and mic VAD; post-call mic source; test filters `echo_cancel`, `pipeline`, `retranscription`, and the Bun file)
- Modify: `docs/LABS_MACWHISPER_FEATURES.md` (switch list and where it lives)
- Modify: `docs/superpowers/specs/2026-12-04-echo-cancellation-design.md` (Status line: implemented, unit-tested, not qualified on real meetings, not released)

- [ ] **Step 1: Update the docs** with data flow, interfaces, test coverage and remaining limits (mute re-admits echo; Windows not offered; real-meeting qualification pending).
- [ ] **Step 2: Run the full native suite** `cargo test -p meetily --lib -- --test-threads=1` from `frontend/src-tauri`. Expected: PASS. Then each touched Bun file separately. Expected: PASS.
- [ ] **Step 3: Commit** `docs: echo cancellation data flow, Labs switch and limits (#3)`.
- [ ] **Step 4: Report** what ran, what was ignored (model/audio-dependent tests), and that the real-meeting qualification (laptop speakers versus headphones; Identify Speakers enrollment on the private "Sample meeting with echo") is still for the user to run on an installed build.
