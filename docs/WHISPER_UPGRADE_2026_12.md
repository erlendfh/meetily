# Whisper upgrade and silence qualification — December 8, 2026

## Dependency and interface changes

`frontend/src-tauri/Cargo.toml` pins whisper-rs 0.16.0 on macOS, Windows and
Linux. `Cargo.lock` resolves whisper-rs-sys 0.15.0, bundling whisper.cpp 1.8.3.
The previous combination was 0.13.2 / 0.11.1 / 1.7.1. This uses the published
Rust package, not the separately published latest whisper.cpp engine.

The native binding requires Rust 1.88; both app and workspace declarations now
reflect that. Platform acceleration features are unchanged. Native tests/builds
must run from `frontend/src-tauri` to pick up its `.cargo/config.toml` and
bundled/static abseil configuration; meson must be on PATH (see the map).

`whisper_engine/whisper_engine.rs` adapts both existing public decode methods to
the new segment iterator API, token ID type, non-speech suppression method and
path argument. It preserves their signatures, text cleanup, capture-relative
timing and source provenance. Vocabulary prefixes now fit the native prompt
history budget, reserving one slot for the previous-text marker. For a 448-token
model context that means at most 223 supplied tokens, so upstream cannot drop
the first token from a 224-token prefix. Pure tests cover shorter, exact-boundary,
oversized and smaller/larger model contexts.

## What the real-model replay establishes

The ignored `real_model_silence_and_speech_replay` test in
`whisper_engine/silence_qualification.rs` exercises both production decode
methods, `transcribe_audio_with_confidence` and `transcribe_audio`, directly.
It does not run capture, AEC, VAD, the transcription worker, or the additional
energy/phrase checks in `audio/retranscription.rs`. Retranscription itself calls
the confidence-returning method, not the plain method.

Inputs: the installed Norwegian nb-whisper-large-q5_0 model; two float32,
16 kHz microphone excerpts around the reported false turns; two normal speech
excerpts; a short Norwegian reply; one speech excerpt attenuated by 40 dB; and
two seconds of synthetic exact-zero audio. Private excerpts/manifests stay
outside the repository. Raw saved mic excerpts are not a reconstruction of
the exact AEC-processed live buffers. The existing strict switch was enabled
(threshold 0.45); the tests read but do not change it.

| Engine/backend | Speech checks | Silence checks |
| --- | --- | --- |
| Old 1.7.1, CPU | 8/8 passed | 0/6 passed |
| New 1.8.3, CPU | 8/8 passed | 0/6 passed |
| Old 1.7.1, Metal + flash attention | 8/8 passed | 0/6 passed |
| New 1.8.3, Metal + flash attention | 8/8 passed | 0/6 passed |

Each case is checked through both methods. The silence failures are retained
as failures, not relaxed to accept punctuation or unexpected words. The private
CPU excerpts returned ellipses; Metal also produced invented phrases. These
replays reproduce the failure class, not the exact original recognition.

whisper.cpp 1.7.1 accepted but did not implement `no_speech_thold`. In 1.8.3,
rejection requires both `no_speech_prob > no_speech_thold` and
`avg_logprobs < logprob_thold` (-1.0 here). All six failing CPU silence decodes
had average log probabilities above -1.0. Lowering the no-speech threshold alone
therefore cannot reject these outputs. The app's returned confidence remains a
legacy text-length estimate and must not substitute for decoder probability.

**The library upgrade does not fix the reported silence hallucination.** A
separate acoustic guard or model/decoder policy still needs qualification. No
new loudness threshold or blacklist is introduced by this change.

The subsequent [Whisper audio gate](WHISPER_AUDIO_GATE.md) implements that
separate acoustic guard. This document's table preserves the upgrade-only
results; it is not a description of the later gate's behavior.

## Replaying locally

Use a local JSON array such as:

```json
[
  {"name": "near-silence", "wav": "/private/tmp/near-silence.wav"},
  {"name": "speech", "wav": "/private/tmp/speech.wav", "expected_contains": ["tanke"]},
  {"name": "quiet-speech", "wav": "/private/tmp/speech.wav", "expected_contains": ["tanke"], "gain": 0.01}
]
```

WAVs must be 16 kHz PCM16 or float32; use float32 to retain very small captured
noise rather than quantizing it to zero. Empty `expected_contains` means the
decoder must return empty text. Nonempty lists require every case-insensitive
substring. An optional `prompt` exercises vocabulary. Both silence and speech
cases are mandatory.

From `frontend/src-tauri`, with normal native prerequisites configured:

```sh
MEETILY_WHISPER_MODEL=/path/to/model.bin \
MEETILY_WHISPER_CASES=/private/tmp/cases.json \
cargo test -p meetily --lib real_model_silence_and_speech_replay --locked -- \
  --ignored --nocapture --test-threads=1
```

CPU is the default. Set `MEETILY_WHISPER_GPU=1` for the compiled GPU backend;
the test uses production acceleration selection, including flash attention.
Case output omits recognized speech, but native debug builds can print decoded
tokens; keep logs local and never commit them. At the upgrade-only commit the
silence expectations above failed: this command is an explicit diagnostic,
not an ordinary suite check. See the gate note for subsequent passing results.

## Build and remaining qualification

The targeted native suite passed 12 tests before and after migration. The final
native library suite, including the prompt-budget regression, passed **494
tests**, with **11 opt-in tests ignored**. The model replay above was also run
explicitly; its silence failures are separate from that ordinary suite pass.

The Apple Silicon release build passed with
`cargo build -p meetily --release --features custom-protocol --locked --target aarch64-apple-darwin`.
`frontend/scripts/assert-macos-system-dylibs.sh` confirmed that the resulting
`target/aarch64-apple-darwin/release/meetily` loads only system/bundled libraries.
It embeds the existing frontend output; frontend code was unchanged. This is a
local native executable build, not an installer, installed-app check or release.

Windows/Linux runtime, CUDA/Vulkan/HIP builds, default threshold 0.55,
end-to-end post-call retranscription, and physical recording remain unqualified
by this replay. Existing recordings/transcripts and installed app are unchanged.
No version bump or publication is part of this work.
