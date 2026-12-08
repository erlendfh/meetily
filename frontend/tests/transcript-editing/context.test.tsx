import React from 'react';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { afterEach, beforeEach, expect, mock, test } from 'bun:test';
import type { TranscriptUpdate } from '../../src/types';

Object.assign(globalThis, { React });
let recording = false;
let history: any[] | Promise<any[]> = [];
let onUpdate: (update: TranscriptUpdate) => void;
mock.module('@/contexts/RecordingStateContext', () => ({ useRecordingState: () => ({ isRecording: recording }) }));
mock.module('@/services/transcriptService', () => ({ transcriptService: {
  onTranscriptUpdate: async (fn: typeof onUpdate) => { onUpdate = fn; return () => {}; },
  getTranscriptHistory: async () => history,
} }));
mock.module('@/services/recordingService', () => ({ recordingService: {
  onRecordingStarted: async () => () => {}, onRecordingStopped: async () => () => {}, getRecordingMeetingName: async () => 'Test',
} }));
mock.module('@/services/indexedDBService', () => ({ indexedDBService: { init: async () => {}, saveTranscript: async () => {} } }));
mock.module('sonner', () => ({ toast: { error() {}, success() {} } }));
const { TranscriptProvider, useTranscripts } = await import('../../src/contexts/TranscriptContext');
let current: ReturnType<typeof useTranscripts>;
let root: ReactTestRenderer;
function Probe() { current = useTranscripts(); return null; }
const update = (sequence_id: number, is_partial = false): TranscriptUpdate => ({
  sequence_id, is_partial, text: 'Wrong word', timestamp: `12:00:0${sequence_id}`, source: 'You', source_type: 'mic',
  chunk_start_time: sequence_id * 3, audio_start_time: sequence_id * 3, audio_end_time: sequence_id * 3 + 2, duration: 2, confidence: 1,
});
async function mount() { await act(async () => { root = create(<TranscriptProvider><Probe /></TranscriptProvider>); }); }
beforeEach(() => {
  recording = false; history = [];
  const values = new Map<string, string>();
  const storage = { getItem: (key: string) => values.get(key) ?? null, setItem: (key: string, value: string) => { values.set(key, value); }, removeItem: (key: string) => { values.delete(key); }, clear() {}, key: () => null, length: 0 };
  globalThis.localStorage = storage;
  globalThis.sessionStorage = { ...storage, getItem: key => key === 'indexeddb_current_meeting_id' ? 'a' : null };
});
afterEach(async () => { await act(async () => root?.unmount()); });

test('typing updates the Stop snapshot before blur and new arrivals preserve corrections', async () => {
  await mount();
  await act(async () => { current.addTranscript(update(0)); });
  const original = { ...current.transcripts[0] };
  await act(async () => {
    current.editTranscriptText(original.id, 'Correct word');
    expect(current.transcriptsRef.current[0]).toEqual({ ...original, text: 'Correct word' });
  });
  await act(async () => { onUpdate(update(1)); current.flushBuffer(); });
  expect(current.transcripts.map(t => t.text)).toEqual(['Correct word', 'Wrong word']);
});

test('native reload history reapplies persisted text by sequence', async () => {
  await mount();
  await act(async () => { current.addTranscript(update(0)); });
  await act(async () => { current.editTranscriptText(current.transcripts[0].id, 'Correct word'); });
  await act(async () => root.unmount());
  recording = true;
  history = [{ ...update(0), id: 'native-id', display_time: '12:00:00', speaker: 'You' }];
  await mount();
  expect(current.transcripts[0]).toMatchObject({ id: 'native-id', text: 'Correct word', speaker: 'You', source_type: 'mic', audio_start_time: 0, audio_end_time: 2 });
});

test('failed persistence cannot modify the Stop snapshot', async () => {
  await mount();
  await act(async () => { current.addTranscript(update(0, true)); current.addTranscript(update(1)); });
  localStorage.setItem = () => { throw new Error('quota'); };
  expect(() => current.editTranscriptText(current.transcripts[1].id, 'Not retained')).toThrow('quota');
  expect(current.transcriptsRef.current.map(t => t.text)).toEqual(['Wrong word', 'Wrong word']);
});

test('completed short Whisper results remain editable when the provider marks them partial', async () => {
  await mount();
  await act(async () => { onUpdate(update(1, true)); current.flushBuffer(); });
  expect(current.transcripts[0].is_partial).toBe(false);
  const id = current.transcripts[0].id;
  await act(async () => { current.editTranscriptText(id, 'Short Whisper correction'); });
  await act(async () => { onUpdate(update(1, true)); current.flushBuffer(); });
  expect(current.transcriptsRef.current[0].text).toBe('Short Whisper correction');
});

test('manual completed-update path also treats the short-window provider flag as finalized', async () => {
  await mount();
  await act(async () => { current.addTranscript(update(0, true)); });
  expect(current.transcripts[0].is_partial).toBe(false);
  await act(async () => { current.editTranscriptText(current.transcripts[0].id, 'Corrected'); });
  expect(current.transcriptsRef.current[0].text).toBe('Corrected');
});

test('late history merges preserve an incoming editable row identity and newer segments', async () => {
  recording = true;
  let resolveHistory!: (lines: any[]) => void;
  history = new Promise(resolve => { resolveHistory = resolve; });
  await mount();
  await act(async () => { onUpdate(update(1)); current.flushBuffer(); });
  const focusedId = current.transcripts[0].id;
  await act(async () => { current.editTranscriptText(focusedId, 'Correction while history loads'); });
  await act(async () => { onUpdate(update(2)); current.flushBuffer(); });
  await act(async () => { resolveHistory([0, 1].map(sequence => ({ ...update(sequence), id: `native-${sequence}`, display_time: '12:00:00', speaker: 'You' }))); });
  expect(current.transcripts.map(t => t.sequence_id)).toEqual([0, 1, 2]);
  expect(current.transcripts[1]).toMatchObject({ id: focusedId, text: 'Correction while history loads' });
});
