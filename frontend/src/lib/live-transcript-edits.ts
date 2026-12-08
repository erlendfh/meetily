/** Live text corrections belong to a recording and native sequence, not a UI ID
 * (history/recovery assign different IDs). Persist synchronously before accepting
 * input so Stop and a WebView reload cannot miss a still-focused correction.
 * Native history and audio retain the recognition output; this overlay is applied
 * at the frontend's history, Stop and recovery boundaries.
 */
const key = (meetingId: string) => `meetily-transcript-edits:${meetingId}`;
type TextEdits = Record<string, string>;
type Line = { sequence_id?: number; text: string };

function read(meetingId: string): TextEdits {
  const value = localStorage.getItem(key(meetingId));
  if (!value) return {};
  const parsed: unknown = JSON.parse(value);
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed) ||
      Object.entries(parsed).some(([sequence, text]) => !/^\d+$/.test(sequence) || typeof text !== 'string')) {
    throw new Error('Invalid saved transcript corrections');
  }
  return parsed as TextEdits;
}

export function persistTranscriptText(meetingId: string, sequence: number, text: string): void {
  if (!Number.isSafeInteger(sequence) || sequence < 0) throw new Error('Invalid transcript sequence');
  const edits = read(meetingId);
  edits[String(sequence)] = text;
  localStorage.setItem(key(meetingId), JSON.stringify(edits));
}

export function applyTranscriptTextEdits<L extends Line>(meetingId: string | null, lines: L[]): L[] {
  if (!meetingId) return lines;
  const edits = read(meetingId);
  return lines.map(line => line.sequence_id !== undefined && Object.hasOwn(edits, String(line.sequence_id))
    ? { ...line, text: edits[String(line.sequence_id)] }
    : line);
}

export function clearTranscriptTextEdits(meetingId: string): void {
  try { localStorage.removeItem(key(meetingId)); } catch { /* The database now owns the saved text. */ }
}

/** Both normal Stop and IndexedDB recovery enter here with their own line shape.
 * A failed database save keeps the overlay available for the next attempt.
 */
export async function saveWithTranscriptEdits<L extends Line, R>(
  meetingId: string | null,
  lines: L[],
  save: (lines: L[]) => Promise<R>,
): Promise<R> {
  const result = await save(applyTranscriptTextEdits(meetingId, lines));
  if (meetingId) clearTranscriptTextEdits(meetingId);
  return result;
}
