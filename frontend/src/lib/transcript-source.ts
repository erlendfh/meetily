import type { Transcript } from '@/types';

/**
 * Capture provenance carried by a live `transcript-update` event. It comes from
 * the capture device in the native worker and is saved verbatim, so it stays
 * correct even after diarization relabels `speaker`. Anything unrecognised
 * (older events, recovered transcripts) maps to undefined and is stored as NULL.
 */
export function transcriptSourceType(update: { source_type?: unknown }): Transcript['source_type'] {
  return update.source_type === 'mic' || update.source_type === 'system' ? update.source_type : undefined;
}
