# Direct editing of completed live transcript segments

The user wants to correct completed segments while recording by typing directly
in the existing text boxes, without Edit, Save, or Cancel actions.

## Approach

Use an always-available plain-text editor per completed segment. Keep individual
segment boundaries in editable views rather than merging nearby fragments into
one editable string: merging would make corrected words ambiguous against the
original timing. Partial recognition stays read-only. The rest of the recorder,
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

Editing a merged bubble would require guessing how the replacement maps onto its
member segments. A separate edit dialog conflicts with the requested interaction.
Use per-segment editing with a recording-scoped correction overlay instead.

## Scope and limits

This change targets completed live segments, including while paused. Saved
meeting editing is separate. The overlay is browser-local, like live speaker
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
