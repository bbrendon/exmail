import { describe, expect, it, vi } from 'vitest';
import { LiveEvents, parseChange, type LiveEvent } from './events';

class FakeSource {
  static last: FakeSource | null = null;
  static count = 0;
  readyState = 0;
  onerror: (() => void) | null = null;
  closed = false;
  private handlers: Record<string, ((e: { data: string }) => void)[]> = {};
  constructor(readonly url: string) {
    FakeSource.last = this;
    FakeSource.count++;
  }
  addEventListener(name: string, h: (e: { data: string }) => void) {
    (this.handlers[name] ??= []).push(h);
  }
  fire(name: string, data = '{}') {
    for (const h of this.handlers[name] ?? []) h({ data });
  }
  close() {
    this.closed = true;
    this.readyState = 2;
  }
}

describe('LiveEvents', () => {
  it('parses change events and ignores malformed ones', () => {
    expect(parseChange('{"folderIds":["1","2"]}')).toEqual({ type: 'change', folderIds: ['1', '2'], hierarchy: false });
    expect(parseChange('{"folderIds":[],"hierarchy":true}')).toEqual({ type: 'change', folderIds: [], hierarchy: true });
    expect(parseChange('{"folderIds":[1]}')).toBeNull();
    expect(parseChange('nope')).toBeNull();
  });

  it('passes events on and reconnects itself after the server closed the stream', () => {
    vi.useFakeTimers();
    const closed = vi.fn();
    const live = new LiveEvents({ EventSource: FakeSource as unknown as typeof EventSource, onClosedByServer: closed });
    const seen: LiveEvent[] = [];
    live.subscribe((e) => seen.push(e));
    live.start();
    const first = FakeSource.last!;
    expect(first.url).toBe('/mail/api/v1/events');
    first.fire('ready');
    first.fire('change', '{"folderIds":["7"]}');
    first.fire('resync');
    expect(seen).toEqual([{ type: 'change', folderIds: ['7'], hierarchy: false }, { type: 'resync' }]);
    // A network error (still CONNECTING) is the browser's to retry.
    first.onerror?.();
    expect(FakeSource.count).toBe(1);
    // An HTTP error closes it for good: a new source after the delay, and a resync once it is back.
    first.readyState = 2;
    first.onerror?.();
    expect(closed).toHaveBeenCalledTimes(1);
    vi.advanceTimersByTime(2000);
    expect(FakeSource.count).toBe(2);
    FakeSource.last!.fire('ready');
    expect(seen.at(-1)).toEqual({ type: 'resync' });
    // Sign-out ends it.
    FakeSource.last!.fire('signedOut');
    expect(seen.at(-1)).toEqual({ type: 'signedOut' });
    expect(FakeSource.last!.closed).toBe(true);
    vi.useRealTimers();
  });
});
