import { expect, test } from 'bun:test';
import { transcriptSourceType } from '../../src/lib/transcript-source';

test('capture source is copied independently of the speaker label', () => {
  expect(transcriptSourceType({ source_type: 'mic', source: 'Speaker 2' } as any)).toBe('mic');
  expect(transcriptSourceType({ source_type: 'system' })).toBe('system');
});

test('missing or unknown capture sources are dropped', () => {
  expect(transcriptSourceType({})).toBeUndefined();
  expect(transcriptSourceType({ source_type: 'Mic' })).toBeUndefined();
  expect(transcriptSourceType({ source_type: null })).toBeUndefined();
});
