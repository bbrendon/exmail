// Live mailbox changes from GET /mail/api/v1/events (Server-Sent Events, crates/ex-webmail/src/events.rs).
//
// The browser's EventSource reconnects by itself after a network error, but gives up for good on an HTTP error
// (a 429 above the server's per-mailbox cap, a 401 after the session ended). Then this class opens a new one after
// a delay that grows up to a minute, and asks `onClosedByServer` whether the session is still alive.

export type LiveEvent = { type: 'change'; folderIds: string[]; hierarchy: boolean } | { type: 'resync' } | { type: 'signedOut' };

export type LiveListener = (e: LiveEvent) => void;

export const EVENTS_URL = '/mail/api/v1/events';

/** Parses the `data` of a `change` event; null for anything malformed. */
export function parseChange(data: string): LiveEvent | null {
  try {
    const v = JSON.parse(data) as { folderIds?: unknown; hierarchy?: unknown };
    if (!Array.isArray(v.folderIds) || !v.folderIds.every((x) => typeof x === 'string')) return null;
    return { type: 'change', folderIds: v.folderIds as string[], hierarchy: v.hierarchy === true };
  } catch {
    return null;
  }
}

export interface LiveEventsOptions {
  /** Defaults to the stream of the user's own mailbox. */
  url?: string;
  /** Defaults to the global EventSource (absent in tests). */
  EventSource?: typeof EventSource;
  /** Called when the server ended the stream for good; the app checks the session (and signs out on a 401). */
  onClosedByServer?: () => void;
}

export class LiveEvents {
  private source: EventSource | null = null;
  private readonly listeners = new Set<LiveListener>();
  private retry: ReturnType<typeof setTimeout> | null = null;
  private delay = 2000;
  private stopped = false;
  private readonly ES?: typeof EventSource;
  private readonly onClosedByServer?: () => void;
  private readonly url: string;

  constructor(options: LiveEventsOptions = {}) {
    this.ES = options.EventSource ?? globalThis.EventSource;
    this.url = options.url ?? EVENTS_URL;
    this.onClosedByServer = options.onClosedByServer;
  }

  subscribe(l: LiveListener): () => void {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  }

  private emit(e: LiveEvent) {
    for (const l of [...this.listeners]) l(e);
  }

  start(): void {
    this.stopped = false;
    if (!this.ES || this.source) return;
    const es = new this.ES(this.url);
    this.source = es;
    es.addEventListener('ready', () => {
      if (this.delay > 2000) this.emit({ type: 'resync' }); // events may have been missed while away
      this.delay = 2000;
    });
    es.addEventListener('change', (ev) => {
      const e = parseChange((ev as MessageEvent<string>).data);
      if (e) this.emit(e);
    });
    es.addEventListener('resync', () => this.emit({ type: 'resync' }));
    es.addEventListener('signedOut', () => {
      this.stop();
      this.emit({ type: 'signedOut' });
    });
    es.onerror = () => {
      // CONNECTING: the browser retries on its own. CLOSED: the server refused; try again later ourselves.
      if (es.readyState !== 2 || this.stopped) return;
      this.source = null;
      this.onClosedByServer?.();
      this.retry = setTimeout(() => {
        this.retry = null;
        if (!this.stopped) this.start();
      }, this.delay);
      this.delay = Math.min(this.delay * 2, 60_000);
    };
  }

  stop(): void {
    this.stopped = true;
    if (this.retry) clearTimeout(this.retry);
    this.retry = null;
    this.source?.close();
    this.source = null;
  }
}
