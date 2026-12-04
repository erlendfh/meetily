import { invoke } from '@tauri-apps/api/core';
import { toast } from 'sonner';

export interface RecentVoiceMerge {
  voiceId: string;
  label: string;
  targetVoiceId: string;
  targetLabel: string;
  /** SQLite UTC timestamp, with or without a zone suffix. */
  mergedAt: string;
  lineCount: number;
}

/** Fields the native rename/reassign commands add when the change can be undone. */
export interface UndoableSpeakerChange {
  mergedVoiceId?: string | null;
  transcriptId?: string | null;
  slot?: number | null;
}

const reason = (error: unknown) => (error instanceof Error ? error.message : String(error));

export async function undoVoiceMerge(meetingId: string, voiceId: string, onUndone?: () => Promise<void> | void): Promise<boolean> {
  try {
    await invoke('undo_voice_merge', { meetingId, voiceId });
    await onUndone?.();
    return true;
  } catch (error) {
    toast.error('Could not undo the merge', { description: reason(error) });
    return false;
  }
}

export async function undoReassignment(
  meetingId: string,
  transcriptId: string,
  slot: number,
  onUndone?: () => Promise<void> | void,
): Promise<boolean> {
  try {
    await invoke('undo_transcript_reassignment', { meetingId, transcriptId, slot });
    await onUndone?.();
    return true;
  } catch (error) {
    toast.error('Could not undo the change', { description: reason(error) });
    return false;
  }
}

/** The sonner action for a change the native side reported as undoable, if any. */
export function undoToastAction(
  meetingId: string,
  change: UndoableSpeakerChange | null | undefined,
  onUndone?: () => Promise<void> | void,
): { label: string; onClick: () => void } | undefined {
  if (change?.mergedVoiceId) {
    const voiceId = change.mergedVoiceId;
    return { label: 'Undo', onClick: () => void undoVoiceMerge(meetingId, voiceId, onUndone) };
  }
  if (change?.transcriptId && change.slot != null) {
    const { transcriptId, slot } = change;
    return { label: 'Undo', onClick: () => void undoReassignment(meetingId, transcriptId, slot, onUndone) };
  }
  return undefined;
}
