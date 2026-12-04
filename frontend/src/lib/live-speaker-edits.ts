import { resolveSpeaker, replaceSpeakerComponent } from '@/utils/speakerUtils';
/** Meeting-scoped display edits. Keep native source labels intact and replay edits
 * over live history and crash recovery using sequence IDs (UI IDs change on reload).
 * Persist before changing the UI so a failed storage write cannot look successful.
 */
type Operation = { from: string; to: string };
/** `aliases` are flattened and drive what the call shows (`editedSpeaker`). `operations` is
 * the ordered log of whole-meeting renames and merges they came from; the native replay
 * needs it because a flattened alias cannot say which voice a merge went into when the
 * target was renamed afterwards. It is absent in edits saved by an older build, and then
 * stays absent so a partial log is never sent.
 */
type Edits = { aliases: Record<string, string>; turns: Record<string, string>; operations?: Operation[] };
const key = (id: string) => `meetily-speaker-edits:${id}`;

export function activeSpeakerMeeting(): string | null {
  return typeof sessionStorage === 'undefined' ? null : sessionStorage.getItem('indexeddb_current_meeting_id');
}

function read(id: string): Edits {
  const value = localStorage.getItem(key(id));
  if (!value) return { aliases: {}, turns: {} };
  const parsed = JSON.parse(value) as Edits;
  if (!parsed.aliases || !parsed.turns || (parsed.operations !== undefined && !Array.isArray(parsed.operations))) {
    throw new Error('Invalid saved speaker edits');
  }
  return parsed;
}

export function editedSpeaker(id: string | null, sequence: number, source?: string): string | undefined {
  if (!id) return source;
  const edits = read(id);
  if (Object.hasOwn(edits.turns, String(sequence))) return edits.turns[String(sequence)] || undefined;
  return source ? resolveSpeaker(source, edits.aliases) : source;
}

/** Flattens one rename into `aliases` once; resolving a chain can cycle when a name is restored. */
function applyRename(aliases: Record<string, string>, from: string, to: string) {
  for (const [raw, name] of Object.entries(aliases)) aliases[raw] = replaceSpeakerComponent(name, from, to);
  Object.defineProperty(aliases, from, { value: to, enumerable: true, writable: true, configurable: true });
}

export function persistSpeakerRename(id: string, from: string, to: string): Record<string, string> {
  const edits = read(id);
  // A log can only start on a meeting with no earlier aliases; otherwise it would miss them.
  if (edits.operations === undefined && Object.keys(edits.aliases).length === 0) edits.operations = [];
  applyRename(edits.aliases, from, to);
  for (const [turn, name] of Object.entries(edits.turns)) edits.turns[turn] = replaceSpeakerComponent(name, from, to);
  edits.operations?.push({ from, to });
  localStorage.setItem(key(id), JSON.stringify(edits));
  return edits.aliases;
}

/** Takes back the whole-meeting rename or merge of `from` during the call. The log entries
 * that alias came from go, and the aliases are rebuilt from what is left, so the log and
 * the aliases keep agreeing. Without a log (older saved edits) only the alias is removed.
 */
export function undoSpeakerAlias(id: string, from: string): Record<string, string> {
  const edits = read(id);
  if (edits.operations === undefined) {
    delete edits.aliases[from];
  } else {
    edits.operations = edits.operations.filter(operation => operation.from !== from);
    edits.aliases = {};
    for (const { from: source, to } of edits.operations) applyRename(edits.aliases, source, to);
  }
  localStorage.setItem(key(id), JSON.stringify(edits));
  return edits.aliases;
}

export function persistTurnSpeaker(id: string, sequence: number, speaker: string) {
  const edits = read(id);
  edits.turns[String(sequence)] = speaker;
  localStorage.setItem(key(id), JSON.stringify(edits));
}

/** What the native save replays over the lines' native labels, so a live merge
 * becomes a reversible voice merge after the call. `aliases` keep insertion
 * order (the native replay is order dependent); `turns` are keyed by the line's
 * `sequence_id`, which the save carries on every segment.
 */
export type SaveSpeakerEdits = {
  aliases: { from: string; to: string }[];
  /** Renames and merges in the order they were made; the native replay prefers it over `aliases`. */
  operations?: { from: string; to: string }[];
  turns: { sequence_id: number; speaker: string }[];
};

/** The meeting's edits in save shape, or undefined when there are none or they cannot be read. */
export function speakerEditsForSave(id: string | null): SaveSpeakerEdits | undefined {
  if (!id) return undefined;
  let edits: Edits;
  try { edits = read(id); } catch { return undefined; }
  const aliases = Object.entries(edits.aliases).map(([from, to]) => ({ from, to }));
  const turns = Object.entries(edits.turns).map(([sequence, speaker]) => ({ sequence_id: Number(sequence), speaker }));
  if (!aliases.length && !turns.length) return undefined;
  return edits.operations?.length ? { aliases, operations: edits.operations, turns } : { aliases, turns };
}

export function clearSpeakerEdits(id: string | null) {
  if (!id) return;
  try { localStorage.removeItem(key(id)); } catch { /* the saved meeting is the source of truth now */ }
}

type SavedLine = { speaker?: string; native_speaker?: string };

/**
 * Runs a save with native labels plus the meeting's edits, and clears the edits
 * only after the save succeeded. Without edits the lines go unchanged, so an
 * older native build keeps receiving the labels it understands. A line without a
 * recorded native label keeps its current label; replaying an edit over a label
 * that already has it is a no-op natively.
 */
export async function saveWithSpeakerEdits<L extends SavedLine, R>(
  id: string | null,
  lines: L[],
  save: (lines: Omit<L, 'native_speaker'>[], edits: SaveSpeakerEdits | undefined) => Promise<R>,
): Promise<R> {
  const edits = speakerEditsForSave(id);
  const payload = lines.map(({ native_speaker, ...line }) =>
    edits && native_speaker !== undefined ? { ...line, speaker: native_speaker } : line);
  const result = await save(payload as Omit<L, 'native_speaker'>[], edits);
  clearSpeakerEdits(id);
  return result;
}
