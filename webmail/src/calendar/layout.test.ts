import { describe, expect, it } from 'vitest';
import { clipToDay, isAllDayLike, layoutDay, layoutLanes, monthCellOverflow, pxToMinutes } from './layout';
import { parseLocal } from './dates';

const d = (s: string) => parseLocal(s) as Date;
const ev = (id: string, a: string, b: string) => ({ id, start: d(`2027-01-04T${a}:00`), end: d(`2027-01-04T${b}:00`) });
const byId = <T extends { id: string }>(xs: T[]): Record<string, T> => Object.fromEntries(xs.map((x) => [x.id, x]));

describe('overlap layout', () => {
  it('gives separate events the full width', () => {
    const r = byId(layoutDay([ev('a', '09:00', '10:00'), ev('b', '10:00', '11:00')]));
    expect(r.a).toMatchObject({ col: 0, cols: 1, span: 1 });
    expect(r.b).toMatchObject({ col: 0, cols: 1, span: 1 });
  });

  it('puts overlapping events side by side and widens into free columns', () => {
    // a overlaps b and c; b and c do not overlap: two columns, c reuses b's.
    const r = byId(layoutDay([ev('a', '09:00', '11:00'), ev('b', '09:30', '10:00'), ev('c', '10:00', '10:30')]));
    expect(r.a).toMatchObject({ col: 0, cols: 2 });
    expect(r.b).toMatchObject({ col: 1, cols: 2 });
    expect(r.c).toMatchObject({ col: 1, cols: 2 });
    // Three-way at the start, then one long event alone in column 0 next to free space.
    const s = byId(layoutDay([ev('x', '09:00', '12:00'), ev('y', '09:00', '10:00'), ev('z', '09:00', '10:00'), ev('w', '10:30', '11:00')]));
    expect([s.x.col, s.y.col, s.z.col].sort()).toEqual([0, 1, 2]);
    expect(s.w).toMatchObject({ col: 1, span: 2, cols: 3 });
  });

  it('groups transitively and gives zero-length events room', () => {
    const r = byId(layoutDay([ev('a', '09:00', '10:00'), ev('b', '09:45', '11:00'), ev('c', '10:30', '12:00'), ev('z', '13:00', '13:00'), ev('y', '13:05', '13:30')]));
    expect(r.a.cols).toBe(2);
    expect(r.c).toMatchObject({ col: 0, cols: 2 });
    expect(r.z.cols).toBe(2);
  });

  it('clips events to a day', () => {
    expect(clipToDay(d('2027-01-03T22:00:00'), d('2027-01-04T02:00:00'), d('2027-01-04'))).toEqual({ from: 0, to: 120 });
    expect(clipToDay(d('2027-01-04T22:00:00'), d('2027-01-05T02:00:00'), d('2027-01-04'))).toEqual({ from: 1320, to: 1440 });
    expect(clipToDay(d('2027-01-03T22:00:00'), d('2027-01-04T00:00:00'), d('2027-01-04'))).toBeNull();
    expect(clipToDay(d('2027-01-04T09:00:00'), d('2027-01-04T09:00:00'), d('2027-01-04'))).toEqual({ from: 540, to: 540 });
  });
});

describe('all-day lanes and month cells', () => {
  const days = [0, 1, 2, 3, 4, 5, 6].map((i) => d(`2027-01-0${3 + i}`));
  it('spans days and stacks overlaps', () => {
    const lanes = byId(
      layoutLanes(
        [
          { id: 'trip', start: d('2027-01-02'), end: d('2027-01-06'), allDay: true },
          { id: 'one', start: d('2027-01-04'), end: d('2027-01-05'), allDay: true },
          { id: 'two', start: d('2027-01-06'), end: d('2027-01-07'), allDay: true },
          { id: 'long', start: d('2027-01-08T10:00:00'), end: d('2027-01-12T10:00:00'), allDay: false },
        ],
        days,
      ),
    );
    // Started before the week: clipped to its first day; ends at midnight of the 6th: last day the 5th.
    expect(lanes.trip).toMatchObject({ first: 0, last: 2, lane: 0 });
    expect(lanes.one).toMatchObject({ first: 1, last: 1, lane: 1 });
    expect(lanes.two).toMatchObject({ first: 3, last: 3, lane: 0 });
    expect(lanes.long).toMatchObject({ first: 5, last: 6 });
  });

  it('decides which events go into the all-day row', () => {
    expect(isAllDayLike(d('2027-01-04T09:00:00'), d('2027-01-05T09:00:00'), false)).toBe(true);
    expect(isAllDayLike(d('2027-01-04T09:00:00'), d('2027-01-04T17:00:00'), false)).toBe(false);
  });

  it('shows "+N more" in place of the last entry that fits', () => {
    expect(monthCellOverflow(3, 3)).toEqual({ shown: 3, more: 0 });
    expect(monthCellOverflow(5, 3)).toEqual({ shown: 2, more: 3 });
    expect(monthCellOverflow(2, 0)).toEqual({ shown: 0, more: 2 });
  });

  it('snaps pointer offsets', () => {
    expect(pxToMinutes(48 * 9 + 10, 48, 30)).toBe(540);
    expect(pxToMinutes(48 * 9 + 10, 48, 15)).toBe(555);
    expect(pxToMinutes(-5, 48, 30)).toBe(0);
    expect(pxToMinutes(48 * 30, 48, 30)).toBe(1440);
  });
});
