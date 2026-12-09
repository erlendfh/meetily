'use client';

/**
 * The transcript renderer for both the live recorder and the meeting page.
 *
 * Rows are virtualized with @tanstack/react-virtual so multi-hour meetings
 * stay responsive: only visible turns are mounted. Consecutive lines from one
 * speaker merge into a single turn (live VAD emits many short fragments).
 *
 * On the meeting page the view is linked to playback: the turn being played
 * is highlighted (and followed if asked), timestamps seek the audio, speaker
 * names open a person card, and a search hit can be flashed into view.
 *
 * ⚠️ Speaker labels only appear if every converter copies `speaker`:
 *   1. `app/_components/TranscriptPanel.tsx`            (live)
 *   2. `components/MeetingDetails/TranscriptPanel.tsx`  (non-paginated)
 *   3. `hooks/usePaginatedTranscripts.ts`               (paginated)
 */

import { memo, startTransition, useCallback, useEffect, useMemo, useReducer, useRef, useState } from 'react';
import { defaultRangeExtractor, useVirtualizer } from '@tanstack/react-virtual';
import { motion } from 'framer-motion';
import { GitMerge, Mic } from 'lucide-react';
import { useAutoScroll } from '@/hooks/useAutoScroll';
import { useTranscriptStreaming } from '@/hooks/useTranscriptStreaming';
import { useUserName } from '@/hooks/useUserName';
import { TranscriptSegmentData } from '@/types';
import { Spinner } from '@/components/ui/spinner';
import { EditableTranscriptText } from '@/components/EditableTranscriptText';
import { cn } from '@/lib/utils';
import { cleanTranscriptText } from '@/lib/labs';
import { displaySpeaker, isUserSpeaker, speakerColor, speakerColorIndexMap, speakerColorValue, speakerDot, speakerKey } from '@/utils/speakerUtils';

/**
 * How line text is shown. `tidy` drops filler words (the default); with Labs
 * clean transcript on, the meeting page switches between `clean` (fillers
 * and stutters dropped) and `verbatim` (every word). Saved text never changes.
 */
export type TranscriptTextMode = 'tidy' | 'clean' | 'verbatim';

export interface VirtualizedTranscriptViewProps {
  segments: TranscriptSegmentData[];
  isRecording?: boolean;
  isPaused?: boolean;
  isProcessing?: boolean;
  isStopping?: boolean;
  /** Typewriter effect for the newest live line. */
  enableStreaming?: boolean;
  showConfidence?: boolean;
  /** Never auto-scroll (the meeting page scrolls on the user's terms). */
  disableAutoScroll?: boolean;

  hasMore?: boolean;
  isLoadingMore?: boolean;
  totalCount?: number;
  loadedCount?: number;
  onLoadMore?: () => void;

  /** Clicking a speaker name. Receives the element to anchor a card on. */
  onSpeakerClick?: (speaker: string, segmentId: string, anchor: HTMLElement) => void;
  /** Fallbacks used when `onSpeakerClick` is not given. */
  onRenameSpeaker?: (speaker: string, segmentId: string) => void;
  onMergeSpeaker?: (speaker: string) => void;

  /** Playback position in seconds; the matching turn is highlighted. */
  playbackTime?: number | null;
  /** Keep the playing turn in view. */
  followPlayback?: boolean;
  /** Timestamp clicked. */
  onSeek?: (seconds: number) => void;
  /** Scroll to and briefly flash the turn containing this line. */
  highlightSegmentId?: string | null;
  /** Empty state for the idle recorder (it shows its own home content). */
  emptyState?: React.ReactNode;
  /** Space kept clear under the last line, e.g. for a floating control bar (px). */
  bottomInset?: number;
  textMode?: TranscriptTextMode;
  /** Colour slot per speaker key (speakerColorIndexMap). Worked out from the lines when not given. */
  colorIndices?: Map<string, number>;
  /** Synchronous recording-scoped correction; throwing keeps the draft unsaved. */
  onTextChange?: (segmentId: string, text: string) => void;
  onTextBlur?: (segmentId: string) => void;
  onTextDiscard?: (segmentId: string) => Promise<void>;
  textSaveErrors?: Record<string, string>;
  editingDisabled?: boolean;
}

const VIRTUALIZATION_THRESHOLD = 10;

interface Turn extends TranscriptSegmentData {
  memberIds: string[];
}

