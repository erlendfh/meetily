# Whisper near-silence gate implementation plan

> **For agentic workers:** Use superpowers:executing-plans, with test-driven development.

**Goal:** Reject the reported near-silent Whisper input while preserving quiet
and brief Norwegian speech.

**Architecture:** An internal pure audio-power helper guards both production
decode methods. It operates on their existing 16 kHz mono input, before native
inference, with no capture, segmentation, label or timing changes.

**Tech stack:** Rust, whisper-rs 0.16.0, native fixture-driven replay.

**Spec:** `docs/superpowers/specs/2026-12-08-whisper-audio-gate-design.md`.

## Global constraints

- Window: 480 samples / 30 ms at 16 kHz; minimum mean-square power: 1e-7 (-70 dBFS).
- Any eligible window retains the entire input. Include incomplete final windows.
- Missing-model errors remain errors; skipped output is empty with confidence 0.
- Keep raw samples, source provenance, timestamps and other ASR engines intact.
- Private recordings and logs remain outside git; no installed-app replacement.

## Review focus

- A short quiet word surrounded by a long pause must survive the gate.
- Incomplete windows, empty inputs and threshold-adjacent inputs are deterministic.
- Both decoder methods apply the same gate and preserve the missing-model error.
- The gate adds no allocation, queue, settings I/O or work on capture callbacks.
- Recorded microphone/system speech and near-silent excerpts exercise real inference.

## Task 1: Implement and qualify the gate

**Files:** Create `frontend/src-tauri/src/whisper_engine/audio_gate.rs`; update
`whisper_engine/{mod.rs,whisper_engine.rs,silence_qualification.rs}` as needed;
update the development map and Whisper qualification feature notes.

**Interface:** Internal `has_transcribable_energy(samples: &[f32]) -> bool`;
public transcription signatures remain unchanged.

- [x] Recreate local replay fixtures and observe the silence failure before the gate.
- [x] Write and run failing unit coverage for the acoustic gate.
- [x] Implement the helper and integrate both decode methods; run targeted tests.
- [x] Run CPU/Metal real-model replays and the full native library suite.
- [x] Review the diff and address substantive findings with regression coverage.
- [x] Build Apple Silicon, verify linked libraries and document results/limits.
