# Direct editing of live and saved transcript segments

The user wants to correct completed segments while recording by typing directly
in the existing text boxes, without Edit, Save, or Cancel actions. Follow-up:
both live and saved meeting screens must be editable.

## Approach

Use an always-available plain-text editor per completed segment. Visually group
consecutive same-speaker fragments with gaps from zero through 2.5 seconds into
one connected bubble, with one speaker/timestamp header. Individual fields remain
keyed and virtualized by source segment ID; merging their text into one editable
string would make corrected words ambiguous against the original timing. Group
membership changes never reparent a focused editor or failed draft. Overlapping
turns and longer gaps remain separate. The recorder emits completed chunks once; Whisper's legacy
`is_partial` flag denotes a short (<15 second) input window and is normalized
to final at frontend ingestion. Genuine UI partials stay read-only. The rest of the recorder,
including incoming speech, continues while editing; scrolling must not pull the
focused editor away.

Corrections are synchronously persisted by recording ID and native sequence ID,
following the existing live speaker-edit ownership pattern. Apply them to live
events, native history after WebView reload, Stop saves, and IndexedDB recovery.
Update the Stop snapshot synchronously on input, not only on blur. Only text
changes; speaker, capture provenance, IDs, and timing retain their owners.

An editor owns its draft while focused and keeps it if persistence fails,
reporting the failure inline. Live display uses the full original text while
editing, even when filler cleanup normally hides some words. No rich-text paste.

## Alternatives

Editing one merged string would require guessing how replacements map onto its
member segments. A separate edit dialog conflicts with the requested interaction.
Use visually connected, independently editable segments with the existing
recording-scoped correction overlay instead.

## Scope and limits

This change targets live segments, including while paused, and saved meeting
segments. Saved text edits retain drafts by meeting/row ID and autosave with
400 ms debounce plus immediate flush on blur/navigation. One native request per
row owns a compare-and-set against the last committed text, with idempotent retry.
Native failure retains the draft and shows an inline error. Database updates
change only words and meeting.updated_at; the native command also mirrors the
recording folder. A stale page read cannot replace a newer local save. Existing
summaries stay as written until explicitly regenerated. The live overlay is browser-local, like live speaker
edits; native history/audio remain original until the final database save.
Explicit post-call retranscription replaces the transcript, including corrections;
the handoff must say so, with Keep live transcript retaining corrections.
No model inference, audio capture, schema, release number, or package changes.

## Verification

Synthetic regression tests cover correction isolation by meeting and sequence,
reload/history application, final save and recovery, persistence failures,
partial-segment gating, editor focus across new arrivals, and Stop without blur.
Run each frontend test file in its own Bun process and the production frontend
build. Physical recording and installed-app behavior require separate checks.
