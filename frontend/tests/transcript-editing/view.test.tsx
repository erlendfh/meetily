import React from 'react';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { afterEach, expect, mock, test } from 'bun:test';
Object.assign(globalThis, { React });
let scrollOptions: any;
let virtualOptions: any;
mock.module('@/hooks/useAutoScroll', () => ({ useAutoScroll: (options: any) => { scrollOptions = options; } }));
mock.module('@/hooks/useUserName', () => ({ useUserName: () => 'You' }));
mock.module('@tanstack/react-virtual', () => ({
  defaultRangeExtractor: ({ startIndex, endIndex }: any) => Array.from({ length: endIndex - startIndex + 1 }, (_, i) => startIndex + i),
  useVirtualizer: (options: any) => {
    virtualOptions = options;
    return { getVirtualItems: () => Array.from({ length: options.count }, (_, index) => ({ index, start: index * 70 })), getTotalSize: () => options.count * 70, measureElement() {}, scrollToIndex() {} };
  },
}));
mock.module('framer-motion', () => ({ motion: { div: ({ children, initial, animate, transition, ...props }: any) => <div {...props}>{children}</div> } }));
const { VirtualizedTranscriptView } = await import('../../src/components/VirtualizedTranscriptView');
let root: ReactTestRenderer;
afterEach(async () => { await act(async () => root?.unmount()); });
const segments = (count: number) => Array.from({ length: count }, (_, i) => ({ id: `s${i}`, timestamp: i * 2, endTime: i * 2 + 1, text: `um Line ${i}`, speaker: 'You', isPartial: i === 1 }));

test('completed segments are directly editable, with immediate input and no edit actions', async () => {
  const corrected = new Map<string, string>();
  await act(async () => { root = create(<VirtualizedTranscriptView segments={segments(3)} isRecording onTextChange={(id, text) => corrected.set(id, text)} />); });
  const fields = root.root.findAllByType('textarea');
  expect(fields).toHaveLength(2);
  expect(root.root.findAllByType('button')).toHaveLength(0);
  await act(async () => { fields[0].props.onFocus(); });
  expect(fields[0].props.value).toBe('um Line 0');
  await act(async () => { fields[0].props.onChange({ currentTarget: { value: 'Corrected\ntext' } }); });
  expect(corrected.get('s0')).toBe('Corrected\ntext');
  expect(fields[0].props.value).toBe('Corrected\ntext');
  expect(scrollOptions.disableAutoScroll).toBe(true);
});

test('incoming segments and virtualization threshold keep the same focused editor mounted', async () => {
  const onTextChange = () => {};
  await act(async () => { root = create(<VirtualizedTranscriptView segments={segments(9)} isRecording onTextChange={onTextChange} />); });
  const first = root.root.findAllByType('textarea')[0];
  await act(async () => { first.props.onFocus(); first.props.onChange({ currentTarget: { value: 'My correction' } }); });
  await act(async () => { root.update(<VirtualizedTranscriptView segments={segments(11)} isRecording onTextChange={onTextChange} />); });
  expect(root.root.findAllByType('textarea')[0]).toBe(first);
  expect(first.props.value).toBe('My correction');
  expect(virtualOptions.rangeExtractor({ startIndex: 5, endIndex: 8 })).toEqual([0, 5, 6, 7, 8]);
});

test('failed persistence retains draft, reports failure, and retries on blur', async () => {
  let fail = true;
  let saved: string | undefined;
  await act(async () => { root = create(<VirtualizedTranscriptView segments={segments(1)} onTextChange={(_, text) => { if (fail) throw new Error('quota'); saved = text; }} />); });
  const field = root.root.findByType('textarea');
  await act(async () => { field.props.onFocus(); field.props.onChange({ currentTarget: { value: 'Keep this draft' } }); });
  expect(root.root.findByProps({ role: 'alert' }).children.join('')).toContain('Could not save');
  expect(field.props.value).toBe('Keep this draft');
  fail = false;
  await act(async () => { field.props.onBlur(); });
  expect(saved).toBe('Keep this draft');
  expect(root.root.findAllByProps({ role: 'alert' })).toHaveLength(0);
});

