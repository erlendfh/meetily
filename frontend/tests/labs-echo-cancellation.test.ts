import { describe, expect, test } from 'bun:test';
import { defaultLabsPreferences, labsFeatureVisible } from '../src/lib/labs';

describe('Labs echo cancellation', () => {
  test('is off by default', () => {
    expect(defaultLabsPreferences.echoCancellation).toBe(false);
  });

  test('platform-restricted features are visible only on their platform', () => {
    expect(labsFeatureVisible({ macOnly: true }, 'macos')).toBe(true);
    expect(labsFeatureVisible({ macOnly: true }, 'windows')).toBe(false);
    expect(labsFeatureVisible({ windowsOnly: true }, 'macos')).toBe(false);
    expect(labsFeatureVisible({ windowsOnly: true }, 'windows')).toBe(true);
    expect(labsFeatureVisible({}, 'linux')).toBe(true);
  });
});