function clock(seconds: number | undefined): string {
  if (seconds === undefined || !Number.isFinite(seconds)) return '--:--';
  const total = Math.max(0, Math.floor(seconds));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  return h > 0 ? `${h}:${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}` : `${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}`;
}

// `er` is a Norwegian verb, so it cannot be removed as a generic hesitation.
const FILLERS = /\b(?:uh|um|ah|hmm|hm|eh)\b[,\s]*/gi;

function cleanFillers(text: string): string {
  return text.replace(FILLERS, ' ').replace(/\s+/g, ' ').trim();
}

function shownText(text: string, mode: TranscriptTextMode): string {
  if (mode === 'verbatim') return text;
  return mode === 'clean' ? cleanTranscriptText(text) : cleanFillers(text);
}

/** Visual grouping never joins overlapping turns or crosses a speaker change. */
function sharesSpeakerBubble(previous: TranscriptSegmentData | undefined, next: TranscriptSegmentData, maxGapSecs = 2.5): boolean {
  if (!previous) return false;
  const gap = next.timestamp - (previous.endTime ?? previous.timestamp);
  return speakerKey(previous.speaker) === speakerKey(next.speaker) && gap >= 0 && gap <= maxGapSecs;
}

/** Read-only turns can join text; editable rows share only the visual surface. */
function mergeTurns(segments: TranscriptSegmentData[], maxGapSecs = 2.5): Turn[] {
  const out: Turn[] = [];
  for (const segment of segments) {
    const last = out[out.length - 1];
    if (last && sharesSpeakerBubble(last, segment, maxGapSecs)) {
      last.text = `${last.text.trim()} ${segment.text.trim()}`.replace(/\s+/g, ' ').trim();
      last.endTime = segment.endTime ?? segment.timestamp;
      last.memberIds.push(segment.id);
      if (segment.confidence != null) last.confidence = Math.min(last.confidence ?? 1, segment.confidence);
    } else {
      out.push({ ...segment, memberIds: [segment.id] });
    }
  }
  return out;
}

function activeTurnIndex(turns: Turn[], time: number | null | undefined): number {
  if (time == null || turns.length === 0) return -1;
  let lo = 0;
  let hi = turns.length - 1;
  let found = -1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (turns[mid].timestamp <= time + 0.05) {
      found = mid;
      lo = mid + 1;
    } else {
      hi = mid - 1;
    }
  }
  if (found === -1) return -1;
  const turn = turns[found];
  const end = turn.endTime ?? turn.timestamp;
  // Between turns, keep the last one lit until the next starts.
  return time <= end + 4 || found === turns.length - 1 || turns[found + 1].timestamp > time ? found : -1;
}

