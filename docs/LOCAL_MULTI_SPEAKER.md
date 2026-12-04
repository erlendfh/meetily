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
and no profile names are applied. User selection and filtering work as before
this feature, but labeling now goes through the shared `SpeakerNaming`/`label_rows`
path, so generic numbers are contiguous over the non-user clusters that appear
("Speaker 1, Speaker 2, ...") rather than the raw cluster index plus one.

A rerun changes labels only. Transcript text, row identity and timestamps are
preserved (`label_reruns_preserve_text_timing_and_rollback_as_a_unit`). Rows
labeled with a person's name are kept as is. Rows with no usable timing lose
their label. Rows that no voice overlaps keep "You" or "Guest", but a generated
"Speaker N" (or a combination containing one) is cleared to NULL: it was
numbered by the live session or an earlier run and would collide with this
run's numbering (`survives_without_overlap`,
`no_overlap_clears_generated_speaker_numbers_but_keeps_you_and_guest`).

Each line's speaker is a list of voices (`transcript_voices` slots pointing at
`meeting_voices` rows; see [DATABASE_SCHEMA.md](DATABASE_SCHEMA.md)), and
`transcripts.speaker` is the cached label. A rerun
(`persist_speaker_labels`) replaces the slots and the voices they used. A voice
linked to a contact keeps its row, so a name carried forward by
`match_manual_names` lands on the same voice; unlinked voices and voices merged
away are deleted, and a voice nothing uses any more is dropped unless a contact
owns it. A merge between generated voices (`Speaker 2` into `Speaker 4`) is
lost, because the numbers no longer mean the same thing, and its undo goes with
it. Carrying such merges over is deferred (erlendfh/meetily#5). Only effective
person-linked voices are kept, so a contact merged into an unnamed speaker is
dropped from that meeting by a rerun: its link was on a merged-away voice, which
the rerun deletes.

**Merging and renaming.** "Merge into ..." on a voice sets that voice's
`merged_into_id`; moving one line sets `assigned_voice_id` on that slot. Both
show an Undo toast, and "Recent merges" on the meeting page lists user merges
that still have lines (`list_recent_voice_merges`). Undo clears the pointer and
recomputes only the affected lines, so text, timestamps, row ids and
`source_type` never change. A line saved as `Speaker 3 + You` that a merge or
undo touches is recomputed as `You + Speaker 3`; untouched lines keep their
text. Renaming a contact updates the label of each linked voice; if the new
name is already another voice in that meeting, the renamed voice is merged into
it (`merge_kind = 'contact'`, not undoable from the meeting). Merges made
during a live call are replayed at save, so they can be undone afterwards. The
live edits carry an ordered operation log (`operations`) next to the flattened
aliases, so a merge into a voice that was renamed later undoes the right voice;
edits saved by an older build fall back to the aliases. Identity linking
(contacts for named voices) runs after the replay, so a name renamed during the
call never becomes a contact. `transcripts.json` keeps each line's
`source_type` when it is rewritten after a speaker edit.
Renames, removing a name and contact merges have no undo.

With Pyannote and a manual total `k >= 2`, the microphone is diarized uncapped
(the threshold decides how many people share it) and the system track gets
`max(k - mic_voices, 1)` speakers. The total is therefore a hint, not an exact
count: it can exceed `k` when the mic finds more voices than expected.
`k = 1` ("just me") pins the mic to one voice and skips the system track.

## `source_type` contract

`transcripts.source_type` is `'mic'`, `'system'` or NULL (unknown).

- Set by the recording save path and retranscription, from the capture device.
- Backfilled once by migration `20261203000000_add_transcript_source_type.sql`
  (mirrored by `source_from_label`, cross-checked by
  `migration_backfills_source_type_with_the_same_rule`):
  - a lone "You" (trimmed, case-insensitive) is `mic`;
  - a label whose every " + " component is generated ("Guest", "Unknown" or
    "Speaker <digits>") is `system`;
  - anything else is NULL. That covers typed names, because the pre-feature
    UI could rename a "You" line to "Bob", and "You" plus another speaker,
    which is an overlap.
  The rule is valid only for labels written before this feature. It is never
  applied at save or rerun time, because a mic row may now be labeled
  "Speaker 3". The migration is pinned to LF in `.gitattributes` so its sqlx
  checksum is the same on every platform.
- Live saves take it from the capture device (`TranscriptUpdate.source_type`),
  including transcript recovery from IndexedDB (`useTranscriptRecovery.ts`) and
  the live meeting folder's `transcripts.json` (`recording_saver::TranscriptSegment`).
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
back and logs. Enrollment runs inside the diarization task, before the labels
are persisted, so a rerun whose label save then fails has still updated the
voiceprint. The voiceprint deduplicates by meeting id: a meeting enrolls at most
once, so rerunning it neither strengthens nor corrects what it contributed.

Speaker embeddings for both tracks come from `voice_profiles::cluster_embeddings`,
which cuts long segments into windows of up to 15 s (`embedding_windows`) and
keeps at most `MATCH_TURNS` (8) vectors per cluster. That windowing applies to
system-track named-profile matching as well, so system matching differs from
before this feature. One long monologue can fill most of a cluster's
`MATCH_TURNS`, so the centroid can rest on a single stretch of speech.

Manual-name matching (`match_manual_names`, carrying a typed name to the cluster
that spoke those rows) skips every "You" cluster. With a layout, a name heard on
rows of a known track only matches clusters on that track; rows with NULL source
count toward any cluster.

"Learn voice" (`voice_profiles::meeting_share`, used by both
`enroll_voice_profile` and `enroll_person_voice`) embeds the track the person
was named on: `mic.mp4` when their rows' labelled speech is mostly on `mic`,
otherwise `system.mp4` (NULL counts as system; a tie keeps system). Only other
speech on the same track spoils a clear turn (`learning_track`, `clear_turns`).
A missing track file is reported as an error and no profile is written.

Echo-cancelled meetings: a recording made with the echo cancellation lab switch stores
the raw mic and records `"echo_cancellation": true` in `metadata.json`. Identify Speakers
(dual-track branch) and Learn voice on the mic track rebuild the cleaned mic offline
(`audio::echo_cancel::offline::write_cleaned_mic_wav`, mic plus `system.mp4` as far end)
into a temp WAV deleted on every exit path. The recorded flag decides, not the current
setting; the system track is never cleaned. For Learn voice on the mic track, a
cancellation failure or a missing `system.mp4` fails the run with that message; there is
no raw-mic fallback. Identify Speakers takes the dual-track branch only when both
`mic.mp4` and `system.mp4` exist; without `system.mp4` it uses the mixed-file path, which
is not cleaned, and a cancellation failure inside the dual-track branch is reported
rather than replaced by the raw mic. Tests:
`echo_cancel::offline` (flag parsing, rate mismatch, macOS round trip). The consumer
wiring has no automated test (it needs ffmpeg and diarization models).

## Unchanged

- Live recording with Nemotron: the microphone is still labeled "You" and system
  audio uses the engine's channels. See "Live recording" for Pyannote.
- Meetings recorded without the echo cancellation switch (and the mixed-file path)
  still carry speaker audio that leaked into the microphone, as before. New meetings
  can avoid it; see "Echo cancellation" in
  [LABS_MACWHISPER_FEATURES.md](LABS_MACWHISPER_FEATURES.md). Tracking:
  https://github.com/erlendfh/meetily/issues/3
- Live Nemotron diarization of the microphone is out of scope:
  https://github.com/erlendfh/meetily/issues/2

## Live recording (Pyannote)

With the Pyannote engine, `diarization/online.rs` labels microphone turns through
the same live matcher as system turns, so an in-room colleague gets their own
"Speaker N" (or a matched profile name) instead of "You".

- Who is "You": a single `user_anchor`, owned by `resolve_user_anchor`.
  - Without a voiceprint, the first speaker actually assigned on the mic path
    (an embedded segment) becomes the anchor and is fixed at once.
  - With an enrolled voiceprint, `start()` seeds speaker 0 as a *provisional*
    anchor. The first embedded mic turn decides it. If it matched speaker 0, the
    anchor is confirmed. Otherwise the anchor moves to that turn's speaker and is
    fixed. So a solo user whose voiceprint misses (a different microphone or
    room) is not "Speaker N" for the whole call.
  - Once confirmed, it never changes during the call. This replaces the old
    mic-ratio heuristic, which stops working once colleagues also arrive on the
    mic. The rule is deliberately stable rather than smart; the post-call pass
    relabels with the whole recording.
- The system path skips the anchor centroid and never sets or confirms the
  anchor. Short or failed-embedding segments reuse the last speaker of their own
  path and never set the anchor. With no speaker on that path yet they return
  `None`, and the worker falls back to "You" (mic) or "Guest" (system); a system
  fragment never borrows a mic speaker.
- Profile names are matched for every non-anchor speaker on both paths; the
  anchor never gets one.
- `TranscriptUpdate.source_type` still comes from the capture device, independent
  of the label.
- Live Nemotron is unchanged: mic turns stay "You"
  (https://github.com/erlendfh/meetily/issues/2).
- Limits: the anchor follows the first embedded mic turn (with a voiceprint,
  only when that turn misses speaker 0). It is wrong when:
  - a colleague speaks first without a voiceprint, or speaks first while the
    voiceprint misses the user; that colleague is "You" until the post-call
    pass;
  - mic bleed or echo of remote audio is the first embedded mic turn
    (https://github.com/erlendfh/meetily/issues/3); a remote voice can then be
    anchored as "You".
  When a seeded anchor moves, the voiceprint centroid (speaker 0) stays as an
  ordinary mic speaker. A later user turn that is closer to it than to the new
  anchor (within the mic threshold) reads "Speaker 1" live; the post-call pass
  relabels it.
  Thresholds and `MAX_LIVE_SPEAKERS` are unchanged. Only `resolve_user_anchor`
  has unit tests; the model-dependent path is not covered by automated tests.
- Live qualification is pending (needs real people). With Pyannote:
  - Record a short meeting with two people on the mic. Check that the second
    voice gets its own live label, that "You" stays stable, and that the live
    speakers list (`LivePanel.tsx`, which keys off `isUser` and the "You" label)
    behaves.
  - Record a solo call with an enrolled voiceprint on a different microphone
    than it was enrolled on. Check that the user reads "You" from their first
    embedded mic turn, not "Speaker N".

## Known limits

- Retranscription replaces every row. Each new segment carries its capture
  track as `source_type` (`track_for_hint`). Manual names are carried over by
  time overlap and stay on their track (`manual_name_for`): a name from an old
  `mic` row only renames a new mic segment, and a name from an old `system` or
  NULL-source row only a new system segment. Mixed-audio segments (no track)
  may take any name. Mic segments that no named mic row overlaps stay "You",
  so an in-room colleague's name survives only where the new mic segment
  overlaps their old named row by more than 50 ms. The whole old label is
  copied (e.g. "Alice + Speaker 3"), not just the name. Identify Speakers does
  not run automatically afterwards. The old lines' voice slots are deleted with
  them and the new labels get new voices; contact-linked voices keep their
  contact, and merges between generated voices are not carried over.
- `transcripts.json` written by retranscription and by Identify Speakers
  (`audio::common::write_transcripts_json`) carries `speaker` only, not
  `source_type`. The live meeting folder's `transcripts.json` carries both.
- `usePaginatedTranscripts.ts` maps saved rows for display only and writes
  nothing. The live view's reload sync (`TranscriptContext.tsx`, which Stop then
  saves) and transcript recovery both carry `source_type`. Rows saved before
  `source_type` existed, and recovered updates that predate the field, are NULL
  and labeled unfiltered.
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
  `no_overlap_clears_generated_speaker_numbers_but_keeps_you_and_guest`,
  `manual_name_heard_on_mic_never_names_a_system_cluster`,
  `manual_name_with_unknown_source_may_name_any_cluster`,
  `label_reruns_preserve_text_timing_and_rollback_as_a_unit`.
- `online.rs`: `voiceprint_seeds_a_provisional_anchor_zero`,
  `seeded_anchor_is_confirmed_when_first_mic_turn_matches_zero`,
  `seeded_anchor_moves_to_first_mic_speaker_when_it_is_new`,
  `later_mic_turns_never_move_a_confirmed_anchor`,
  `first_mic_speaker_becomes_anchor_without_voiceprint`.
- Voice tables (merge, undo, reassignment, rerun, retranscription, replay of
  live edits): see the test list in [DEVELOPMENT_MAP.md](DEVELOPMENT_MAP.md),
  e.g. `rerun_keeps_named_voices_drops_generated_merges_and_leaves_no_dangling_slots`.
- `voice_profiles.rs`: `a_voice_is_learned_from_the_track_it_was_named_on`,
  `only_voices_on_the_same_track_spoil_a_clear_turn`.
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

In `frontend/src-tauri/src/audio/`: `retranscription.rs`
(`speaker_hints_map_to_capture_tracks`,
`labeled_segments_carry_their_track_and_reject_misaligned_hints`,
`manual_names_overlay_only_onto_the_same_track`,
`overlay_keeps_hint_labels_where_no_name_applies`), `recording_saver.rs`
(`transcripts_json_segments_carry_capture_provenance`) and
`transcription/worker.rs` (`saved_segment_provenance_comes_from_the_update_source_type`).
The one-line recovery mapping in `useTranscriptRecovery.ts` has no automated
test; `transcriptSourceType` itself is covered by
`frontend/tests/lib/transcript-source.test.ts`.

The removed `apply_source_track_hint` (which forced "You" onto every row that
already said "You") and its tests no longer exist.

## Qualification

Pending. No real-meeting result is claimed here. It needs the maintainer's own
recordings, which must never be committed (no recordings, databases or model
files).

Build the app and rerun Identify Speakers on:

- (a) a real solo-microphone meeting;
- (b) a real meeting with at least two people on the microphone.

Also check, on real recordings:

- (c) retranscribe a meeting where an in-room colleague was named on mic rows;
  their name should stay on the overlapping new mic segments and never move to
  system rows;
- (d) "Learn voice" for a colleague named on mic rows; it should learn from
  `mic.mp4` and then name them on later meetings;
- (e) live Pyannote: a solo user with an enrolled voiceprint on a different
  microphone reads "You" from the first embedded mic turn (see "Live recording").

Run both with Nemotron and with Pyannote. Record before/after label counts, and
report these two numbers per engine, plus the logged cosines:

- solo-meeting mic rows that lost "You";
- multi-person mic rows wrongly merged into "You".

Then tune `SAME_VOICE_THRESHOLD` from them. Voices sharing one room microphone
score higher with each other than voices across microphones, so 0.45 may be too
loose. State which fixtures were used; this is a sanity check, not an accuracy
benchmark.
