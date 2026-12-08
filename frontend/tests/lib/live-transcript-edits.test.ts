import { beforeEach, expect, test } from 'bun:test';
import { applyTranscriptTextEdits, persistTranscriptText, saveWithTranscriptEdits } from '../../src/lib/live-transcript-edits';

beforeEach(() => {
  const values = new Map<string, string>();
  globalThis.localStorage = {
    getItem: key => values.get(key) ?? null,
    setItem: (key, value) => { values.set(key, value); },
    removeItem: key => { values.delete(key); },
    clear: () => values.clear(), key: () => null, get length() { return values.size; },
  };
});
const line = { id: 'old-ui-id', sequence_id: 0, text: 'Wrong word', speaker: 'You', source_type: 'mic', audio_start_time: 2, audio_end_time: 4 };

test('corrections survive changed UI IDs and preserve timing, speaker and source', () => {
  persistTranscriptText('a', 0, 'Correct word\nSecond line');
  expect(applyTranscriptTextEdits('a', [{ ...line, id: 'native-history-id' }]))
    .toEqual([{ ...line, id: 'native-history-id', text: 'Correct word\nSecond line' }]);
  expect(applyTranscriptTextEdits('b', [line])).toEqual([line]);
  expect(applyTranscriptTextEdits('a', [{ ...line, sequence_id: 1 }])).toEqual([{ ...line, sequence_id: 1 }]);
  expect(line.text).toBe('Wrong word');
});

test('empty corrections stay empty and missing sequence IDs never borrow sequence zero', () => {
  persistTranscriptText('a', 0, '');
  expect(applyTranscriptTextEdits('a', [line])[0].text).toBe('');
  expect(applyTranscriptTextEdits('a', [{ text: 'No sequence' }])[0].text).toBe('No sequence');
  expect(applyTranscriptTextEdits(null, [line])).toEqual([line]);
});

test('final save and recovery apply corrections to raw inputs and retain them on failure', async () => {
  persistTranscriptText('a', 0, 'Correct word');
  await expect(saveWithTranscriptEdits('a', [line], async () => { throw new Error('disk full'); })).rejects.toThrow('disk full');
  expect(applyTranscriptTextEdits('a', [line])[0].text).toBe('Correct word');
  let saved: unknown;
  await saveWithTranscriptEdits('a', [line], async lines => { saved = lines; return 'saved'; });
  expect(saved).toEqual([{ ...line, text: 'Correct word' }]);
  expect(applyTranscriptTextEdits('a', [line])[0].text).toBe('Wrong word');
});

test('storage failure is reported and does not claim a correction was retained', () => {
  localStorage.setItem = () => { throw new Error('quota'); };
  expect(() => persistTranscriptText('a', 0, 'Correct word')).toThrow('quota');
  expect(applyTranscriptTextEdits('a', [line])[0].text).toBe('Wrong word');
});