const TurnRow = memo(function TurnRow({
  turn,
  text,
  textMode,
  colorIndex,
  isStreaming,
  userName,
  active,
  startsGroup,
  endsGroup,
  flash,
  onSpeakerClick,
  onRenameSpeaker,
  onMergeSpeaker,
  onSeek,
  onTextChange,
  onTextBlur,
  onTextDiscard,
  saveError,
  editingDisabled,
  onEditingChange,
  onUnsavedChange,
}: {
  turn: Turn;
  text: string;
  textMode: TranscriptTextMode;
  /** The speaker's colour slot in this meeting, kept through renames. */
  colorIndex?: number;
  isStreaming: boolean;
  userName: string;
  active: boolean;
  startsGroup: boolean;
  endsGroup: boolean;
  flash: boolean;
  onSpeakerClick?: VirtualizedTranscriptViewProps['onSpeakerClick'];
  onRenameSpeaker?: VirtualizedTranscriptViewProps['onRenameSpeaker'];
  onMergeSpeaker?: VirtualizedTranscriptViewProps['onMergeSpeaker'];
  onSeek?: VirtualizedTranscriptViewProps['onSeek'];
  onTextChange?: VirtualizedTranscriptViewProps['onTextChange'];
  onTextBlur?: VirtualizedTranscriptViewProps['onTextBlur'];
  onTextDiscard?: VirtualizedTranscriptViewProps['onTextDiscard'];
  saveError?: string;
  editingDisabled?: boolean;
  onEditingChange: (segmentId: string, focused: boolean) => void;
  onUnsavedChange: (segmentId: string, unsaved: boolean) => void;
}) {
  const speaker = turn.speaker;
  const isYou = isUserSpeaker(speaker);
  const label = speaker ? displaySpeaker(speaker, userName) : '';
  const shown = shownText(text, textMode) || (text.trim() === '' ? '[Silence]' : text);
  const clickable = !!speaker && (!!onSpeakerClick || !!onRenameSpeaker);

  return (
    <div id={`segment-${turn.id}`} className={cn('flex', !startsGroup && '-mt-px', endsGroup && 'pb-3', isYou ? 'justify-end pl-8' : 'justify-start pr-8')}>
      <div className={cn('flex min-w-0 max-w-[92%] flex-col gap-1', onTextChange && 'w-full', isYou ? 'items-end' : 'items-start')}>
        {startsGroup && <div className={cn('flex items-center gap-2', isYou && 'flex-row-reverse')}>
          <span aria-hidden className={cn('h-2 w-2 shrink-0 rounded-full', speakerDot(speaker, colorIndex))} />
          {speaker && (
            <span className="group/speaker flex items-center gap-1">
              {clickable ? (
                <button
                  type="button"
                  title={onTextChange ? 'Click a transcript segment, then use this name to change its speaker.' : undefined}
                  onClick={(event) =>
                    onSpeakerClick ? onSpeakerClick(speaker, turn.id, event.currentTarget) : onRenameSpeaker?.(speaker, turn.id)
                  }
                  className={cn(
                    'rounded px-0.5 text-xs font-semibold transition-colors hover:bg-af-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-af-accent/60',
                    speakerColor(speaker, colorIndex),
                  )}
                >
                  {label}
                </button>
              ) : (
                <span className={cn('text-xs font-semibold', speakerColor(speaker, colorIndex))}>{label}</span>
              )}
              {!onSpeakerClick && onMergeSpeaker && (
                <button
                  type="button"
                  onClick={() => onMergeSpeaker(speaker)}
                  aria-label={`Merge ${label} into another speaker`}
                  className="rounded p-0.5 text-af-text-4 opacity-0 transition-opacity hover:text-af-accent group-hover/speaker:opacity-100"
                >
                  <GitMerge size={12} />
                </button>
              )}
            </span>
          )}
          {onSeek ? (
            <button
              type="button"
              onClick={() => onSeek(turn.timestamp)}
              className="rounded px-1 text-[11px] tabular-nums text-af-text-4 transition-colors hover:bg-af-hover hover:text-af-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-af-accent/60"
              aria-label={`Play from ${clock(turn.timestamp)}`}
            >
              {clock(turn.timestamp)}
            </button>
          ) : (
            <span className="text-[11px] tabular-nums text-af-text-4">{clock(turn.timestamp)}</span>
          )}
        </div>}
        <div
          className={cn(
            'border-x px-3.5 transition-[box-shadow,border-color,background-color] duration-200',
            startsGroup && 'rounded-t-2xl border-t pt-2',
            endsGroup && 'rounded-b-2xl border-b pb-2',
            onTextChange && 'w-full',
            // Others' bubbles carry a faint wash of their colour (globals.css).
            isYou ? 'af-user-bubble border-af-accent/25' : 'af-speaker-bubble',
            startsGroup && (isYou ? 'rounded-tr-md' : 'rounded-tl-md'),
            active && 'border-af-accent/60',
            // A shadow on every segment would draw seams inside a shared bubble.
            active && startsGroup && endsGroup && 'shadow-[0_0_0_3px_rgb(var(--af-accent-rgb)/0.14)]',
            flash && 'animate-af-flash',
          )}
          style={isYou ? undefined : ({ '--chip': speakerColorValue(speaker, colorIndex) } as React.CSSProperties)}
        >
          {onTextChange && !turn.isPartial ? (
            <EditableTranscriptText
              text={turn.text}
              displayText={shownText(turn.text, textMode)}
              label={`Transcript at ${clock(turn.timestamp)}`}
              readOnly={editingDisabled}
              saveError={saveError}
              onChange={next => onTextChange(turn.id, next)}
              onBlur={() => onTextBlur?.(turn.id)}
              onDiscard={onTextDiscard ? () => onTextDiscard(turn.id) : undefined}
              onFocusChange={focused => onEditingChange(turn.id, focused)}
              onUnsavedChange={unsaved => onUnsavedChange(turn.id, unsaved)}
            />
          ) : <p className={cn('whitespace-pre-wrap text-sm leading-relaxed text-af-text', isStreaming && 'opacity-80')}>{shown}</p>}
        </div>
      </div>
    </div>
  );
});

