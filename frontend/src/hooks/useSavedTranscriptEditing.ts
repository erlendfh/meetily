import { useCallback, useEffect, useMemo, useReducer, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { SavedTranscriptEdits } from '@/lib/saved-transcript-edits';
import type { Transcript } from '@/types';

// A native save can outlive a route. Reuse its queue if that meeting is reopened
// before completion, rather than starting a second writer from stale text.
const editors = new Map<string, SavedTranscriptEdits>();

export function useSavedTranscriptEditing(
  meetingId: string | null,
  transcripts: Transcript[],
  onSaved: (id: string, text: string) => void,
) {
  const [revision, refresh] = useReducer(value => value + 1, 0);
  const lines = useRef(transcripts);
  lines.current = transcripts;
  const editor = useMemo(() => {
    if (!meetingId) return null;
    let owner = editors.get(meetingId);
    if (!owner) {
      owner = new SavedTranscriptEdits(meetingId, (transcriptId, expectedText, text) =>
        invoke('api_update_transcript_text', { meetingId, transcriptId, expectedText, text }));
      editors.set(meetingId, owner);
    }
    return owner;
  }, [meetingId]);

  useEffect(() => {
    if (!editor) return;
    const unsubscribe = editor.subscribe(commit => {
      if (commit) onSaved(commit.id, commit.text);
      refresh();
    });
    // Restore pending drafts from a previous WebView lifetime.
    void editor.flushAll();
    return () => {
      unsubscribe();
      // Save before navigation as well as after a typing pause. The queue owns
      // completion; detaching this view does not cancel the required write.
      void editor.flushAll();
    };
  }, [editor, onSaved]);

  const editText = useCallback((id: string, text: string) => {
    const line = lines.current.find(line => line.id === id);
    if (!editor || !line) throw new Error('Transcript segment is no longer available.');
    editor.edit(id, line.text, text);
  }, [editor]);
  const flushText = useCallback((id: string) => editor?.flush(id) ?? Promise.resolve(), [editor]);
  const discardText = useCallback((id: string) => editor?.discard(id) ?? Promise.resolve(), [editor]);
  const displayTranscripts = useMemo(() => editor?.apply(transcripts) ?? transcripts, [editor, transcripts, revision]);
  return { transcripts: displayTranscripts, editText, flushText, discardText, textSaveErrors: { ...editor?.errors } };
}
