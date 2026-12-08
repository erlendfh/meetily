# Whisper silence handling upgrade

Upgrade Meetily's published Rust binding from whisper-rs 0.13.2 to 0.16.0,
whose whisper-rs-sys 0.15.0 bundles whisper.cpp 1.8.3. The user approved testing
the library upgrade before introducing a separate audio energy gate.

The current engine is whisper.cpp 1.7.1, which accepts but does not implement
`no_speech_thold`. Upstream implemented that setting in 1.7.3. Preserve the
existing normal/strict thresholds (0.55/0.45), Norwegian model, vocabulary,
capture provenance, timestamps, and acceleration selection. Adapt only APIs
required by the dependency change. Raise the declared Rust minimum to 1.88,
required by the new native binding; existing CI uses newer Rust.

## Approaches

The approved approach is the published wrapper upgrade: it supplies upstream
silence handling without maintaining a C++ patch. A custom latest-whisper.cpp
binding would add integration and packaging work. A new loudness gate remains
a separate option only if the upstream fix fails qualification.

## Qualification

Add an opt-in real-model replay test that exercises both production decode
entry points with caller-provided 16 kHz WAV fixtures. Test synthetic silence,
the two private near-silent meeting excerpts, and Norwegian speech at its
recorded level and reduced amplitude. Keep private fixtures outside git.
Record exact results and limits; the upgrade alone may not eliminate all
hallucinations. Run existing native tests and a macOS build. Windows/Linux
GPU builds require separate qualification and must not be claimed tested.

No release number change, installed-app replacement, transcript rewrite, or
publication is part of this change.
