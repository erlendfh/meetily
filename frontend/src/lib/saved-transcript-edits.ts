type Draft = { expectedText: string; text: string; inFlightText?: string };
type Commit = { id: string; text: string };
type Save = (id: string, expectedText: string, text: string) => Promise<void>;
const storageKey = (meetingId: string) => `meetily-saved-transcript-edits:${meetingId}`;

/** One owner per saved meeting, shared across route visits. Inputs are retained
 * synchronously; native writes debounce and serialize per row. A request carries
 * the last committed text so retranscription or another editor cannot be silently
 * overwritten. The persisted draft survives navigation, reload, and IPC failure.
 */
export class SavedTranscriptEdits {
  private drafts: Record<string, Draft>;
  private timers = new Map<string, ReturnType<typeof setTimeout>>();
  private saving = new Map<string, Promise<void>>();
  private listeners = new Set<(commit?: Commit) => void>();
  errors: Record<string, string> = {};

  constructor(private meetingId: string, private save: Save) {
    const stored = typeof localStorage === 'undefined' ? null : localStorage.getItem(storageKey(meetingId));
    this.drafts = stored ? JSON.parse(stored) : {};
  }

  subscribe(listener: (commit?: Commit) => void): () => void {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  }

  private notify(commit?: Commit) { this.listeners.forEach(listener => listener(commit)); }

  private persist(drafts: Record<string, Draft>) {
    if (Object.keys(drafts).length) localStorage.setItem(storageKey(this.meetingId), JSON.stringify(drafts));
    else localStorage.removeItem(storageKey(this.meetingId));
    this.drafts = drafts;
  }

  apply<L extends { id: string; text: string }>(lines: L[]): L[] {
    return lines.map(line => this.drafts[line.id] ? { ...line, text: this.drafts[line.id].text } : line);
  }

  edit(id: string, originalText: string, text: string) {
    const expectedText = this.drafts[id]?.expectedText ?? originalText;
    this.persist({ ...this.drafts, [id]: { ...this.drafts[id], expectedText, text } });
    delete this.errors[id];
    clearTimeout(this.timers.get(id));
    this.timers.set(id, setTimeout(() => { void this.flush(id); }, 400));
    this.notify();
  }

  flush(id: string): Promise<void> {
    clearTimeout(this.timers.get(id));
    this.timers.delete(id);
    const active = this.saving.get(id);
    if (active) return active;
    const work = this.drain(id).finally(() => { this.saving.delete(id); });
    this.saving.set(id, work);
    return work;
  }

  private async drain(id: string): Promise<void> {
    while (this.drafts[id]) {
      const pending = this.drafts[id];
      const sent = { expectedText: pending.expectedText, text: pending.inFlightText ?? pending.text };
      try {
        // Persist the uncertain transition before IPC. After a WebView reload,
        // replay A→B idempotently before saving newer typing C, whether native
        // committed B before its response was lost or has not committed it yet.
        this.persist({ ...this.drafts, [id]: { ...pending, inFlightText: sent.text } });
        await this.save(id, sent.expectedText, sent.text);
        const latest = this.drafts[id];
        const next = { ...this.drafts };
        if (latest.text === sent.text) delete next[id];
        else next[id] = { expectedText: sent.text, text: latest.text };
        // Clear only after native success. If browser storage fails here, keep
        // the draft: the native command also accepts an idempotent retry.
        this.persist(next);
        delete this.errors[id];
        this.notify({ id, text: sent.text });
      } catch (error) {
        this.errors[id] = `Could not save this correction: ${error instanceof Error ? error.message : String(error)}. Your draft is retained; leave the field to retry.`;
        this.notify();
        return;
      }
    }
  }

  async flushAll() { await Promise.all(Object.keys(this.drafts).map(id => this.flush(id))); }

  async discard(id: string) {
    clearTimeout(this.timers.get(id));
    this.timers.delete(id);
    const targeted = this.drafts[id]?.text;
    await this.saving.get(id);
    // A correction typed after the discard request is a new draft.
    if (this.drafts[id] && this.drafts[id].text !== targeted) return;
    const next = { ...this.drafts };
    delete next[id];
    this.persist(next);
    delete this.errors[id];
    this.notify();
  }

  cancelTimers() {
    this.timers.forEach(timer => clearTimeout(timer));
    this.timers.clear();
  }
}
