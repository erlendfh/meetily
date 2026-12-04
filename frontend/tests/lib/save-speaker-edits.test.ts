import { beforeEach, expect, test } from 'bun:test';
import {
  editedSpeaker, persistSpeakerRename, persistTurnSpeaker, saveWithSpeakerEdits, speakerEditsForSave, undoSpeakerAlias,
} from '../../src/lib/live-speaker-edits';

beforeEach(() => {
  const values = new Map<string, string>();
  globalThis.localStorage = {
    getItem: key => values.get(key) ?? null,
    setItem: (key, value) => { values.set(key, value); },
    removeItem: key => { values.delete(key); },
    clear: () => values.clear(), key: () => null, get length() { return values.size; },
  };
});

const native = ['Speaker 1', 'Speaker 2', 'Speaker 3', 'You + Speaker 3', 'Speaker 2'];
const lines = () => native.map((label, sequence_id) => ({
  id: `ui-${sequence_id}`, text: `line ${sequence_id}`, sequence_id, speaker: editedSpeaker('m', sequence_id, label), native_speaker: label,
}));

test('the save carries native labels, ordered aliases and turns by sequence id', async () => {
  persistSpeakerRename('m', 'Speaker 1', 'Alice');
  persistSpeakerRename('m', 'Speaker 2', 'Alice');
  persistTurnSpeaker('m', 2, 'Bob');
  let sent: any;
  await saveWithSpeakerEdits('m', lines(), async (payload, edits) => { sent = { payload, edits }; return { meeting_id: 'x' }; });
  expect(sent.payload.map((line: any) => line.speaker)).toEqual(native);
  expect(sent.payload.every((line: any) => !('native_speaker' in line))).toBe(true);
  expect(sent.edits).toEqual({
    aliases: [{ from: 'Speaker 1', to: 'Alice' }, { from: 'Speaker 2', to: 'Alice' }],
    operations: [{ from: 'Speaker 1', to: 'Alice' }, { from: 'Speaker 2', to: 'Alice' }],
    turns: [{ sequence_id: 2, speaker: 'Bob' }],
  });
});

// The native replay (transcript.rs tests) must end on these labels. They are
// editedSpeaker's output for the same native labels and edits, copied there as
// literals, so the two implementations are held to one answer.
test('editedSpeaker shows what the native replay tests expect', () => {
  persistSpeakerRename('m', 'Speaker 1', 'Alice');
  persistSpeakerRename('m', 'Speaker 2', 'Alice');
  persistTurnSpeaker('m', 2, 'Bob');
  expect(native.map((label, i) => editedSpeaker('m', i, label)))
    .toEqual(['Alice', 'Alice', 'Bob', 'You + Speaker 3', 'Alice']); // rename + merge into renamed + turn

  persistSpeakerRename('n', 'Speaker 2', 'Speaker 1');
  persistSpeakerRename('n', 'Speaker 1', 'Alice');
  expect(speakerEditsForSave('n')!.aliases).toEqual([{ from: 'Speaker 2', to: 'Alice' }, { from: 'Speaker 1', to: 'Alice' }]);
  // The flattened aliases lose the direction; the log keeps it for the native replay.
  expect(speakerEditsForSave('n')!.operations).toEqual([{ from: 'Speaker 2', to: 'Speaker 1' }, { from: 'Speaker 1', to: 'Alice' }]);
  expect(['Speaker 1', 'Speaker 2'].map(label => editedSpeaker('n', 0, label))).toEqual(['Alice', 'Alice']); // merge, then rename

  persistTurnSpeaker('o', 0, '');
  persistTurnSpeaker('o', 1, 'You + Alice');
  expect(['Speaker 1', 'Speaker 1', 'Speaker 1'].map((label, i) => editedSpeaker('o', i, label)))
    .toEqual([undefined, 'You + Alice', 'Speaker 1']);
  expect(speakerEditsForSave('o')!.turns).toEqual([{ sequence_id: 0, speaker: '' }, { sequence_id: 1, speaker: 'You + Alice' }]);
});

test('edits are cleared only after the save succeeds', async () => {
  persistSpeakerRename('m', 'Speaker 1', 'Alice');
  await expect(saveWithSpeakerEdits('m', lines(), async () => { throw new Error('disk full'); })).rejects.toThrow('disk full');
  expect(speakerEditsForSave('m')).toBeDefined();
  await saveWithSpeakerEdits('m', lines(), async () => ({ meeting_id: 'x' }));
  expect(speakerEditsForSave('m')).toBeUndefined();
  expect(localStorage.getItem('meetily-speaker-edits:m')).toBeNull();
});

test('without edits the lines are sent as they are, with no edits object', async () => {
  let sent: any;
  await saveWithSpeakerEdits('m', lines(), async (payload, edits) => { sent = { payload, edits }; return {}; });
  expect(sent.edits).toBeUndefined();
  expect(sent.payload.map((line: any) => line.speaker)).toEqual(native);
});

test('a line with no recorded native label keeps its current label', async () => {
  persistSpeakerRename('m', 'Speaker 1', 'Alice');
  let sent: any;
  await saveWithSpeakerEdits('m', [{ id: 'a', sequence_id: 0, speaker: 'Alice' }], async (payload) => { sent = payload; return {}; });
  expect(sent[0].speaker).toBe('Alice');
});

test('a meeting with no id saves unchanged and clears nothing', async () => {
  let sent: any;
  await saveWithSpeakerEdits(null, lines(), async (payload, edits) => { sent = { payload, edits }; return {}; });
  expect(sent.edits).toBeUndefined();
});

test('undoing an alias removes its log entries and keeps log and aliases consistent', () => {
  persistSpeakerRename('m', 'Speaker 2', 'Speaker 1');
  persistSpeakerRename('m', 'Speaker 1', 'Alice');
  persistSpeakerRename('m', 'Speaker 3', 'Bob');
  undoSpeakerAlias('m', 'Speaker 2');
  const edits = speakerEditsForSave('m')!;
  expect(edits.operations).toEqual([{ from: 'Speaker 1', to: 'Alice' }, { from: 'Speaker 3', to: 'Bob' }]);
  expect(edits.aliases).toEqual(edits.operations!);
  expect(['Speaker 1', 'Speaker 2', 'Speaker 3'].map(label => editedSpeaker('m', 0, label)))
    .toEqual(['Alice', 'Speaker 2', 'Bob']);

  // Undoing the last remaining aliases leaves nothing to save.
  undoSpeakerAlias('m', 'Speaker 1');
  undoSpeakerAlias('m', 'Speaker 3');
  expect(speakerEditsForSave('m')).toBeUndefined();
});

test('edits saved without a log keep sending aliases only', () => {
  localStorage.setItem('meetily-speaker-edits:old', JSON.stringify({ aliases: { 'Speaker 2': 'Alice' }, turns: {} }));
  persistSpeakerRename('old', 'Speaker 1', 'Alice');
  const edits = speakerEditsForSave('old')!;
  expect(edits.operations).toBeUndefined();
  expect(edits.aliases).toEqual([{ from: 'Speaker 2', to: 'Alice' }, { from: 'Speaker 1', to: 'Alice' }]);
  undoSpeakerAlias('old', 'Speaker 1');
  expect(speakerEditsForSave('old')!.aliases).toEqual([{ from: 'Speaker 2', to: 'Alice' }]);
});
