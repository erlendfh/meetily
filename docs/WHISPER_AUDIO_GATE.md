# Whisper digital near-silence gate

## Behavior and ownership

The Whisper upgrade alone still produced text from near-silent microphone
audio. `whisper_engine/audio_gate.rs` now supplies
`has_transcribable_energy(&[f32]) -> bool`, called by both
`transcribe_audio_with_confidence` and `transcribe_audio` after the existing
model-availability check and before tokenization or native inference.

Whisper receives normalized 16 kHz mono samples. The gate checks 480-sample
(30 ms) windows, including an incomplete final window, and accepts the entire
turn when any window's mean-square power reaches `1e-7` (-70 dBFS RMS). Empty
or entirely sub-floor input returns empty text. The confidence-returning method
returns 0 confidence and preserves its existing duration-derived partial flag.
A missing model still reports its original error, even for silence.

The helper allocates nothing, uses f64 power accumulation, and never modifies
samples. It runs in transcription, not capture callbacks. Accepted turns retain
their complete samples and original timing; source provenance and speaker labels
are unchanged. VAD, AEC, queues, recording/playback files, other ASR engines, and
the existing post-call pipeline filters are unchanged. The gate is always active
and independent of the Labs switch controlling upstream's no-speech probability
threshold. It uses neither recognized words nor the legacy text-length
confidence, so legitimate short replies are not blacklisted.

This is a conservative digital near-silence floor, not a general noise filter
or voice detector. Louder noise or echo can still reach the decoder, and speech
entirely below the floor is rejected. Short windows prevent an otherwise quiet
word from being averaged away by a long pause.

## Verification

Four pure tests cover empty/zero/nonzero near-silence, signals above and below
the floor in both polarities, a below-floor RMS signal with a higher peak, a
20 ms quiet word crossing a window boundary within 20 seconds of silence, and
incomplete/short final windows. A model-free test checks both methods retain
the missing-model error. The opt-in real-model replay also checks zero returned
confidence on rejected input and both short/long duration-derived partial flags.

The real-model cases use the installed Norwegian nb-whisper-large-q5_0 model
and float32 16 kHz WAVs outside the repository: the two reported microphone
excerpts, two normal microphone speech excerpts, a short Norwegian reply, one
system speech excerpt, microphone/system speech each attenuated by 40 dB, and
synthetic silence of two and sixteen seconds. Every case runs through both
production decode methods. The gate qualification does not reconstruct the
exact original AEC/VAD buffers or exercise physical capture, queueing and UI.
The existing strict no-speech setting (0.45) was enabled; the replay reads it
without changing native preferences.

Before the gate, Metal passed all 12 speech expectations and failed all six
silence expectations (the longer synthetic silence case was added afterward).
With the gate, **CPU and Metal each passed all 20/20 expectations**, including
both reported false turns, normal/quiet microphone and system speech, and the
short reply. Short and long skipped inputs also retained their partial flags
and returned zero confidence. The full native library suite passed **499
tests**, with **11 opt-in tests ignored**. The real-model tests described here
were run separately and actually passed; their results are not inferred from
that ordinary suite pass.

The Apple Silicon optimized executable build passed with
`cargo build -p meetily --release --features custom-protocol --locked --target aarch64-apple-darwin`.
The macOS linked-library check passed: the resulting executable loads only
system/bundled libraries. This uses the existing frontend output and is a
local native build, not an installer or installed desktop smoke test.

Use the ignored `real_model_silence_and_speech_replay` test and environment
manifest described in [the upgrade qualification](WHISPER_UPGRADE_2026_12.md).
Run with `--ignored --nocapture --test-threads=1`; set `MEETILY_WHISPER_GPU=1`
for production-selected GPU settings. Ordinary native suite passes do not imply
this real-model test ran. Keep fixtures/manifests and native logs outside git.

Windows/Linux GPU runtimes and physical microphone/system capture remain
unqualified by these checks. No existing transcript is rewritten and no app is
installed or published by this change.
