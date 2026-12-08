# Labs: MacWhisper roadmap features 1, 3, 7, 8, 12

This note reviews the proposed architecture in
`H:/opencode/meetily/CHANGES_0.2.17_AND_MACWHISPER_ROADMAP.md` against this
branch. The attachment is a roadmap and historical inventory, not an
implementation specification or proof that a feature is present in a release.
The current branch already has per-app capture, live/post-call speaker editing,
VAD silence rejection, some Whisper repetition guards, a local-user voiceprint,
recording-relative transcript turn times, and process-based meeting prompts.

## Where each feature lives in the app

All switches are in Settings > Labs, and each feature also shows where it is
used:

- Meeting automation: a switch in Settings > Meeting detection as well. A
  notice says when a call starts a recording (with an option to keep it going
  after the call) and when the call's end stops it. The stop runs the
  recorder's normal stop and save from any page, without reloading.
- Audio and transcript seeking: the meeting player shows the waveform instead
  of a plain track and adds 0.5× and 0.75×. Seeking from a line's timestamp
  and following playback work without Labs.
- Named voice profiles: a Voice panel on each contact's page learns a voice
  from all their recent meetings (up to twelve), updates it the same way so new
  meetings count, or forgets it; the speaker card on a meeting page adds that
  meeting's audio (Remember voice, or Update voice once one exists). A profile
  keeps each meeting's share, so learning from a meeting again replaces its
  share instead of counting it twice; profiles saved before shares were kept
  count as one earlier share. Renaming, merging or deleting a contact updates,
  combines or removes their voice.
- Whisper silence guard and Parakeet GPU: tagged on the engine they change in
  Settings > Transcription.
- Echo cancellation (macOS only, off by default): a switch in Settings > Labs
  that takes effect at the next recording. See "Echo cancellation" below.
- Clean transcript: a Clean/Verbatim switch in the meeting player. With Labs
  off the transcript still hides simple fillers, as before.

## Feature 1: meeting automation

`meeting_detection.rs` now includes packaged Teams microphone/camera leases and
Windows browser meeting window titles alongside the existing process and
NonPackaged lease checks. Blocking scans run in `spawn_blocking`, and a monitor
generation prevents duplicate loops after settings changes. The detector emits
`meeting-detected` with `active_media` and `meeting-ended` after 45 seconds of
missing signals. Labs auto-start acts only on an active Windows media lease;
process-only detection still prompts. The frontend stores ownership only after
a successful start and runs the usual stop/save workflow only for an owned
recording. Enabling Labs meeting automation also enables the existing Detection
monitor; switching Labs off leaves ordinary detection prompts available.

