'use client';

/**
 * Speaker merges in this meeting that can still be undone, newest first.
 * Hidden when there are none. The parent bumps `refreshKey` after any speaker
 * change or diarization rerun so the list never shows a merge that is gone.
 */
import { useCallback, useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { Undo2 } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { formatRelativePast } from '@/lib/dates';
import { useUserName } from '@/hooks/useUserName';
import { displaySpeaker } from '@/utils/speakerUtils';
import { undoVoiceMerge, type RecentVoiceMerge } from '@/lib/speaker-undo';

/** SQLite writes UTC without a zone; read it as UTC rather than local time. */
const mergedAtDate = (value: string) => {
  const hasZone = /(?:Z|[+-]\d\d:?\d\d)$/.test(value);
  const date = new Date(hasZone ? value : `${value.replace(' ', 'T')}Z`);
  return Number.isNaN(date.getTime()) ? null : date;
};

export function RecentMerges({
  meetingId,
  refreshKey = 0,
  onUndone,
}: {
  meetingId: string;
  refreshKey?: number;
  onUndone?: () => Promise<void> | void;
}) {
  const userName = useUserName();
  const [merges, setMerges] = useState<RecentVoiceMerge[]>([]);
  const [busy, setBusy] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    invoke<RecentVoiceMerge[]>('list_recent_voice_merges', { meetingId })
      .then((list) => !cancelled && setMerges(list ?? []))
      .catch(() => !cancelled && setMerges([]));
    return () => {
      cancelled = true;
    };
  }, [meetingId, refreshKey]);

  const undo = useCallback(
    async (voiceId: string) => {
      setBusy(voiceId);
      try {
        await undoVoiceMerge(meetingId, voiceId, onUndone);
      } finally {
        setBusy(null);
      }
    },
    [meetingId, onUndone],
  );

  if (merges.length === 0) return null;

  return (
    <section aria-label="Recent merges" className="shrink-0 border-b border-af-border px-5 py-2 text-xs text-af-text-3">
      <h3 className="mb-1 font-medium text-af-text-2">Recent merges</h3>
      <ul className="space-y-0.5">
        {merges.map((merge) => {
          const when = mergedAtDate(merge.mergedAt);
          return (
            <li key={merge.voiceId} className="flex items-center gap-2">
              <span className="min-w-0 flex-1 truncate">
                {displaySpeaker(merge.label, userName)} → {displaySpeaker(merge.targetLabel, userName)}
                <span className="ml-2 tabular-nums">
                  {when ? `${formatRelativePast(when)} · ` : ''}
                  {merge.lineCount} line{merge.lineCount === 1 ? '' : 's'}
                </span>
              </span>
              <Button type="button" variant="ghost" size="sm" disabled={busy !== null} onClick={() => void undo(merge.voiceId)}>
                <Undo2 className="mr-1 h-3.5 w-3.5" aria-hidden />
                Undo
              </Button>
            </li>
          );
        })}
      </ul>
    </section>
  );
}