test('failed drafts remain pinned after blur and while another segment is focused', async () => {
  await act(async () => { root = create(<VirtualizedTranscriptView segments={segments(15)} onTextChange={() => { throw new Error('quota'); }} />); });
  const fields = root.root.findAllByType('textarea');
  await act(async () => { fields[0].props.onFocus(); fields[0].props.onChange({ currentTarget: { value: 'Unsaved draft' } }); });
  await act(async () => { fields[0].props.onBlur(); fields[1].props.onFocus(); });
  expect(virtualOptions.rangeExtractor({ startIndex: 10, endIndex: 12 })).toEqual([0, 2, 10, 11, 12]);
  expect(fields[0].props.value).toBe('Unsaved draft');
});

test('saved-meeting errors are shown next to the text and leaving the field retries persistence', async () => {
  let retryId: string | undefined;
  await act(async () => { root = create(<VirtualizedTranscriptView segments={segments(1)} onTextChange={() => {}} onTextBlur={id => { retryId = id; }} textSaveErrors={{ s0: 'Could not save: database busy. Draft retained.' }} />); });
  expect(root.root.findByProps({ role: 'alert' }).children.join('')).toContain('database busy');
  const field = root.root.findByType('textarea');
  expect(field.props['aria-invalid']).toBe(true);
  await act(async () => field.props.onBlur());
  expect(retryId).toBe('s0');
});

for (const textMode of ['tidy', 'clean', 'verbatim'] as const) {
  test(`${textMode} preserves Norwegian words before, during, and after focusing the editor`, async () => {
    const writes: string[] = [];
    const norwegian = [{ id: 'no', timestamp: 0, text: 'Dette er en prøve.', speaker: 'You' }];
    await act(async () => { root = create(<VirtualizedTranscriptView segments={norwegian} textMode={textMode} onTextChange={(_, text) => writes.push(text)} />); });
    const field = root.root.findByType('textarea');
    expect(field.props.value).toBe('Dette er en prøve.');
    await act(async () => field.props.onFocus());
    expect(field.props.value).toBe('Dette er en prøve.');
    await act(async () => field.props.onBlur());
    expect(field.props.value).toBe('Dette er en prøve.');
    expect(writes).toEqual([]);
  });
}

test('consecutive editable segments share one speaker/timestamp header while edits keep their segment ID', async () => {
  const lines = ['Alice', 'Alice', 'Bob', 'Bob', 'Alice'].map((speaker, i) => ({
    id: `line-${i}`, timestamp: i * 2, endTime: i * 2 + 1, text: `Original ${i}`, speaker,
  }));
  const edits: Array<[string, string]> = [];
  const seeks: number[] = [];
  await act(async () => { root = create(<VirtualizedTranscriptView segments={lines} onSpeakerClick={() => {}} onSeek={time => seeks.push(time)} onTextChange={(id, text) => edits.push([id, text])} />); });
  const buttons = root.root.findAllByType('button');
  const names = buttons.filter(button => !button.props['aria-label']);
  expect(names.map(button => button.children.join(''))).toEqual(['Alice', 'Bob', 'Alice']);
  const timestamps = buttons.filter(button => button.props['aria-label']?.startsWith('Play from'));
  expect(timestamps.map(button => button.props['aria-label'])).toEqual(['Play from 00:00', 'Play from 00:04', 'Play from 00:08']);
  const fields = root.root.findAllByType('textarea');
  expect(fields.map(field => field.props.value)).toEqual(['Original 0', 'Original 1', 'Original 2', 'Original 3', 'Original 4']);
  await act(async () => { fields[1].props.onFocus(); fields[1].props.onChange({ currentTarget: { value: 'Corrected second segment' } }); });
  expect(edits).toEqual([['line-1', 'Corrected second segment']]);
  expect(fields[0].props.value).toBe('Original 0');
  await act(async () => timestamps[1].props.onClick());
  expect(seeks).toEqual([4]);
  expect(lines[1]).toEqual({ id: 'line-1', timestamp: 2, endTime: 3, text: 'Original 1', speaker: 'Alice' });
});