Windows [#76](https://github.com/TylerBuza/Meetily-ActuallyFree/issues/76):
the ignore list applies to active mic/camera holders as well as running processes.
For example, add `lghub` to Ignored apps if G HUB holds the microphone continuously.
If Windows then reports no eligible holders, a running Teams can prompt, but
cannot auto-start recording. If Windows explicitly reports Teams holding the
device, automation can act. An unrelated, non-ignored holder still suppresses
process-only prompts. The native regression uses synthetic process/lease
snapshots, not a physical Teams call or a change to Windows privacy settings.

The plan's proposal to bind the detected PID directly to per-app capture is not
used. Browser PIDs can contain unrelated tabs, and process capture settings are
independently selected by the user. The detector does not yet meter WASAPI
sessions or distinguish a muted live call from an idle app with an open media
lease. macOS and Linux have no active-media automation signal here. A detection
event is not proof a meeting is underway; users should test the Labs action
against their conferencing apps before relying on it.

## Feature 3: audio and transcript seeking

`get_meeting_playback_audio` resolves the saved mixed audio for a meeting.
The asset protocol streams it to an HTML audio element, while a worker streams
8 kHz mono PCM through FFmpeg to compute one approximate peak per second.
One worker owns waveform extraction at a time; additional requests report busy.
The UI tracks recording-relative seconds, seeks from a transcript turn
timestamp or the waveform, highlights the active turn, and supports 0.5–2× playback. The
virtualized transcript keeps turns separate while seeking, since merging them
would erase individual seek positions.

The roadmap's `TokenData` claim does not apply to the current persisted data:
transcript turns have start/end seconds, but no verified per-word timings.
The UI therefore seeks/highlights turns, never invents word offsets. Waveform
extraction is on demand and may take time for a long recording; its peak history
is bounded to 24 hours. No word-level karaoke claim is made.

Windows issue #43: `audio/waveform.rs::extract_peaks` launches FFmpeg with
`CREATE_NO_WINDOW`, matching the other audio decoding paths. Waveform requests
from the meeting player can spawn this process; a title update itself does not.
The launch flag preserves the piped PCM output and existing worker ownership.
Verification uses the native waveform unit test and Windows compilation; the
unit test checks peak binning, not visible console behavior. Installed-GUI
verification still requires opening an uncached waveform on Windows.

## Feature 7: named voice profiles

The existing `voiceprint.rs` belongs to the microphone user only. New
`voice_profiles.rs` stores opt-in WeSpeaker post-LDA embeddings for explicitly
named people, keyed by the existing `people` and `person_speakers` identity.
Enrollment uses the separate system track and, from each meeting, up to twenty
non-overlapping 2–15 second turns bearing that person's saved speaker label,
spread across the meeting. A voice keeps a share per meeting (up to twelve) and
is the mean of all their turns; it requires at least two successful embeddings. The model runs on a blocking worker; capture
does no inference. Profiles are saved in local app data, can be listed and
deleted in Labs, and matching is disabled by default.

On a future Pyannote live session, the remote centroid must clear cosine 0.80
and exceed the next profile by 0.08 before a name is assigned. For Nemotron
live sessions, a separate WeSpeaker matcher compares 2–15 second system-audio
speech turns on the transcription worker and caches a verified name for that
meeting-local channel. Nemotron still owns diarization; its channel number is
never treated as identity. Post-call diarization with either engine compares
at least two clean system-track turns per remote channel against the profiles.
Post-call transcription alone does not run this matching pass. The microphone
still labels `You`. The person link is persisted with the transcript when a
profile name is used. Profiles are a consent-based convenience, not verified
identity. Enrollment and matching need clean turns, a separate system track,
and the WeSpeaker model. Short, overlapping, or uncertain turns stay unnamed.
Profile changes take effect next call for live matching and the next post-call
diarization pass for an existing recording.

Live manual names now create person links when the meeting is saved. For older
meetings whose transcript has a name but lacks that link, enrollment repairs the
link using the saved label. Only generic labels prompt the user to name the
speaker; a named label missing from the saved transcript reports that condition.

## Feature 8: Whisper silence guard

The branch uses VAD, repetition cleanup, Whisper `set_logprob_thold(-1.0)`,
entropy threshold 2.4, and no-speech threshold 0.55. Labs persists a stricter
no-speech threshold of 0.45, read atomically by both Whisper decode entry points.
The former whisper-rs 0.13.2 dependency bundled whisper.cpp 1.7.1, which did not
implement that threshold. The pinned whisper-rs 0.16.0 / whisper-rs-sys 0.15.0
upgrade bundles whisper.cpp 1.8.3, where rejection requires **both** a high
no-speech probability and decoder average log probability below -1.0.

The upgrade alone still produces text on recorded near-silence with the
Norwegian model; lowering only the no-speech threshold cannot reject an output
whose decoder log probability exceeds -1.0. The saved confidence remains a
legacy text-length estimate, not model confidence, and must not be used to gate
short replies. The worker still rejects exact-zero chunks after VAD; both
Whisper decoder entry points now also reject digital near-silence using a
shared -70 dBFS RMS floor over 30 ms windows. This conservative acoustic guard
is always active, independently of the Labs no-speech switch. A qualifying
window keeps the entire turn, including quiet words and surrounding pauses.
The post-call retranscription pipeline retains its separate RMS/peak prefilter
before calling the same decoder. Direct decoder replay exercises the new
decoder gate, not those pipeline filters.
See [Whisper upgrade qualification](WHISPER_UPGRADE_2026_12.md) for test commands,
real-model results, and remaining limits; the subsequent
[Whisper audio gate](WHISPER_AUDIO_GATE.md) documents the acoustic fix and its
qualification. No phrase blacklist is introduced. The plan's
`compression_ratio_threshold` call is not available in the pinned whisper-rs API.

## Feature 12: clean transcript view

The virtualized view previously stripped some filler words unconditionally.
Labs now provides a reversible clean/verbatim display switch. It removes a
small set of English hesitations and immediate repetitions, then repairs basic
spacing/capitalization. The saved transcript text, speaker, and start/end
times stay verbatim. New summaries use the derived clean text when this Labs
setting is enabled; export paths continue to use the saved raw text. The clean
version is derived at use time, so it does not suppress acoustic tokens,
alter words in other languages, or claim a second timestamp track. More
aggressive phrase removal and LLM rewriting would risk changing meaning.

The default `tidy` renderer and Labs `clean` transform both preserve `er`.
It is the Norwegian verb “is/are”, even though English uses it as a hesitation.
Removing it made “Dette er en prøve” display as “Dette en prøve”; focusing the
editor exposed the intact saved text. The shared renderer now retains it in
all modes. `tests/labs.test.ts` and `tests/transcript-editing/view.test.tsx`
cover Norwegian sentences and focus/blur without issuing a text-save operation.
This is a display/derived-summary correction; saved transcription and timing
are untouched. Existing summaries require explicit regeneration if their input
had already lost the word through cleanup.

## Echo cancellation

Status: implemented and unit-tested. Not qualified on real meetings. Not
installed or published as a release. Design and measurements:
`docs/superpowers/specs/2026-12-04-echo-cancellation-design.md` (tracks
erlendfh/meetily#3).

Without headphones the microphone hears remote participants through the
speakers, so the mic track repeats their words. The Labs switch removes that
echo from the microphone before it is transcribed, and from the mixed playback
file (`audio.mp4`), where the remote voice would otherwise play twice.

Data flow:

- Live: `audio/pipeline.rs` runs `EchoCanceller` (WebRTC AEC3 through
  `webrtc-audio-processing` 2.1, `audio/echo_cancel/mod.rs`) on each aligned mic
  window with the matching system window as far end, between `extract_window`
  and mic VAD (`mic_for_vad`; no copy when off). The same cleaned window goes
  into the playback mix (`ProfessionalAudioMixer::mix_window`); the saved
  `mic.mp4` and `system.mp4` stay raw. A health line is logged every 60 s of
  pipeline time. `metadata.json` gets `"echo_cancellation"` and
  `"playback_echo_cancelled"` when recording starts (`recording_saver.rs`,
  `recording_manager.rs`). The canceller exists only when system audio is
  recorded (`canceller_for_recording`).
- Post call: `audio/echo_cancel/offline.rs` (`meeting_echo_cancellation`,
  `cancel_echo_samples`, `write_cleaned_mic_wav`) rebuilds a cleaned mic from
  the raw tracks into a temp WAV. Identify Speakers (dual-track branch) and
  Learn voice follow the meeting's recorded flag, not the current setting.
  Retranscription follows the current setting and rewrites the flag. Details
  and failure rules: [LOCAL_MULTI_SPEAKER.md](LOCAL_MULTI_SPEAKER.md).
- Playback rebuild: `audio/echo_cancel/playback.rs`. After a retranscription
  commits with the setting on, `playback_rebuild_needed` checks for `mic.mp4`,
  `system.mp4` and `audio.mp4` and that `"playback_echo_cancelled"` is not
  `true`; `rebuild_playback` then decodes both raw tracks at their native rate,
  cancels, mixes in the live 50 ms windows (`MIX_WINDOW_MS`), encodes AAC to a
  temp file and renames it over `audio.mp4`. Only then is the flag set. A
  failure is logged and leaves the old file and flag; the next retranscription
  retries from the raw tracks. The separate flag is needed because
  `"echo_cancellation"` describes the transcript and follows the setting.
  Turning the setting off never reverts playback to a raw mix.
  `useMeetingAudio` reloads the player on `retranscription-complete` for the
  open meeting.
- Settings: `audio/echo_cancel/labs.rs` (`get/set_echo_cancellation_enabled`),
  `labsFeatureVisible` in `frontend/src/lib/labs.ts`, row in `LabsSettings.tsx`.
  The switch is shown on macOS only; other platforms get a stub canceller.

Tests: `cargo test -p meetily --lib echo_cancel` (delayed filtered echo
cancelled, local speech kept in double talk, zero reference passes through,
partial tail, unsupported rate, offline flag parsing and round trip), plus
`pipeline` and `retranscription` filters (the pipeline test checks the live
mix equals the cleaned-mic mix; `echo_cancel::playback` covers the rebuild
decision, the flag, and at least 10 dB less echo in a rebuilt synthetic mix);
Bun `tests/labs-echo-cancellation.test.ts`. The ignored
`rebuild_playback_on_meeting_copy` test runs the real decode/encode path on a
copy of a meeting (`MEETING_DIR`, optional `PLAYBACK_OUT`): a 147 s recording
rebuilt in about 12 s with duration within 20 ms.
The ignored `aec_challenge_double_talk_clips` test runs real speech from the
Microsoft AEC-Challenge synthetic clips (set `AEC_CHALLENGE_DIR`; clips are not
committed). Measured by that Rust test (best-lag projection): ERLE 11.1 to
33.3 dB and near-end retention -2.5 to -6.9 dB. An earlier Python spike with
livekit's AEC3 on the same clips measured double-talk near-end retention of
-5.6 to -13.4 dB and echo reduction of 9 to 32 dB. The synthetic harmonic test
stays under its 15 dB bound. These are clips, not meetings.

Remaining limits:

- Muting system audio re-admits echo: the canceller then runs on a zero
  reference while the speakers may still play.
- Windows is not offered.
- Real-meeting qualification is pending: laptop speakers versus headphones,
  and Identify Speakers enrollment on an echo-only meeting.
- Quiet words over a remote talker can be attenuated (see the measurements
  above; they are clips, not meetings).
- Retranscription cleans the mic only when both `mic.mp4` and `system.mp4`
  exist, rewrites the flag to whether it actually cleaned, and aborts with rows
  untouched if echo cancellation fails.
- The health log's AEC3 erle and delay estimates are rough indicators: a
  synthetic 63.9 dB cancellation read 0.18 dB erle, and 16 ms against an
  injected 60 ms delay.
- Qualification check: echo leakage during loud passages with system gain at
  1.0 and above. The far-end reference is taken after `apply_system_gain`,
  whose limiter scales whole chunks.
- Qualification check: try AEC3 with its high-pass filter enabled and compare.
- The Windows build and `verify-windows-release.mjs` have not been run for this
  branch.
- Meetings recorded with the switch off are never cleaned after the fact by
  Identify Speakers or Learn voice; only retranscription applies the current
  setting.
- Building on macOS needs meson (see DEVELOPMENT_MAP.md).
- Cleaned playback carries the canceller's double-talk attenuation of the
  local voice and an unconverged first second or so. The raw tracks are kept,
  but no UI restores a raw mix.
- Each rebuild re-encodes `audio.mp4` from the raw tracks (one AAC
  generation, not cumulative).

## Verification and release status

Verification performed on this branch: Next production build, native CPU
`cargo check`, the voice-profile matcher unit test, CUDA native release compile,
and NSIS packaging passed. The CUDA executable imports bundled CUDA 13 cuBLAS,
and the installer SHA-256 matches `dist-labs-cuda-test/SHA256SUMS.txt`.
Earlier targeted meeting detection and waveform tests and frontend Labs tests
also passed before this follow-up. The installed model directory contains the
v3 INT8 ONNX encoder/decoder. An explicitly run ignored DirectML test with
that model and synthetic silence recorded 2,020 encoder node events on
DirectML and 479 on CPU. This establishes mixed-provider execution, not a
real-speech speedup or accuracy result. Real-call qualification remains open.
The installer built with
`frontend/scripts/build-labs-test-windows.ps1` produces an unsigned CPU installer
under `dist-labs-test/`; `-Cuda` produces an unsigned RTX 50-series-capable
Whisper CUDA installer under `dist-labs-cuda-test/`. Both use the same Labs app
identity so an upgrade can retain install-local profiles, models, and meetings.
Nemotron continues using DirectML independently of Whisper's CUDA backend.
The additional Labs Parakeet GPU switch uses DirectML for Parakeet's encoder
while keeping its decoder and preprocessor on CPU. Changing it reloads the
current Parakeet model and reports initialization failure in Settings; real
speech inference on the RTX 5080 still needs installed-app qualification. The
Local stack view now reports the native DirectML setting rather than a fixed
CPU label; it does not claim all encoder operations run on the GPU. The app's
default is `parakeet-tdt-0.6b-v3-int8` from the verified ONNX export. NVIDIA's
upstream NeMo checkpoint and the linked FastAPI project's FP32 CUDA benchmark
are different runtime and precision configurations.
The universal release build is owned by
`frontend/scripts/build-universal-windows.ps1` and must be checked with
`frontend/scripts/verify-windows-release.mjs` when release packaging is
requested. These checks are separate from real-call qualification. No private
recording or biometric profile belongs in the repository. A locally built
installer is not an installed or published release. The attachment's existing
installer path identifies an older build and must not be presented as
containing these Labs changes.
