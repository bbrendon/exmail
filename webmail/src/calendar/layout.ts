// Placement of events in the views: side-by-side columns for overlapping timed events (Outlook's layout: a group of
// events that overlap one another, directly or through others, shares the day's width; each event takes the first
// free column and widens over free columns to its right), lanes of the all-day row, and the per-day lists of the
// month view.

import { addDays, dayDiff, sameDay, startOfDay } from './dates';

export interface Span {
  id: string;
  start: Date;
  end: Date;
}

export interface Placed {
  id: string;
  /** Column of the event, 0-based. */
  col: number;
  /** Columns the event covers (1 or more, when the columns to its right are free). */
  span: number;
  /** Columns of its overlap group. */
  cols: number;
}

/** A zero-length event still takes a few minutes of room, so it can be seen and clicked. */
const MIN_MS = 15 * 60_000;

function endOf(s: Span): number {
  return Math.max(s.end.getTime(), s.start.getTime() + MIN_MS);
}

function overlaps(a: Span, b: Span): boolean {
  return a.start.getTime() < endOf(b) && b.start.getTime() < endOf(a);
}

/** Lays out the timed events of one day. */
export function layoutDay(events: Span[]): Placed[] {
  const sorted = [...events].sort((a, b) => a.start.getTime() - b.start.getTime() || endOf(b) - endOf(a) || (a.id < b.id ? -1 : 1));
  const out: Placed[] = [];
  let group: { span: Span; col: number }[] = [];
  let groupEnd = -Infinity;
  const flush = () => {
    const cols = group.reduce((m, g) => Math.max(m, g.col + 1), 0);
    for (const g of group) {
      // Widen over the columns to the right that no overlapping event of the group uses.
      let span = 1;
      while (g.col + span < cols && !group.some((o) => o.col === g.col + span && overlaps(o.span, g.span))) span++;
      out.push({ id: g.span.id, col: g.col, span, cols });
    }
    group = [];
  };
  for (const e of sorted) {
    if (e.start.getTime() >= groupEnd && group.length) {
      flush();
      groupEnd = -Infinity;
    }
    // First column whose events all end before this one starts.
    let col = 0;
    while (group.some((g) => g.col === col && overlaps(g.span, e))) col++;
    group.push({ span: e, col });
    groupEnd = Math.max(groupEnd, endOf(e));
  }
  if (group.length) flush();
  return out;
}

/** The part of an event inside one day, in minutes after that day's midnight; null when it does not touch the day. */
export function clipToDay(start: Date, end: Date, day: Date): { from: number; to: number } | null {
  const d0 = startOfDay(day);
  const d1 = addDays(d0, 1);
  const e = end.getTime() > start.getTime() ? end : start;
  if (e.getTime() <= d0.getTime() && !(start.getTime() === e.getTime() && sameDay(start, day))) return null;
  if (start.getTime() >= d1.getTime()) return null;
  const from = start.getTime() <= d0.getTime() ? 0 : start.getHours() * 60 + start.getMinutes();
  const to = e.getTime() >= d1.getTime() ? 24 * 60 : e.getHours() * 60 + e.getMinutes();
  return { from, to: Math.max(to, from) };
}

/** Whether an event goes into the all-day row (all-day events and timed events of 24 hours or more). */
export function isAllDayLike(start: Date, end: Date, allDay: boolean): boolean {
  return allDay || end.getTime() - start.getTime() >= 24 * 3600_000;
}

export interface Lane {
  id: string;
  lane: number;
  /** First and last column (day index) covered, inclusive. */
  first: number;
  last: number;
}

/**
 * Lanes of the all-day row (and of a month week): each event spans the days it covers among `days` and takes the
 * first lane free on all of them. An all-day event ends at midnight of the day after its last day.
 */
export function layoutLanes(events: (Span & { allDay: boolean })[], days: Date[]): Lane[] {
  if (!days.length) return [];
  const first = startOfDay(days[0]);
  const items = events
    .map((e) => {
      const lastDay = e.allDay || (e.end.getHours() === 0 && e.end.getMinutes() === 0 && e.end > e.start) ? addDays(e.end, -1) : e.end;
      const a = Math.max(0, dayDiff(first, e.start));
      const b = Math.min(days.length - 1, dayDiff(first, lastDay < e.start ? e.start : lastDay));
      return { e, a, b };
    })
    .filter((x) => x.a <= x.b && x.b >= 0 && x.a < days.length)
    .sort((x, y) => x.a - y.a || y.b - y.a - (x.b - x.a) || x.e.start.getTime() - y.e.start.getTime());
  const used: boolean[][] = [];
  const out: Lane[] = [];
  for (const { e, a, b } of items) {
    let lane = 0;
    for (;;) {
      const row = (used[lane] ??= []);
      let free = true;
      for (let i = a; i <= b; i++) if (row[i]) free = false;
      if (free) {
        for (let i = a; i <= b; i++) row[i] = true;
        break;
      }
      lane++;
    }
    out.push({ id: e.id, lane, first: a, last: b });
  }
  return out;
}

/** How many entries fit into a month cell, and how many are left over for "+N more". */
export function monthCellOverflow(count: number, fit: number): { shown: number; more: number } {
  if (count <= fit) return { shown: count, more: 0 };
  // The "+N more" line takes the place of one entry.
  const shown = Math.max(0, fit - 1);
  return { shown, more: count - shown };
}

/** Converts a pointer offset in the grid (px from the top of the day column) to minutes, snapped to `step`. */
export function pxToMinutes(px: number, hourHeight: number, step: number): number {
  const m = Math.round((px / hourHeight) * 60 / step) * step;
  return Math.max(0, Math.min(24 * 60, m));
}
