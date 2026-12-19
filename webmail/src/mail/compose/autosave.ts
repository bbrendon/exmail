// The draft's write queue and autosave (pure; unit-tested in autosave.test.ts).
//
// Every write of one draft (creating it, PATCH, adding or removing an attachment, sending, discarding) rebuilds the
// stored message on the server from what is stored, so two writes in flight at once would lose one of them. They all
// go through `run`, one after the other. Edits mark the draft changed; `save` runs `delay` ms after the last edit
// (debounced), and `flush` saves at once (before send, attach, pop-out, close).

export type SaveStatus = { kind: 'idle' } | { kind: 'saving' } | { kind: 'saved'; at: Date } | { kind: 'error'; message: string };

export interface AutosaverOptions {
  /** Writes the current state of the draft (called in the queue; at most one at a time). */
  save: () => Promise<void>;
  /** Debounce after the last change, in ms (Outlook on the web saves a few seconds after typing stops). */
  delay?: number;
  onStatus?: (s: SaveStatus) => void;
  now?: () => Date;
}

export class Autosaver {
  private queue: Promise<unknown> = Promise.resolve();
  private timer: ReturnType<typeof setTimeout> | null = null;
  /** Edits made / edits written. */
  private version = 0;
  private saved = 0;
  private closed = false;
  private readonly opts: Required<Omit<AutosaverOptions, 'onStatus'>> & Pick<AutosaverOptions, 'onStatus'>;

  constructor(options: AutosaverOptions) {
    this.opts = { delay: 3000, now: () => new Date(), ...options };
  }

  /** Changes not written yet. */
  get dirty(): boolean {
    return this.version !== this.saved;
  }

  /** Runs `op` after every write queued before it (and before every write queued after it). */
  run<T>(op: () => Promise<T>): Promise<T> {
    const p = this.queue.then(op, op);
    this.queue = p.catch(() => undefined);
    return p;
  }

  /** An edit: save after the debounce. */
  changed(): void {
    if (this.closed) return;
    this.version++;
    if (this.timer) clearTimeout(this.timer);
    this.timer = setTimeout(() => {
      this.timer = null;
      void this.flush().catch(() => undefined);
    }, this.opts.delay);
  }

  /** Saves now when anything changed; resolves once written (rejects when the save failed). */
  flush(): Promise<void> {
    if (this.timer) {
      clearTimeout(this.timer);
      this.timer = null;
    }
    return this.run(async () => {
      if (!this.dirty) return;
      const target = this.version;
      this.opts.onStatus?.({ kind: 'saving' });
      try {
        await this.opts.save();
      } catch (e) {
        this.opts.onStatus?.({ kind: 'error', message: e instanceof Error ? e.message : 'The draft could not be saved.' });
        throw e;
      }
      this.saved = target;
      this.opts.onStatus?.({ kind: 'saved', at: this.opts.now() });
    });
  }

  /** No more saves (sent or discarded); a pending debounce is dropped. */
  close(): void {
    this.closed = true;
    if (this.timer) clearTimeout(this.timer);
    this.timer = null;
    this.saved = this.version;
  }
}

/** "Draft saved at 3:41 PM" (Outlook's text). */
export function savedText(at: Date, locale?: string): string {
  return `Draft saved at ${at.toLocaleTimeString(locale, { hour: 'numeric', minute: '2-digit' }).replace(/[  ]/g, ' ')}`;
}
