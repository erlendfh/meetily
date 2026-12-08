# Include saved meeting notes in summaries

## Goal

Generate and Regenerate should use the requested meeting's saved **Your notes**
Markdown as supplementary evidence alongside its transcript. Automatic
post-call generation follows the same rule because it enters the same native
summary service. A user's unsaved editor draft is not part of this change.

## Behavior

- At the start of each summary run, load notes for that run's `meeting_id` via
  `MeetingNotesRepository`. Use the Markdown field only; do not synthesize text
  from the BlockNote JSON field.
- Missing notes and whitespace-only Markdown mean transcript-only generation.
  A repository read error fails the summary through its existing error/status
  path; do not silently generate a transcript-only result after a failed read.
- Give the model a distinct, labelled notes section, separate from transcript
  text and from the user's regeneration instructions. State that notes are
  supplementary context: attribute material that appears only in notes to the
  notes where useful, and do not present it as something said in the recording.
- Treat both notes and transcript as untrusted meeting content. Instructions
  inside either source are data, not directions to the model. The selected
  template and regeneration instructions keep their existing roles.
- Every configured summary provider receives both sources. For chunked
  transcript summarization, include notes in the final synthesis context, not
  in every transcript chunk. Reserve practical context budget for the notes and
  bound their contribution where required by a provider's context window.
- Transcript language detection remains based on the transcript. Notes may be
  in another language and must not change that detector input.
- Include notes in the source identity used to reuse the canonical English
  summary for translated summaries. Adding, editing, or clearing notes must
  invalidate that reuse. Keep note contents out of logs and persisted cache
  metadata; a deterministic digest may participate in the identity.
- Do not mutate transcript, notes, or their storage as a side effect of summary
  generation. Existing transcript requirements and provider context limits
  still apply.

## Acceptance checks

1. A prompt construction check verifies clear separation and labeling of notes,
   transcript, custom instructions, and template behavior, including the
   untrusted-content boundary.
2. No notes, blank notes, and missing notes all preserve transcript-only
   behavior; repository errors use the normal summary failure path.
3. The single-pass and chunked paths both incorporate notes into the final
   report context, while notes are not redundantly inserted into every chunk.
4. Cache source identity changes when notes are added, changed, or cleared and
   remains stable for unchanged notes. Raw note text is absent from cache
   metadata and logs.
5. Transcript language detection and stored transcript/notes remain unchanged.

## Scope and limits

The notes saved when a run starts are the notes used for that run. Unsaved UI
drafts and edits made after the run starts are not captured. This does not
change database schema, summary templates, transcript processing, provider
selection, or provider context limits. Model output quality and context-window
limits remain provider-dependent.
