import React from 'react';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { afterEach, beforeEach, expect, mock, test } from 'bun:test';
Object.assign(globalThis, { React });
let database: Map<string, string>;
let fail = false;
let deferPage = false;
let releasePage: () => void;
mock.module('@tauri-apps/api/core', () => ({ invoke: async (command: string, args: any) => {
  if (command === 'api_get_meeting_metadata') return { id: args.meetingId, title: 'Test', speaker_label_counts: [], created_at: '2026-12-08', updated_at: '2026-12-08' };
  if (command === 'api_get_meeting_transcripts') {
    const response = { transcripts: [{ id: 'line', text: database.get(args.meetingId), timestamp: '12:00:00', audio_start_time: 2, audio_end_time: 4, speaker: 'You' }], total_count: 1, has_more: false };
    if (deferPage) await new Promise<void>(resolve => { releasePage = resolve; });
    return response;
  }
  if (command === 'api_update_transcript_text') {
    if (fail) throw new Error('Database busy');
    const current = database.get(args.meetingId);
    if (current !== args.expectedText && current !== args.text) throw new Error('Conflict');
    database.set(args.meetingId, args.text); return null;
  }
  throw new Error(`Unexpected command: ${command}`);
} }));
const { usePaginatedTranscripts } = await import('../../src/hooks/usePaginatedTranscripts');
let root: ReactTestRenderer;
let current: ReturnType<typeof usePaginatedTranscripts>;
let counter = 0;
let meetingId: string;
function Probe({ id }: { id: string }) { current = usePaginatedTranscripts({ meetingId: id }); return null; }
beforeEach(async () => {
  meetingId = `meeting-${counter++}`;
  database = new Map([[meetingId, 'Original text']]); fail = false; deferPage = false;
  const values = new Map<string, string>();
  globalThis.localStorage = { getItem: key => values.get(key) ?? null, setItem: (key, value) => { values.set(key, value); }, removeItem: key => { values.delete(key); }, clear() {}, key: () => null, length: 0 };
  await act(async () => { root = create(<Probe id={meetingId} />); });
});
afterEach(async () => { await act(async () => root?.unmount()); });

test('saved view updates transcript/export text immediately and persists through reopening', async () => {
  await act(async () => { current.editText('line', 'Corrected text'); });
  expect(current.transcripts[0].text).toBe('Corrected text');
  expect(current.segments[0]).toMatchObject({ id: 'line', text: 'Corrected text', timestamp: 2, endTime: 4, speaker: 'You' });
  await act(async () => { await current.flushText('line'); });
  expect(database.get(meetingId)).toBe('Corrected text');
  await act(async () => root.unmount());
  await act(async () => { root = create(<Probe id={meetingId} />); });
  expect(current.transcripts[0].text).toBe('Corrected text');
});

test('asynchronous native save failures stay visible and retain text for retry', async () => {
  fail = true;
  await act(async () => { current.editText('line', 'Retain this'); await current.flushText('line'); });
  expect(current.textSaveErrors.line).toContain('Database busy');
  expect(current.segments[0].text).toBe('Retain this');
  expect(database.get(meetingId)).toBe('Original text');
  fail = false;
  await act(async () => { await current.flushText('line'); });
  expect(database.get(meetingId)).toBe('Retain this');
  expect(current.textSaveErrors.line).toBeUndefined();
});

test('navigation flushes the old meeting without overwriting the new meeting', async () => {
  database.set('other', 'Other meeting text');
  await act(async () => { current.editText('line', 'Saved on leaving'); root.update(<Probe id="other" />); });
  expect(database.get(meetingId)).toBe('Saved on leaving');
  expect(current.transcripts[0].text).toBe('Other meeting text');
});

test('a transcript read started before autosave cannot restore stale words after the save', async () => {
  deferPage = true;
  let refreshing!: Promise<void>;
  await act(async () => { refreshing = current.refetch(); });
  await act(async () => { current.editText('line', 'Saved while refreshing'); await current.flushText('line'); });
  await act(async () => { releasePage(); await refreshing; });
  expect(current.transcripts[0].text).toBe('Saved while refreshing');
  expect(database.get(meetingId)).toBe('Saved while refreshing');
});

test('conflicting saved text is recoverable without silently replacing another edit', async () => {
  database.set(meetingId, 'Changed in another editor');
  await act(async () => { current.editText('line', 'My stale draft'); await current.flushText('line'); });
  expect(database.get(meetingId)).toBe('Changed in another editor');
  expect(current.textSaveErrors.line).toContain('Conflict');
  await act(async () => { await current.discardText('line'); });
  expect(current.transcripts[0].text).toBe('Changed in another editor');
  expect(current.textSaveErrors.line).toBeUndefined();
  await act(async () => { current.editText('line', 'Reviewed correction'); await current.flushText('line'); });
  expect(database.get(meetingId)).toBe('Reviewed correction');
});
