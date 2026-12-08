import { beforeEach, expect, test } from 'bun:test';
import { SavedTranscriptEdits } from '../../src/lib/saved-transcript-edits';

beforeEach(() => {
  const values = new Map<string, string>();
  globalThis.localStorage = { getItem: key => values.get(key) ?? null, setItem: (key, value) => { values.set(key, value); }, removeItem: key => { values.delete(key); }, clear() {}, key: () => null, length: 0 };
});
const line = { id: 'line', text: 'Old text', timestamp: 3, endTime: 5, speaker: 'You' };

test('saved edits retain drafts across reload and persist only text without changing segment metadata', async () => {
  let database = 'Old text';
  const save = async (id: string, expected: string, text: string) => {
    expect(id).toBe('line'); expect(expected).toBe(database); database = text;
  };
  const first = new SavedTranscriptEdits('meeting-a', save);
  first.edit(line.id, line.text, 'Corrected\ntext');
  expect(first.apply([line])).toEqual([{ ...line, text: 'Corrected\ntext' }]);
  first.cancelTimers();
  const reloaded = new SavedTranscriptEdits('meeting-a', save);
  expect(reloaded.apply([line])[0].text).toBe('Corrected\ntext');
  let committed: unknown;
  reloaded.subscribe(value => { if (value) committed = value; });
  await reloaded.flush(line.id);
  expect(database).toBe('Corrected\ntext');
  expect(committed).toEqual({ id: 'line', text: 'Corrected\ntext' });
  expect(new SavedTranscriptEdits('meeting-a', save).apply([line])[0].text).toBe('Old text');
});

test('rapid edits serialize behind an in-flight save using the last committed text', async () => {
  const sent: string[][] = [];
  let release!: () => void;
  let database = 'Old text';
  const editor = new SavedTranscriptEdits('meeting-a', async (_, expected, text) => {
    sent.push([expected, text]);
    if (sent.length === 1) await new Promise<void>(resolve => { release = resolve; });
    expect(expected).toBe(database); database = text;
  });
  editor.edit('line', line.text, 'First correction');
  const saving = editor.flush('line');
  editor.edit('line', line.text, 'Latest correction');
  release(); await saving;
  expect(sent).toEqual([['Old text', 'First correction'], ['First correction', 'Latest correction']]);
  expect(database).toBe('Latest correction');
  editor.cancelTimers();
});

test('failed database saves keep the durable draft and can retry on blur', async () => {
  let fail = true;
  let database = 'Old text';
  const editor = new SavedTranscriptEdits('meeting-a', async (_, expected, text) => {
    if (fail) throw new Error('database busy');
    expect(expected).toBe(database); database = text;
  });
  editor.edit('line', line.text, 'Keep my draft');
  await editor.flush('line');
  expect(editor.errors.line).toContain('database busy');
  expect(new SavedTranscriptEdits('meeting-a', async () => {}).apply([line])[0].text).toBe('Keep my draft');
  fail = false; await editor.flush('line');
  expect(database).toBe('Keep my draft'); expect(editor.errors.line).toBeUndefined();
});

test('meeting isolation, empty text and failed local persistence do not lose original data', async () => {
  const editor = new SavedTranscriptEdits('meeting-a', async () => {});
  editor.edit('line', line.text, '');
  expect(editor.apply([line])[0].text).toBe('');
  expect(new SavedTranscriptEdits('meeting-b', async () => {}).apply([line])[0].text).toBe('Old text');
  localStorage.setItem = () => { throw new Error('quota'); };
  expect(() => editor.edit('line', line.text, 'Not retained')).toThrow('quota');
  expect(editor.apply([line])[0].text).toBe('');
  editor.cancelTimers();
});

test('reload after native commit but before its reply replays the uncertain save before newer typing', async () => {
  let database = 'Old text';
  const first = new SavedTranscriptEdits('meeting-a', async (_, expected, text) => {
    expect(expected).toBe(database); database = text;
    await new Promise<void>(() => {}); // The WebView never receives this committed response.
  });
  first.edit('line', line.text, 'Intermediate correction');
  void first.flush('line');
  first.edit('line', line.text, 'Latest correction');
  first.cancelTimers();
  const reloaded = new SavedTranscriptEdits('meeting-a', async (_, expected, text) => {
    if (database !== expected && database !== text) throw new Error('Conflict');
    database = text;
  });
  await reloaded.flush('line');
  expect(database).toBe('Latest correction');
  expect(reloaded.errors.line).toBeUndefined();
});

test('a genuine conflict can be discarded explicitly before editing fresh saved text', async () => {
  let database = 'Changed elsewhere';
  const editor = new SavedTranscriptEdits('meeting-a', async (_, expected, text) => {
    if (database !== expected && database !== text) throw new Error('Conflict');
    database = text;
  });
  editor.edit('line', 'Old text', 'My stale draft');
  await editor.flush('line');
  expect(database).toBe('Changed elsewhere');
  await editor.discard('line');
  expect(editor.apply([{ ...line, text: database }])[0].text).toBe('Changed elsewhere');
  editor.edit('line', database, 'New correction after review');
  await editor.flush('line');
  expect(database).toBe('New correction after review');
});
