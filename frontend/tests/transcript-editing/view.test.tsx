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