export const VirtualizedTranscriptView: React.FC<VirtualizedTranscriptViewProps> = ({
  segments,
  isRecording = false,
  isPaused = false,
  isProcessing = false,
  isStopping = false,
  enableStreaming = false,
  disableAutoScroll = false,
  hasMore = false,
  isLoadingMore = false,
  totalCount = 0,
  loadedCount = 0,
  onLoadMore,
  onSpeakerClick,
  onRenameSpeaker,
  onMergeSpeaker,
  playbackTime,
  followPlayback = false,
  onSeek,
  highlightSegmentId,
  emptyState,
  bottomInset = 0,
  textMode = 'tidy',
  colorIndices: givenColorIndices,
  onTextChange,
  onTextBlur,
  onTextDiscard,
  textSaveErrors,
  editingDisabled = false,
}) => {
  const userName = useUserName();
  // Keep editable rows keyed by segment even when their surfaces join. Moving
  // editors into a newly merged parent would lose focus or failed local drafts
  // when incoming history or speaker changes regroup the run.
  const turns = useMemo(() => onTextChange
    ? segments.map(segment => ({ ...segment, memberIds: [segment.id] }))
    : mergeTurns(segments), [segments, onTextChange]);
  const groupStarts = useMemo(() => {
    let start = 0;
    return turns.map((turn, index) => {
      if (!onTextChange || !sharesSpeakerBubble(turns[index - 1], turn)) start = index;
      return start;
    });
  }, [turns, onTextChange]);
  const [editingSegmentId, setEditingSegmentId] = useState<string | null>(null);
  const lastSelectedSegment = useRef<string | null>(null);
  const [unsavedSegmentIds, setUnsavedSegmentIds] = useState<Set<string>>(() => new Set());
  const editingIndex = editingSegmentId ? turns.findIndex(turn => turn.id === editingSegmentId) : -1;
  const onEditingChange = useCallback((id: string, focused: boolean) => {
    // A speaker-button click blurs the field first. Keep its selection so the
    // shared header can still correct a continuation rather than only row one.
    if (focused) lastSelectedSegment.current = id;
    setEditingSegmentId(current => focused ? id : current === id ? null : current);
  }, []);
  const onUnsavedChange = useCallback((id: string, unsaved: boolean) => {
    setUnsavedSegmentIds(current => {
      if (current.has(id) === unsaved) return current;
      const next = new Set(current);
      if (unsaved) next.add(id);
      else next.delete(id);
      return next;
    });
  }, []);
  const pinnedIndices = useMemo(() => turns.flatMap((turn, index) =>
    index === editingIndex || unsavedSegmentIds.has(turn.id) ? [index] : []), [turns, editingIndex, unsavedSegmentIds]);
  const rangeExtractor = useCallback((range: Parameters<typeof defaultRangeExtractor>[0]) => {
    const indices = defaultRangeExtractor(range);
    // Pin a focused field even when it leaves the overscan range. Virtualizer
    // unmounting must not destroy a selection, IME composition, or failed draft.
    return pinnedIndices.length === 0 ? indices : [...new Set([...indices, ...pinnedIndices])].sort((a, b) => a - b);
  }, [pinnedIndices]);
  // One colour per speaker in first-spoken order, so a renamed speaker keeps theirs.
  const ownColorIndices = useMemo(
    () => speakerColorIndexMap(turns.map((turn) => turn.speaker ?? '').filter(Boolean)),
    [turns],
  );
  const colorIndices = givenColorIndices ?? ownColorIndices;
  const scrollRef = useRef<HTMLDivElement>(null);
  const loadMoreTriggerRef = useRef<HTMLDivElement>(null);
  const [, rerender] = useReducer((x: number) => x + 1, 0);

  const virtualizer = useVirtualizer({
    count: turns.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => 64,
    // Heights are cached per turn, not per position. When a relabel (a
    // rename, or diarization after the call) merges two turns, the turns
    // after it move up a slot; keyed by position they kept the old slot's
    // height and overlapped the bubble above.
    getItemKey: (index) => turns[index]?.id ?? index,
    // The default rounds row heights. Fractional line heights then leave a
    // visible half-pixel seam between adjoining pieces of one speaker bubble.
    measureElement: (element, entry) => entry?.borderBoxSize?.[0]?.blockSize ?? element.getBoundingClientRect().height,
    overscan: 10,
    rangeExtractor,
    onChange: () => startTransition(() => rerender()),
  });

  useAutoScroll({
    scrollRef,
    segments: turns,
    isRecording,
    isPaused,
    virtualizer,
    virtualizationThreshold: onTextChange ? 0 : VIRTUALIZATION_THRESHOLD,
    disableAutoScroll: disableAutoScroll || editingSegmentId !== null,
  });

  const { streamingSegmentId, getDisplayText } = useTranscriptStreaming(turns, isRecording, enableStreaming && !onTextChange);
  // Keep one rendering tree from the first editable line: crossing the normal
  // ten-row threshold would otherwise remount the focused textarea.
  const useVirtualization = !!onTextChange || turns.length >= VIRTUALIZATION_THRESHOLD;
  const activeIndex = useMemo(() => activeTurnIndex(turns, playbackTime), [turns, playbackTime]);
  const flashIndex = useMemo(
    () => (highlightSegmentId ? turns.findIndex((turn) => turn.memberIds.includes(highlightSegmentId)) : -1),
    [turns, highlightSegmentId],
  );

  const scrollToTurn = (index: number) => {
    if (index < 0) return;
    if (useVirtualization) {
      virtualizer.scrollToIndex(index, { align: 'center' });
    } else {
      document.getElementById(`segment-${turns[index].id}`)?.scrollIntoView({ block: 'center', behavior: 'smooth' });
    }
  };

  // Follow playback.
  const lastFollowed = useRef(-1);
  useEffect(() => {
    if (!followPlayback || editingSegmentId !== null || activeIndex < 0 || activeIndex === lastFollowed.current) return;
    lastFollowed.current = activeIndex;
    scrollToTurn(activeIndex);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [followPlayback, activeIndex, editingSegmentId]);

  // Deep link: bring the matching turn into view once it is loaded.
  const flashedFor = useRef<string | null>(null);
  useEffect(() => {
    if (!highlightSegmentId || flashIndex < 0 || flashedFor.current === highlightSegmentId) return;
    flashedFor.current = highlightSegmentId;
    requestAnimationFrame(() => scrollToTurn(flashIndex));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [highlightSegmentId, flashIndex]);

  // Infinite scroll.
  useEffect(() => {
    if (!onLoadMore || !hasMore || isLoadingMore || isRecording || turns.length === 0) return;
    const trigger = loadMoreTriggerRef.current;
    if (!trigger) return;
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries[0].isIntersecting && hasMore && !isLoadingMore) onLoadMore();
      },
      { root: null, rootMargin: '100px', threshold: 0 },
    );
    observer.observe(trigger);
    return () => observer.disconnect();
  }, [hasMore, isLoadingMore, onLoadMore, isRecording, turns.length]);

  useEffect(() => {
    if (!onLoadMore || !hasMore || isLoadingMore || isRecording) return;
    const element = scrollRef.current;
    if (!element) return;
    let ticking = false;
    const onScroll = () => {
      if (ticking || isLoadingMore || !hasMore) return;
      ticking = true;
      requestAnimationFrame(() => {
        const { scrollTop, scrollHeight, clientHeight } = element;
        if (scrollHeight - scrollTop - clientHeight < 200 && hasMore && !isLoadingMore) onLoadMore();
        ticking = false;
      });
    };
    element.addEventListener('scroll', onScroll, { passive: true });
    return () => element.removeEventListener('scroll', onScroll);
  }, [onLoadMore, hasMore, isLoadingMore, isRecording]);

  const speakerSegmentAt = (index: number) => {
    const selected = turns.findIndex(line => line.id === lastSelectedSegment.current);
    return selected >= 0 && groupStarts[selected] === groupStarts[index] ? turns[selected].id : turns[index].id;
  };

  const row = (turn: Turn, index: number) => (
    <TurnRow
      turn={turn}
      text={getDisplayText(turn)}
      textMode={textMode}
      colorIndex={turn.speaker ? colorIndices.get(speakerKey(turn.speaker)) : undefined}
      isStreaming={streamingSegmentId === turn.id}
      userName={userName}
      active={activeIndex >= 0 && groupStarts[index] === groupStarts[activeIndex]}
      startsGroup={groupStarts[index] === index}
      endsGroup={index === turns.length - 1 || groupStarts[index + 1] !== groupStarts[index]}
      flash={index === flashIndex}
      onSpeakerClick={onSpeakerClick ? (speaker, _id, anchor) => {
        onSpeakerClick(speaker, speakerSegmentAt(index), anchor);
      } : undefined}
      onRenameSpeaker={onRenameSpeaker ? (speaker) => {
        onRenameSpeaker(speaker, speakerSegmentAt(index));
      } : undefined}
      onMergeSpeaker={onMergeSpeaker}
      onSeek={onSeek}
      onTextChange={onTextChange}
      onTextBlur={onTextBlur}
      onTextDiscard={onTextDiscard}
      saveError={textSaveErrors?.[turn.id]}
      editingDisabled={editingDisabled}
      onEditingChange={onEditingChange}
      onUnsavedChange={onUnsavedChange}
    />
  );

  const footer = (
    <>
      {(hasMore || isLoadingMore) && !isRecording && turns.length > 0 && (
        <div ref={loadMoreTriggerRef} className="mt-2 flex items-center justify-center py-4">
          {isLoadingMore ? (
            <span className="flex items-center gap-2 text-xs text-af-text-3">
              <Spinner className="h-4 w-4" /> Loading more…
            </span>
          ) : hasMore && totalCount > 0 ? (
            <span className="text-xs text-af-text-4">
              Showing {loadedCount} of {totalCount} lines
            </span>
          ) : null}
        </div>
      )}
      {!isStopping && isRecording && !isProcessing && turns.length > 0 && (
        <div className="mb-2 mt-4 flex min-h-[1.25rem] items-center gap-2 text-af-text-3">
          {isPaused ? (
            <span className="text-xs text-af-warning">Paused</span>
          ) : (
            <>
              <span className="h-2 w-2 animate-af-breathe rounded-full bg-af-accent" />
              <span className="text-xs">Listening…</span>
            </>
          )}
        </div>
      )}
    </>
  );

  return (
    <div
      ref={scrollRef}
      className="flex h-full flex-col overflow-y-auto px-4 py-3"
      style={bottomInset ? { scrollPaddingBottom: bottomInset } : undefined}
    >
      <div className={isRecording ? 'pb-4 pt-2' : ''} style={bottomInset ? { paddingBottom: bottomInset } : undefined}>
        {turns.length === 0 ? (
          isRecording ? (
            <motion.div initial={{ opacity: 0 }} animate={{ opacity: 1 }} className="mt-16 flex flex-col items-center text-center">
              <span className="mb-3 flex h-10 w-10 items-center justify-center rounded-full bg-af-accent/[0.12] text-af-accent">
                <Mic className={cn('h-4 w-4', !isPaused && 'animate-af-breathe')} />
              </span>
              <p className="text-sm font-medium text-af-text">{isPaused ? 'Recording paused' : 'Listening for speech…'}</p>
              <p className="mt-1 text-xs text-af-text-3">{isPaused ? 'Resume to keep transcribing.' : 'Lines appear here as people talk.'}</p>
            </motion.div>
          ) : (
            emptyState ?? <p className="mt-10 text-center text-sm text-af-text-3">No transcript yet.</p>
          )
        ) : useVirtualization ? (
          <>
            <div style={{ height: virtualizer.getTotalSize(), width: '100%', position: 'relative' }}>
              {virtualizer.getVirtualItems().map((item) => {
                const turn = turns[item.index];
                return (
                  <div
                    key={turn.id}
                    data-index={item.index}
                    ref={virtualizer.measureElement}
                    style={{ position: 'absolute', top: 0, left: 0, width: '100%', transform: `translateY(${item.start}px)` }}
                  >
                    {row(turn, item.index)}
                  </div>
                );
              })}
            </div>
            {footer}
          </>
        ) : (
          <>
            <div className="space-y-1">
              {turns.map((turn, index) => (
                <motion.div key={turn.id} initial={{ opacity: 0, y: 5 }} animate={{ opacity: 1, y: 0 }} transition={{ duration: 0.15 }}>
                  {row(turn, index)}
                </motion.div>
              ))}
            </div>
            {footer}
          </>
        )}
      </div>
    </div>
  );
};
