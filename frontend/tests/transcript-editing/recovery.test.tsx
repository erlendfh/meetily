import React from 'react';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { afterEach, beforeEach, expect, mock, test } from 'bun:test';
import { applyTranscriptTextEdits, persistTranscriptText } from '../../src/lib/live-transcript-edits';
Object.assign(globalThis, { React });
let savedLines: any[];
let fail = false;
let markedSaved = false;
const storedLine = { id: 12, meetingId: 'a', sequenceId: 0, text: 'Raw recognition', timestamp: '12:00:00', confidence: 1, storedAt: 0, audio_start_time: 2, audio_end_time: 4, duration: 2, source: 'You', source_type: 'mic' };
mock.module('@tauri-apps/api/core', () => ({ invoke: async (command: string) => {
  if (command === 'get_meeting_folder_path') return null;
  throw new Error(`Unexpected command: ${command}`);
} }));
mock.module('@/services/indexedDBService', () => ({ indexedDBService: {
  getMeetingMetadata: async () => ({ meetingId: 'a', title: 'Test', startTime: 0 }),
  getTranscripts: async () => [storedLine],
  markMeetingSaved: async () => { markedSaved = true; },
} }));
mock.module('@/services/storageService', () => ({ storageService: { saveMeeting: async (_: string, lines: any[]) => {
  if (fail) throw new Error('disk full');
  savedLines = lines; return { meeting_id: 'saved-a' };
} } }));
mock.module('@/lib/summary-language-preferences', () => ({ applyPinnedSummaryLanguageToMeeting: async () => {} }));
mock.module('@/lib/workspace-api', () => ({ announceChange() {} }));
mock.module('sonner', () => ({ toast: { warning() {} } }));
const { useTranscriptRecovery } = await import('../../src/hooks/useTranscriptRecovery');
let root: ReactTestRenderer;
let current: ReturnType<typeof useTranscriptRecovery>;
function Probe() { current = useTranscriptRecovery(); return null; }
beforeEach(async () => {
  savedLines = []; fail = false; markedSaved = false;
  const values = new Map<string, string>();
  globalThis.localStorage = { getItem: key => values.get(key) ?? null, setItem: (key, value) => { values.set(key, value); }, removeItem: key => { values.delete(key); }, clear() {}, key: () => null, length: 0 };
  persistTranscriptText('a', 0, 'Corrected words');
  await act(async () => { root = create(<Probe />); });
});
afterEach(async () => { await act(async () => root?.unmount()); });

test('recovery preview and saved database inputs retain corrections and original metadata', async () => {
  expect((await current.loadMeetingTranscripts('a'))[0].text).toBe('Corrected words');
  await act(async () => { await current.recoverMeeting('a'); });
  expect(savedLines[0]).toMatchObject({ id: '12', sequence_id: 0, text: 'Corrected words', speaker: 'You', source_type: 'mic', audio_start_time: 2, audio_end_time: 4, duration: 2 });
  expect(markedSaved).toBe(true);
  expect(applyTranscriptTextEdits('a', [{ sequence_id: 0, text: 'raw' }])[0].text).toBe('raw');
});

test('failed recovery keeps the correction for a later attempt', async () => {
  fail = true;
  await act(async () => { await expect(current.recoverMeeting('a')).rejects.toThrow('disk full'); });
  expect(markedSaved).toBe(false);
  expect((await current.loadMeetingTranscripts('a'))[0].text).toBe('Corrected words');
});
