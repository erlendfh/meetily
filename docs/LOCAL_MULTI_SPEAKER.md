# Multiple voices on the microphone track

Post-call "Identify speakers" diarizes the microphone like it diarizes system
audio. People sharing the local microphone get their own labels, and "You" is
chosen by voiceprint instead of being assumed for every microphone row.

Status: implemented and unit-tested. Not yet qualified on real meetings (see
[Qualification](#qualification)). Not published in a release.

## Data flow

```text
mic.mp4 + system.mp4 (meeting folder)
  -> diarize_dual_tracks: each file is diarized on its own, never mixed
     -> source_tracks::merge_track_results
        speaker indices: 0..mic_speakers = mic clusters, rest = system clusters
        -> (DiarizationResult, TrackLayout)
  -> identify_dual_track_users (mic_wav, system_wav, result, layout, meeting_id)
     -> source_tracks::choose_user_speakers -> BTreeSet of mic clusters = "You"
     -> voice-profile names for mic and system clusters
  -> diarize_meeting (DB I/O, named-row preservation, manual-name matching)
     -> source_tracks::SpeakerNaming (user -> "You", manual name, profile name,
        then "Speaker N")
     -> label_rows: per row, overlap_speakers(start, end, segments,
        row source track, layout) -> SpeakerNaming::row_label
     -> persist_speaker_labels (labels only, one transaction)
```

If `mic.mp4`/`system.mp4` are absent, the mixed recording is diarized once. There
is then no layout, rows are labeled without a track filter, the user cluster is
`result.user_speaker` or else the cluster overlapping saved "You" rows the most,
and no profile names are applied. This is the behavior that existed before.

A rerun changes labels only. Transcript text, row identity and timestamps are
preserved (`label_reruns_preserve_text_timing_and_rollback_as_a_unit`). Rows
labeled with a person's name are kept as is. Rows with no usable timing lose
their label; rows that no voice overlaps keep the label they had.

## `source_type` contract

`transcripts.source_type` is `'mic'`, `'system'` or NULL (unknown).

- Set by the recording save path and retranscription, from the capture device.
- Backfilled once by migration `20261203000000_add_transcript_source_type.sql`,
  which applies the old label rule (mirrored by `source_from_label`): a lone
  "You" is `mic`, a label containing "You" plus another speaker is NULL, any other
  non-empty label is `system`. That rule is valid only for labels written before
  this feature. It is never applied at save or rerun time, because a mic row may
  now be labeled "Speaker 3".
- Diarization never writes it. NULL means unknown and the row is labeled without
  a track filter (all clusters compete), so an ambiguous "You + Speaker 2" row
  stays ambiguous across reruns instead of being narrowed to one track.

Within a known track only that track's clusters compete for a row, so a long
system voice cannot out-weigh a short microphone utterance. The existing overlap
cutoff (`max(primary * 0.20, 0.08)` seconds plus 0.08 s of simultaneous speech)
and `truncate(3)` apply unchanged.

## Choosing "You"

`choose_user_speakers` over the mic clusters:

1. One mic cluster: it is the user. Enrollment is allowed.
2. Otherwise every cluster whose centroid matches the saved voiceprint
   (cosine >= `voiceprint::MATCH_THRESHOLD`, 0.45) is the user. Enrollment is
   allowed.
3. No match or no voiceprint: the cluster with the most speech is the user. This
   is a guess, so nothing is enrolled from it.
4. Any other mic cluster whose centroid is within `SAME_VOICE_THRESHOLD` (0.45,
   cosine) of the chosen clusters' mean is folded in, because Nemotron may split
   one voice across channels. Several clusters can therefore all be "You".

Enrollment keeps the existing gate: at least 3 embeddings that agglomerative
clustering at `DEFAULT_THRESHOLD` joins into one cluster. A missing WeSpeaker
model, missing voiceprint or embedding failure never fails the rerun; it falls
back and logs.

Manual-name matching (carrying a typed name to the cluster that spoke those
rows) skips every "You" cluster. With a layout, a name heard on rows of a known
track only matches clusters on that track; rows with NULL source count toward
any cluster.

## Unchanged

- Live recording with Nemotron: the microphone is still labeled "You" and system
  audio uses the engine's channels. See "Live recording" for Pyannote.
- Echo (speaker audio leaking into the microphone) is not handled. Open limit:
  https://github.com/erlendfh/meetily/issues/3
- Live Nemotron diarization of the microphone is out of scope:
  https://github.com/erlendfh/meetily/issues/2

## Live recording (Pyannote)

With the Pyannote engine, `diarization/online.rs` labels microphone turns through
the same live matcher as system turns, so an in-room colleague gets their own
"Speaker N" (or a matched profile name) instead of "You".

- Who is "You": a single `user_anchor`, set by `resolve_user_anchor`. With an
  enrolled voiceprint it is speaker 0 from `start()`. Without one, the first
  speaker actually assigned on the mic path (an embedded segment) becomes the
  anchor. It never changes during the call. This replaces the old mic-ratio
  heuristic, which stops working once colleagues also arrive on the mic. The
  rule is deliberately stable rather than smart; the post-call pass relabels
  with the whole recording.
- The system path skips the anchor centroid. Short or failed-embedding mic
  segments reuse the last mic speaker and never set the anchor; with no mic
  speaker yet they return `None` and the worker falls back to "You".
- Profile names are matched for every non-anchor speaker on both paths; the
  anchor never gets one.
- `TranscriptUpdate.source_type` still comes from the capture device, independent
  of the label.
- Live Nemotron is unchanged: mic turns stay "You"
  (https://github.com/erlendfh/meetily/issues/2).
- Limits: the first mic voice is taken as the user without a voiceprint, so if a
  colleague speaks first they are labeled "You" until the post-call pass.
  Thresholds and `MAX_LIVE_SPEAKERS` are unchanged. Only `resolve_user_anchor`
  has a unit test; the model-dependent path is not covered by automated tests.
- Live qualification is pending (needs real people). Record a short meeting with
  Pyannote and two people on the mic. Check that the second voice gets its own
  live label, that "You" stays stable, and that the live speakers list
  (`LivePanel.tsx`, which keys off `isUser` and the "You" label) behaves.

## Known limits

- Retranscription's manual-name overlay (`retranscription.rs`, around line 600)
  still skips mic rows, so an in-room colleague's name does not survive a
  retranscribe. Rerunning Identify Speakers restores it through manual-name
  matching.
- The folder `transcripts.json` carries `speaker` only, not `source_type`.
- The history-reload and recovery save paths write NULL `source_type`, so those
  rows are labeled unfiltered.
- If two people on one microphone talk over each other, the engine's split mic
  channels may overlap so heavily that no centroid is computed for them; the
  same-voice merge then cannot fire for that channel.
- `SAME_VOICE_THRESHOLD` is an untuned starting value (see Qualification).
- Model- and audio-dependent tests are ignored by default; the unit tests below
  use synthetic segments and vectors, not real audio.

## Tests

In `frontend/src-tauri/src/diarization/` (run `cargo test -p meetily --lib
diarization` from `frontend/src-tauri`):

- `mod.rs`: `in_room_voice_on_mic_gets_its_own_label`,
  `rerun_twice_keeps_track_assignment`, `ambiguous_row_stays_unknown_across_reruns`,
  `named_row_is_preserved`,
  `unlabeled_overlap_keeps_existing_label_and_bad_timing_clears_it`,
  `label_reruns_preserve_text_timing_and_rollback_as_a_unit`.
- `source_tracks.rs`: `single_mic_voice_is_you_and_enrolls`,
  `voiceprint_selects_every_matching_cluster`,
  `no_voiceprint_picks_busiest_and_merges_same_voice`,
  `no_centroids_falls_back_to_busiest_without_enrolling`,
  `unmatched_voiceprint_does_not_enroll`, `merge_compacts_sparse_channels_mic_first`,
  `mic_row_ignores_longer_system_overlap`, `unknown_source_uses_all_tracks`,
  `same_track_simultaneous_voices_both_label`,
  `row_label_puts_you_first_and_collapses_two_user_clusters`,
  `naming_numbers_sparse_non_user_speakers_contiguously`,
  `label_rule_matches_pre_feature_provenance`,
  `migration_backfills_source_type_with_the_same_rule`,
  `save_without_source_type_stores_null`.

The removed `apply_source_track_hint` (which forced "You" onto every row that
already said "You") and its tests no longer exist.

## Qualification

Pending. No real-meeting result is claimed here. It needs the maintainer's own
recordings, which must never be committed (no recordings, databases or model
files).

Build the app and rerun Identify Speakers on:

- (a) a real solo-microphone meeting;
- (b) a real meeting with at least two people on the microphone.

Run both with Nemotron and with Pyannote. Record before/after label counts, and
report these two numbers per engine, plus the logged cosines:

- solo-meeting mic rows that lost "You";
- multi-person mic rows wrongly merged into "You".

Then tune `SAME_VOICE_THRESHOLD` from them. Voices sharing one room microphone
score higher with each other than voices across microphones, so 0.45 may be too
loose. State which fixtures were used; this is a sanity check, not an accuracy
benchmark.
