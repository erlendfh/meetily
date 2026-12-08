'use client';

import { useLayoutEffect, useRef, useState } from 'react';

/** The field stays mounted while recognition appends other segments. A failed
 * synchronous persistence write leaves the draft here, with a visible error;
 * blur retries it rather than silently reverting the user's words.
 */
export function EditableTranscriptText({ text, displayText, label, readOnly, saveError, onChange, onBlur, onDiscard, onFocusChange, onUnsavedChange }: {
  text: string;
  displayText: string;
  label: string;
  readOnly?: boolean;
  saveError?: string;
  onChange: (text: string) => void;
  onBlur?: () => void;
  onDiscard?: () => Promise<void>;
  onFocusChange: (focused: boolean) => void;
  onUnsavedChange: (unsaved: boolean) => void;
}) {
  const [draft, setDraft] = useState(text);
  const [focused, setFocused] = useState(false);
  const [error, setError] = useState(false);
  const field = useRef<HTMLTextAreaElement>(null);
  const value = focused || error ? draft : displayText;

  useLayoutEffect(() => {
    const element = field.current;
    if (!element) return;
    element.style.height = '0px';
    element.style.height = `${element.scrollHeight}px`;
  }, [value]);

  const retain = (next: string) => {
    try {
      onChange(next);
      setError(false);
      onUnsavedChange(false);
    } catch {
      setError(true);
      onUnsavedChange(true);
    }
  };

  return <>
    <textarea
      ref={field}
      rows={1}
      aria-label={label}
      title="Click to edit. Changes save automatically."
      aria-invalid={error || !!saveError || undefined}
      readOnly={readOnly}
      value={value}
      onFocus={() => {
        // Cleanup is a display transform; always edit the full saved words.
        if (!error) setDraft(text);
        setFocused(true);
        onFocusChange(true);
      }}
      onChange={event => {
        const next = event.currentTarget.value;
        setDraft(next);
        retain(next);
      }}
      onBlur={() => {
        if (error && !readOnly) retain(draft);
        setFocused(false);
        onFocusChange(false);
        onBlur?.();
      }}
      className="block min-h-[1.625rem] w-full resize-none overflow-hidden rounded-sm bg-transparent p-0 text-sm leading-relaxed text-af-text focus:outline-none focus-visible:ring-2 focus-visible:ring-af-accent/40"
    />
    {error && <p role="alert" className="mt-1 text-xs text-af-danger">Could not save this correction. Your draft is still here; try again before stopping.</p>}
    {!error && saveError && <p role="alert" className="mt-1 text-xs text-af-danger">{saveError}</p>}
    {(error || saveError) && onDiscard && <button type="button" className="mt-1 text-xs text-af-text-3 underline hover:text-af-text" onClick={async () => {
      try {
        await onDiscard();
        setError(false);
        onUnsavedChange(false);
      } catch { setError(true); }
    }}>Discard correction and reload</button>}
  </>;
}
