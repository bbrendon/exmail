import { describe, expect, it } from 'vitest';
import { EMPTY, dragIds, forEachLimited, plainClick, prune, rangeClick, selectAll, selectAllState, selectedIds, toggleClick } from './selection';

const ORDER = ['a', 'b', 'c', 'd', 'e'];
const ids = (s: { checked: ReadonlySet<string> }) => [...s.checked].sort();

describe('message selection', () => {
  it('a plain click opens one message and clears the ticks', () => {
    const r = plainClick('c');
    expect(r.open).toBe('c');
    expect(ids(r)).toEqual([]);
    expect(selectedIds(r, r.open)).toEqual(['c']);
  });

  it('Ctrl+click starts from the open message and toggles', () => {
    let r = toggleClick(EMPTY, 'b', 'd');
    expect(ids(r)).toEqual(['b', 'd']);
    expect(r.open).toBeUndefined();
    r = toggleClick(r, r.open, 'b');
    expect(ids(r)).toEqual(['d']);
    expect(r.open).toBe('d');
    r = toggleClick(r, r.open, 'd');
    expect(ids(r)).toEqual([]);
    // With nothing open, the first tick is the only one.
    expect(ids(toggleClick(EMPTY, undefined, 'a'))).toEqual(['a']);
  });

  it('Shift+click selects a range from the anchor, in either direction', () => {
    const first = plainClick('b');
    let r = rangeClick(first, first.open, ORDER, 'd');
    expect(ids(r)).toEqual(['b', 'c', 'd']);
    expect(r.open).toBeUndefined();
    r = rangeClick(r, undefined, ORDER, 'a');
    expect(ids(r)).toEqual(['a', 'b']);
    // Ctrl+Shift adds the range to the ticks.
    const t = toggleClick(EMPTY, undefined, 'e');
    expect(ids(rangeClick({ checked: t.checked, anchor: 'a' }, undefined, ORDER, 'b', true))).toEqual(['a', 'b', 'e']);
    // A range of one opens it; an unknown target changes nothing.
    expect(rangeClick(first, 'b', ORDER, 'b').open).toBe('b');
    expect(ids(rangeClick(first, 'b', ORDER, 'zz'))).toEqual([]);
    // No anchor and nothing open: from the first message.
    expect(ids(rangeClick(EMPTY, undefined, ORDER, 'c'))).toEqual(['a', 'b', 'c']);
  });

  it('select all ticks everything, then nothing', () => {
    const all = selectAll(EMPTY, ORDER);
    expect(ids(all)).toEqual(ORDER);
    expect(selectAllState(all, ORDER)).toBe(true);
    expect(selectAllState({ checked: new Set(['a']) }, ORDER)).toBe('mixed');
    expect(selectAllState(EMPTY, ORDER)).toBe(false);
    expect(ids(selectAll(all, ORDER))).toEqual([]);
    expect(ids(selectAll(EMPTY, []))).toEqual([]);
  });

  it('prunes messages that left the list', () => {
    const s = { checked: new Set(['a', 'c', 'x']), anchor: 'x' };
    const p = prune(s, ORDER);
    expect(ids(p)).toEqual(['a', 'c']);
    expect(p.anchor).toBeUndefined();
    const same = { checked: new Set(['a']) };
    expect(prune(same, ORDER)).toBe(same);
  });

  it('drags the selection when the dragged row is in it', () => {
    const s = { checked: new Set(['a', 'b']) };
    expect(dragIds(s, undefined, 'b').sort()).toEqual(['a', 'b']);
    expect(dragIds(s, undefined, 'c')).toEqual(['c']);
    expect(dragIds(EMPTY, 'c', 'c')).toEqual(['c']);
  });

  it('runs bulk tasks with bounded concurrency and reports failures', async () => {
    let running = 0;
    let peak = 0;
    const failed = await forEachLimited(['1', '2', '3', '4', '5', '6', '7'], 3, async (id) => {
      running++;
      peak = Math.max(peak, running);
      await new Promise((r) => setTimeout(r, 2));
      running--;
      if (id === '4') throw new Error('no');
    });
    expect(peak).toBe(3);
    expect(failed).toEqual(['4']);
    expect(await forEachLimited([], 3, async () => undefined)).toEqual([]);
  });
});
