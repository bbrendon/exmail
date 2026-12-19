import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Autosaver, savedText, type SaveStatus } from './autosave';

describe('Autosaver', () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it('saves once, after the last of a burst of edits', async () => {
    const save = vi.fn(async () => undefined);
    const statuses: SaveStatus['kind'][] = [];
    const a = new Autosaver({ save, delay: 1000, onStatus: (s) => statuses.push(s.kind) });
    a.changed();
    await vi.advanceTimersByTimeAsync(600);
    a.changed();
    await vi.advanceTimersByTimeAsync(600);
    expect(save).not.toHaveBeenCalled();
    expect(a.dirty).toBe(true);
    await vi.advanceTimersByTimeAsync(500);
    expect(save).toHaveBeenCalledTimes(1);
    expect(a.dirty).toBe(false);
    expect(statuses).toEqual(['saving', 'saved']);
    // Nothing changed: no second save.
    await a.flush();
    expect(save).toHaveBeenCalledTimes(1);
  });

  it('flush saves at once and drops the pending debounce', async () => {
    const save = vi.fn(async () => undefined);
    const a = new Autosaver({ save, delay: 1000 });
    a.changed();
    await a.flush();
    expect(save).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(2000);
    expect(save).toHaveBeenCalledTimes(1);
  });

  it('runs writes one after the other, and an edit during a save is saved again', async () => {
    const log: string[] = [];
    let release: () => void = () => undefined;
    const save = vi.fn(
      () =>
        new Promise<void>((ok) => {
          log.push('save:start');
          release = () => {
            log.push('save:end');
            ok();
          };
        }),
    );
    const a = new Autosaver({ save, delay: 100 });
    a.changed();
    await vi.advanceTimersByTimeAsync(100);
    const upload = a.run(async () => log.push('upload'));
    a.changed(); // while the first save is in flight
    expect(log).toEqual(['save:start']);
    release();
    await upload;
    expect(log).toEqual(['save:start', 'save:end', 'upload']);
    expect(a.dirty).toBe(true);
    await vi.advanceTimersByTimeAsync(100);
    release();
    await a.flush();
    expect(save).toHaveBeenCalledTimes(2);
    expect(a.dirty).toBe(false);
  });

  it('a failed save stays dirty, reports the error, and does not block the queue', async () => {
    let fail = true;
    const statuses: SaveStatus[] = [];
    const a = new Autosaver({ save: async () => { if (fail) throw new Error('offline'); }, onStatus: (s) => statuses.push(s) });
    a.changed();
    await expect(a.flush()).rejects.toThrow('offline');
    expect(statuses.at(-1)).toEqual({ kind: 'error', message: 'offline' });
    expect(a.dirty).toBe(true);
    expect(await a.run(async () => 7)).toBe(7);
    fail = false;
    await a.flush();
    expect(a.dirty).toBe(false);
  });

  it('close drops pending saves', async () => {
    const save = vi.fn(async () => undefined);
    const a = new Autosaver({ save, delay: 100 });
    a.changed();
    a.close();
    a.changed();
    await vi.advanceTimersByTimeAsync(500);
    await a.flush();
    expect(save).not.toHaveBeenCalled();
  });

  it('formats the saved time like Outlook', () => {
    expect(savedText(new Date(2026, 11, 13, 15, 41), 'en-US')).toBe('Draft saved at 3:41 PM');
  });
});
