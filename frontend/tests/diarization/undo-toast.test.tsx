import React from 'react';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { afterEach, expect, mock, test } from 'bun:test';
const calls: Array<[string, any]> = [];
const toasts: Array<{message: string; options: any}> = [];
const errors: string[] = [];
let renameResult: any = {};
let undoFails = false;
mock.module('@tauri-apps/api/core', () => ({invoke: async (command: string, args: any) => {
  calls.push([command, args]);
  if (command.startsWith('undo_')) { if (undoFails) throw new Error('boom'); return {}; }
  return {speaker: args.to, count: 3, removedName: false, ...renameResult};
}}));
mock.module('@/contexts/WorkspaceContext', () => ({useWorkspace: () => ({people: [{id:'alice', displayName:'Alice', meetingCount:1}]})}));
mock.module('@/hooks/useUserName', () => ({useUserName: () => 'Andrew'}));
mock.module('@/lib/workspace-api', () => ({announceChange: () => {}}));
mock.module('sonner', () => ({toast: {success: (message: string, options: any) => toasts.push({message, options}), error: (message: string) => errors.push(message)}}));
const wrap = ({children}: any) => <div>{children}</div>;
mock.module('@/components/ui/dialog', () => ({Dialog:wrap, DialogContent:wrap, DialogDescription:wrap, DialogTitle:wrap}));
mock.module('@/components/ui/command', () => ({Command:wrap, CommandEmpty:wrap, CommandGroup:wrap, CommandInput:wrap, CommandList:wrap, CommandItem: (props:any) => <button data-choice={props.value} onClick={props.onSelect}>{props.children}</button>}));
mock.module('@/components/ui/avatar', () => ({Avatar:wrap}));
mock.module('@/components/ui/button', () => ({Button: (props:any) => <button {...props}/> }));
const { SpeakerIdentityDialog } = await import('../../src/components/people/SpeakerIdentityDialog');
let root: ReactTestRenderer;
let undone = 0;
afterEach(async () => {await act(async () => root?.unmount()); calls.length = 0; toasts.length = 0; errors.length = 0; renameResult = {}; undoFails = false; undone = 0;});
async function render(transcriptId?: string, speaker = 'Speaker 2') {
  await act(async () => {root = create(<SpeakerIdentityDialog open onOpenChange={() => {}} speaker={speaker} transcriptId={transcriptId} meetingId="m1" onUndone={() => { undone++; }}/>);});
}
const choose = (value: string) => act(async () => root.root.findAllByType('button').find(b => b.props['data-choice'] === value)!.props.onClick());
test('merge into an existing voice offers Undo that calls undo_voice_merge and refreshes', async () => {
  renameResult = {mergedVoiceId: 'voice-9'};
  await render(); await choose('Alice alice');
  expect(toasts[0].options.action.label).toBe('Undo');
  calls.length = 0;
  await act(async () => toasts[0].options.action.onClick());
  expect(calls).toEqual([['undo_voice_merge', {meetingId: 'm1', voiceId: 'voice-9'}]]);
  expect(undone).toBe(1);
});
test('single-line reassignment offers Undo that calls undo_transcript_reassignment', async () => {
  renameResult = {transcriptId: 't7', slot: 1};
  await render('t7');
  await act(async () => root.root.findAllByType('button').find(b => b.children.includes('Just this line'))!.props.onClick());
  await choose('Alice alice');
  expect(toasts[0].options.action.label).toBe('Undo');
  calls.length = 0;
  await act(async () => toasts[0].options.action.onClick());
  expect(calls).toEqual([['undo_transcript_reassignment', {meetingId: 'm1', transcriptId: 't7', slot: 1}]]);
  expect(undone).toBe(1);
});
test('a plain rename has no Undo, and an undo failure is reported', async () => {
  await render(); await choose('Alice alice');
  expect(toasts[0].options.action).toBeUndefined();
  calls.length = 0; toasts.length = 0; renameResult = {mergedVoiceId: 'v'}; undoFails = true;
  await choose('Alice alice');
  await act(async () => toasts[0].options.action.onClick());
  expect(errors).toEqual(['Could not undo the merge']);
  expect(undone).toBe(0);
});

test('removing a name from just one line offers Undo and refreshes after restoring it', async () => {
  renameResult = {speaker: 'Speaker 4', removedName: true, transcriptId: 't7', slot: 0};
  await render('t7', 'Alice');
  await act(async () => root.root.findAllByType('button').find(b => b.children.includes('Just this line'))!.props.onClick());
  await act(async () => root.root.findAllByType('button').find(b => b.children.includes('Remove name'))!.props.onClick());
  expect(calls).toEqual([['reassign_transcript_speaker', {meetingId: 'm1', transcriptId: 't7', from: 'Alice', to: ''}]]);
  expect(toasts[0].options.action?.label).toBe('Undo');
  calls.length = 0;
  await act(async () => toasts[0].options.action.onClick());
  expect(calls).toEqual([['undo_transcript_reassignment', {meetingId: 'm1', transcriptId: 't7', slot: 0}]]);
  expect(undone).toBe(1);
});

test('removing a name across the meeting does not offer an unsupported Undo', async () => {
  renameResult = {speaker: 'Speaker 4', removedName: true};
  await render(undefined, 'Alice');
  await act(async () => root.root.findAllByType('button').find(b => b.children.includes('Remove name'))!.props.onClick());
  expect(toasts[0].options.action).toBeUndefined();
});
