# Whisper near-silence gate

The user approved a conservative acoustic gate after the Whisper upgrade was
committed and merged with `--no-ff`. That upgrade did not reject recorded
near-silence or synthetic silence in either decode method on CPU or Metal.

## Approach and constraints

Use the tested -70 dBFS floor in 30 ms windows (480 samples at the existing
16 kHz mono Whisper interface). Decode when any window, including an incomplete
tail, reaches mean-square power 1e-7. Return empty text when all windows fall
below that floor. This is a digital near-silence check, not a replacement for VAD.
Short-window power avoids diluting a short word with surrounding silence.

Apply one allocation-free helper in both `transcribe_audio_with_confidence`
and `transcribe_audio`, after verifying that a model is loaded and before
tokenization, hardware detection or native inference. For skipped confidence
calls, return zero confidence and retain the existing duration-derived partial
flag. Preserve the model-required error, audio samples, timestamps, source
provenance, capture/VAD behavior, Labs setting and other ASR engines.

A whole-turn energy floor would erase brief quiet words in a long pause. A
phrase blacklist or the current text-length confidence could remove real
Norwegian replies. Those alternatives are not used. No new UI or setting is
needed for this conservative floor. This change is independent of upstream's
normal/strict no-speech thresholds.

## Verification

Unit tests cover nonzero noise, zeros, floor boundaries, both signal polarities,
quiet words surrounded by silence, empty input and incomplete windows. Run the
existing opt-in replay through both production methods using the two private
reported excerpts, synthetic silence, normal/quiet microphone speech, a short
reply and normal/quiet system speech. Run CPU and Metal with the installed
Norwegian model; keep private audio and diagnostic logs outside git. Re-run the
native suite and Apple Silicon build/link checks. Report replay versus physical
capture qualification and implemented versus installed/published separately.
