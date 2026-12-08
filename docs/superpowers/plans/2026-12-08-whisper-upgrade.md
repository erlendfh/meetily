# Whisper upgrade implementation plan

> **For agentic workers:** Use superpowers:executing-plans to implement this plan.

**Goal:** Upgrade Whisper and establish whether upstream silence handling rejects
the reported hallucination while preserving Norwegian speech.

**Architecture:** Keep the two native decode paths and existing model/capture
interfaces. Upgrade the published Rust wrapper, adapt segment access, and add
an explicitly ignored fixture-driven test through the production engine.

**Tech stack:** Rust, whisper-rs 0.16.0, whisper.cpp 1.8.3, Tauri/macOS.

**Spec:** `docs/superpowers/specs/2026-12-08-whisper-upgrade-design.md`.

## Global constraints

- Normal/strict no-speech thresholds stay 0.55/0.45.
- Private audio stays outside the repository; real-model tests are opt-in.
- Rust minimum is 1.88; no release bump or installed-app replacement.
- Preserve source provenance, timing, vocabulary and acceleration selection.

## Review focus

- Both live and post-call decoding must reject the same silent fixtures.
- Quiet Norwegian words and short replies must remain eligible for recognition.
- Vocabulary token lifetimes and prompt truncation must remain valid.
- Metal/CPU context settings and Windows/Linux feature names must remain valid.
- Model tests must not overwrite existing recordings or native preferences.

## Task 1: Upgrade and qualify Whisper

**Files:** `Cargo.toml`, `Cargo.lock`, `frontend/src-tauri/Cargo.toml`,
`frontend/src-tauri/src/whisper_engine/whisper_engine.rs`,
`docs/LABS_MACWHISPER_FEATURES.md`, `docs/DEVELOPMENT_MAP.md`.

**Interfaces:** Preserve `transcribe_audio_with_confidence` and `transcribe_audio`
signatures. Add an ignored test consuming environment-provided model and WAV
fixture paths; no fixture paths or audio are checked in.

- [x] Run existing targeted native tests as baseline.
- [x] Add real-model silence/speech replay coverage and observe old-engine result.
- [x] Upgrade wrapper on all three platforms and minimally update segment APIs.
- [x] Run the new replay coverage and existing native tests; investigate differences.
- [x] Build macOS, inspect linked libraries, and document evidence and remaining limits.
- [x] Review the final diff and report implemented versus locally tested status.

Qualification found that upgrading alone does not reject the reported
near-silence: CPU and Metal retain all eight speech expectations but fail all
six silence expectations on each engine version. Keep those failures explicit;
do not add an unapproved gate to make them pass. Review also identified the
new native prompt-history marker's reserved slot; fix prefix truncation and
cover its boundaries before completing the migration.