test('editable grouping uses the previous 2.5 second gap rule and keeps overlapping rows separate', async () => {
  const lines = [
    { id: 'a', timestamp: 0, endTime: 1, text: 'A', speaker: 'Alice' },
    { id: 'b', timestamp: 3.5, endTime: 4.5, text: 'B', speaker: 'Alice' },
    { id: 'c', timestamp: 7.01, endTime: 8, text: 'C', speaker: 'Alice' },
    { id: 'd', timestamp: 7.5, endTime: 9, text: 'D', speaker: 'Alice' },
  ];
  await act(async () => { root = create(<VirtualizedTranscriptView segments={lines} onSpeakerClick={() => {}} onTextChange={() => {}} />); });
  expect(root.root.findAllByType('button').map(button => button.children.join(''))).toEqual(['Alice', 'Alice', 'Alice']);
  expect(root.root.findAllByType('textarea')).toHaveLength(4);
});

test('regrouping speaker runs keeps a failed member draft mounted and pinned', async () => {
  const lines = ['Alice', 'Bob', 'Alice'].map((speaker, i) => ({ id: `r${i}`, timestamp: i * 2, endTime: i * 2 + 1, text: `Line ${i}`, speaker }));
  const onTextChange = () => { throw new Error('quota'); };
  await act(async () => { root = create(<VirtualizedTranscriptView segments={lines} onSpeakerClick={() => {}} onTextChange={onTextChange} />); });
  const middle = root.root.findAllByType('textarea')[1];
  await act(async () => { middle.props.onFocus(); middle.props.onChange({ currentTarget: { value: 'Retain this correction' } }); middle.props.onBlur(); });
  await act(async () => { root.update(<VirtualizedTranscriptView segments={lines.map(line => ({ ...line, speaker: 'Alice' }))} onSpeakerClick={() => {}} onTextChange={onTextChange} />); });
  expect(root.root.findAllByType('button').map(button => button.children.join(''))).toEqual(['Alice']);
  expect(root.root.findAllByType('textarea')[1]).toBe(middle);
  expect(middle.props.value).toBe('Retain this correction');
  expect(root.root.findAllByProps({ role: 'alert' })).toHaveLength(1);
  expect(virtualOptions.rangeExtractor({ startIndex: 2, endIndex: 2 })).toEqual([1, 2]);
});

test('shared speaker controls target the selected continuation after blur', async () => {
  const lines = [
    { id: 'first', timestamp: 0, endTime: 1, text: 'First', speaker: 'Alice' },
    { id: 'second', timestamp: 2, endTime: 3, text: 'Second', speaker: 'Alice' },
    { id: 'other', timestamp: 4, endTime: 5, text: 'Other', speaker: 'Bob' },
  ];
  const identified: string[] = [];
  await act(async () => { root = create(<VirtualizedTranscriptView segments={lines} onTextChange={() => {}} onSpeakerClick={(_, id) => identified.push(id)} />); });
  const continuation = root.root.findAllByType('textarea')[1];
  await act(async () => continuation.props.onFocus());
  await act(async () => continuation.props.onBlur());
  const speakers = root.root.findAllByType('button');
  await act(async () => speakers[0].props.onClick({ currentTarget: {} }));
  await act(async () => speakers[1].props.onClick({ currentTarget: {} }));
  expect(identified).toEqual(['second', 'other']);
});

test('live speaker reassignment also follows the selected segment within a shared bubble', async () => {
  const lines = [0, 1].map(i => ({ id: `live-${i}`, timestamp: i * 2, endTime: i * 2 + 1, text: `Line ${i}`, speaker: 'Alice' }));
  let target: string | undefined;
  await act(async () => { root = create(<VirtualizedTranscriptView segments={lines} onTextChange={() => {}} onRenameSpeaker={(_, id) => { target = id; }} />); });
  const field = root.root.findAllByType('textarea')[1];
  await act(async () => { field.props.onFocus(); field.props.onBlur(); });
  await act(async () => root.root.findByType('button').props.onClick({ currentTarget: {} }));
  expect(target).toBe('live-1');
});
