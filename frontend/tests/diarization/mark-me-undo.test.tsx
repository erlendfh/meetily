import React from 'react';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { afterEach, expect, mock, test } from 'bun:test';
import type { MeetingMetadata, Transcript } from '../../src/types';

const calls: Array<[string, unknown]> = [];
const toasts: Array<{ action?: { label: string; onClick: () => void } }> = [];
const errors: string[] = [];
let mergedVoiceId: string | undefined = 'voice-2';
let undoFails = false;
let refetches = 0;
mock.module('@tauri-apps/api/core', () => ({ invoke: async (command: string, args: unknown) => {
  calls.push([command, args]);
  if (command === 'list_recent_voice_merges') return [];
  if (command === 'rename_meeting_speaker') return { speaker: 'You', count: 3, removedName: false, mergedVoiceId };
  if (command === 'undo_voice_merge' && undoFails) throw new Error('boom');
  return {};
}}));
mock.module('sonner', () => ({ toast: {
  success: (_message: string, options = {}) => toasts.push(options),
  error: (message: string) => errors.push(message),
}}));
mock.module('@/components/Sidebar/SidebarProvider', () => ({ useSidebar: () => ({ setCurrentMeeting: () => {} }) }));
mock.module('@/contexts/ConfigContext', () => ({ useConfig: () => ({ modelConfig: {}, setModelConfig: () => {} }) }));
mock.module('@/contexts/WorkspaceContext', () => ({ useWorkspace: () => ({ people: [] }) }));
mock.module('@/hooks/useUserName', () => ({ useUserName: () => 'Andrew' }));
mock.module('@/hooks/useLabs', () => ({ useLabs: () => ({ labs: {}, ready: true }) }));
mock.module('@/hooks/useWaveform', () => ({ useWaveform: () => null }));
mock.module('@/hooks/useMeetingAudio', () => ({ useMeetingAudio: () => ({ status: 'missing', playing: false }), PLAYBACK_RATES: [], SLOW_PLAYBACK_RATES: [] }));
mock.module('@/lib/analytics', () => ({ default: { trackPageView: () => {} } }));
mock.module('@/lib/workspace-api', () => ({ announceChange: () => {}, getMeetingGroup: async () => null, setMeetingGroup: async () => {} }));
mock.module('@/lib/meeting-actions', () => ({ deleteMeetings: async () => {}, renameMeeting: async () => true }));
for (const [module, name] of [
  ['useSummaryGeneration', 'useSummaryGeneration'],
  ['useTemplates', 'useTemplates'],
  ['useCopyOperations', 'useCopyOperations'],
  ['useMeetingOperations', 'useMeetingOperations'],
]) {
  mock.module(`@/hooks/meeting-details/${module}`, () => ({ [name]: () => ({}) }));
}
// Keep the page's handlers and refresh path real; omit unrelated editors and dialogs.
for (const [module, name] of [
  ['MeetingDetails/TemplateEditorModal', 'TemplateEditorModal'],
  ['MeetingDetails/MeetingExportDialog', 'MeetingExportDialog'],
  ['MeetingDetails/PostCallProcessingDialog', 'PostCallProcessingDialog'],
  ['VirtualizedTranscriptView', 'VirtualizedTranscriptView'],
  ['meeting/MeetingHeader', 'MeetingHeader'],
  ['meeting/MeetingDocument', 'MeetingDocument'],
  ['meeting/AudioPlayerBar', 'AudioPlayerBar'],
  ['people/SpeakerIdentityDialog', 'SpeakerIdentityDialog'],
]) {
  mock.module(`@/components/${module}`, () => ({ [name]: () => null }));
}
const PersonCard = (_props: unknown) => null;
mock.module('@/components/people/PersonCard', () => ({ PersonCard }));
mock.module('framer-motion', () => ({ motion: { div: ({ children }: { children: React.ReactNode }) => <div>{children}</div> } }));
const { default: PageContent } = await import('../../src/app/meeting-details/page-content');
const meeting: MeetingMetadata & { transcripts: Transcript[] } = {
  id: 'm1', title: 'Meeting', created_at: '2026-12-08T10:00:00Z', updated_at: '2026-12-08T10:00:00Z',
  speaker_label_counts: [{ label: 'Speaker 2', count: 3 }, { label: 'You', count: 2 }], transcripts: [],
};
let root: ReactTestRenderer;
afterEach(async () => {
  await act(async () => root?.unmount());
  calls.length = 0; toasts.length = 0; errors.length = 0; refetches = 0;
  mergedVoiceId = 'voice-2'; undoFails = false;
});
async function markMe() {
  await act(async () => { root = create(<PageContent meeting={meeting} summaryData={null} onRefetchTranscripts={async () => { refetches++; }}/>); });
  calls.length = 0;
  await act(async () => root.root.findByType(PersonCard).props.onMarkMe('Speaker 2'));
}

test('This is me shortcut offers merge Undo and refreshes transcript and recent merges after restoring it', async () => {
  await markMe();
  expect(calls).toContainEqual(['rename_meeting_speaker', { meetingId: 'm1', from: 'Speaker 2', to: 'You' }]);
  expect(toasts[0].action?.label).toBe('Undo');
  expect(refetches).toBe(1);
  calls.length = 0;
  await act(async () => toasts[0].action!.onClick());
  expect(calls).toContainEqual(['undo_voice_merge', { meetingId: 'm1', voiceId: 'voice-2' }]);
  expect(calls).toContainEqual(['list_recent_voice_merges', { meetingId: 'm1' }]);
  expect(refetches).toBe(2);
});

test('This is me shortcut does not offer Undo when the backend only renamed the voice', async () => {
  mergedVoiceId = undefined;
  await markMe();
  expect(toasts[0].action).toBeUndefined();
  expect(refetches).toBe(1);
});

test('failed shortcut Undo reports the error without refreshing the transcript', async () => {
  await markMe();
  expect(toasts[0].action?.label).toBe('Undo');
  undoFails = true;
  await act(async () => toasts[0].action!.onClick());
  expect(errors).toEqual(['Could not undo the merge']);
  expect(refetches).toBe(1);
});
