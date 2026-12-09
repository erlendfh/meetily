# Group editable transcript bubbles

The user approved restoring grouped speaker bubbles while keeping each source
segment independently editable. Use the previous rule: adjacent same-speaker
segments with a nonnegative gap of at most 2.5 seconds share a visual bubble.

Keep editable rows keyed and virtualized by original segment ID, joining their
visual edges and showing only the group's first speaker/timestamp header. This
avoids reparenting editors when live history, new speech, or speaker changes alter
group boundaries. Each field retains its original text, timing, save callback,
failure state, and focus pin. Read-only merged rendering stays unchanged.
Playback highlights the group's border without drawing internal seams; search
can still flash and scroll to an individual segment. No database, capture,
transcription, native API, or release changes.

- [x] Add failing view regressions for grouped headers, gaps/speakers/overlaps,
  independent edits, focus during group growth and regrouping, and failed drafts.
- [x] Implement shared adjacency rule and connected editable bubble surfaces.
- [x] Run isolated frontend tests and production build.
- [x] Review diff and check grouped layout in the browser preview.
- [x] Update development map and earlier design's grouping description.

Integration follows the established commit, --no-ff merge, and branch-cleanup
workflow; the resulting commits are recorded in Git history.

## Review and browser evidence

A fresh reviewer caught loss of per-segment speaker correction when continuation
headers were hidden. The shared speaker button now follows the last-focused
segment within its group, retaining selection when clicking the button blurs the
field. Failing tests reproduced first-member misrouting before both saved and
live speaker callbacks passed with the selected continuation ID.

Browser QA used synthetic live events, with two initial same-speaker fragments.
Their surfaces shared one header, fields retained focus as new speech arrived,
and editing the second fragment retained the first fragment unchanged. Stop,
saved-page editing and reopening preserved the second correction. Geometry and
screenshot/pixel checks found a compositor seam at the shared edge; fractional
measurements plus one-pixel overlap and opaque accent fill removed it. Screenshot
artifacts and browser logs were deleted rather than committed. No native inference
or private meeting fixtures were used; this is not an installed-app qualification.

Final checks: all 46 isolated frontend test files passed, including 13 transcript
view regressions. The Next production build passed compilation, lint/type checks,
and static export. Native code was unchanged, so no native/model tests were run.
