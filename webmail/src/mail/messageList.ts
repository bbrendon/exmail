// Pure logic of the message list: date groups, the flat row model the virtualized list draws, the visible window,
// keyboard selection and local updates. No React, no DOM: unit-tested in messageList.test.ts.

import type { MessagePatch, MessageSummary } from '../api/types';
import type { Density, TextSize } from '../settings/local';
import { patchRow, type ListMessage } from './conversations';
import { columnGroup, type SortColumn } from './listView';

/** Heights of the virtualized rows, in pixels: Outlook on the web's three-line item (72px) and its date-group header
 * block (29px), analysis/95-webmail.md §2.4. */
export const HEADER_HEIGHT = 29;
export const ROW_HEIGHT = 72;
/** A row with the attachment-preview line (chips) under the preview: 108px (§2.4). */
export const ROW_HEIGHT_ATTACHMENTS = 108;

/** A message of an expanded conversation, under its row (ours: Outlook's was not captured). */
export const CHILD_HEIGHT = 52;

/** Row heights per density. Roomy is Outlook's measured 72px three-line item (108 with attachment chips, §2.4); Cozy
 * and Compact were not captured and are ours: Cozy keeps the three lines closer together, Compact drops the preview
 * line and the chips. */
export interface RowMetrics {
  height: number;
  chipsHeight: number;
  showPreview: boolean;
  showChips: boolean;
  /** Top padding of the text. */
  padTop: number;
  /** Text scale of the row (Settings > Mail > Message list > Text size): 1 is the measured size. */
  zoom: number;
}

/** Text scale per text size (365: View > Density, "Text size and spacing"; the factors are ours, chunk 55508 of the
 * 365 bundle that holds the option was not saved). */
export const TEXT_ZOOM: Record<TextSize, number> = { small: 0.93, medium: 1, large: 1.15 };

export function rowMetrics(density: Density, textSize: TextSize = 'medium'): RowMetrics {
  const zoom = TEXT_ZOOM[textSize];
  const m = baseMetrics(density);
  if (zoom === 1) return { ...m, zoom };
  return { ...m, height: Math.round(m.height * zoom), chipsHeight: Math.round(m.chipsHeight * zoom), padTop: Math.round(m.padTop * zoom), zoom };
}

function baseMetrics(density: Density): Omit<RowMetrics, 'zoom'> {
  switch (density) {
    case 'cozy':
      return { height: 62, chipsHeight: 36, showPreview: true, showChips: true, padTop: 5 };
    case 'compact':
      return { height: 48, chipsHeight: 0, showPreview: false, showChips: false, padTop: 6 };
    default:
      return { height: ROW_HEIGHT, chipsHeight: ROW_HEIGHT_ATTACHMENTS - ROW_HEIGHT, showPreview: true, showChips: true, padTop: 9 };
  }
}

const ROOMY = rowMetrics('roomy');

/** The height of a message row: taller when it shows attachment chips. */
export function messageRowHeight(m: Pick<MessageSummary, 'attachmentPreviews'>, metrics: RowMetrics = ROOMY): number {
  return metrics.showChips && m.attachmentPreviews && m.attachmentPreviews.length > 0 ? metrics.height + metrics.chipsHeight : metrics.height;
}

export type Row =
  | { kind: 'header'; key: string; label: string; collapsed: boolean; count: number }
  | { kind: 'message'; key: string; message: ListMessage; expanded?: boolean }
  | { kind: 'child'; key: string; message: MessageSummary; parent: string; last: boolean };

const DAY = 24 * 60 * 60 * 1000;

function startOfDay(d: Date): Date {
  return new Date(d.getFullYear(), d.getMonth(), d.getDate());
}

/** Whole local days from `d` to `now` (0 = the same day; negative = in the future). */
function daysAgo(d: Date, now: Date): number {
  return Math.round((startOfDay(now).getTime() - startOfDay(d).getTime()) / DAY);
}

/**
 * The date group of a message, as Outlook labels them: Today, Yesterday, This Week (from Sunday), Last Week, This
 * Month, Last Month, then the months of this year, then one group per year. A date in the future counts as today.
 */
export function groupLabel(d: Date, now: Date, locale?: string): string {
  const ago = daysAgo(d, now);
  if (ago <= 0) return 'Today';
  if (ago === 1) return 'Yesterday';
  const weekday = startOfDay(now).getDay();
  if (ago <= weekday) return 'This Week';
  if (ago <= weekday + 7) return 'Last Week';
  const months = (now.getFullYear() - d.getFullYear()) * 12 + now.getMonth() - d.getMonth();
  if (months <= 0) return 'This Month';
  if (months === 1) return 'Last Month';
  return d.getFullYear() === now.getFullYear() ? d.toLocaleDateString(locale, { month: 'long' }) : String(d.getFullYear());
}

/** The time column: today the time, this week the weekday and time, this year the weekday and date, else the date. */
export function formatListTime(d: Date, now: Date, locale?: string): string {
  const ago = daysAgo(d, now);
  const time = d.toLocaleTimeString(locale, { hour: 'numeric', minute: '2-digit' });
  if (ago <= 0) return time;
  if (ago < 7) return `${d.toLocaleDateString(locale, { weekday: 'short' })} ${time}`;
  if (d.getFullYear() === now.getFullYear()) return d.toLocaleDateString(locale, { weekday: 'short', month: 'numeric', day: 'numeric' });
  return d.toLocaleDateString(locale, { year: 'numeric', month: 'numeric', day: 'numeric' });
}

/** The full date of the reading pane: "Sat 12/13/2026 10:42 AM". */
export function formatFullDate(d: Date, locale?: string): string {
  const date = d.toLocaleDateString(locale, { weekday: 'short', year: 'numeric', month: 'numeric', day: 'numeric' });
  return `${date.replace(',', '')} ${d.toLocaleTimeString(locale, { hour: 'numeric', minute: '2-digit' })}`;
}

/** What the headers of a list group by: the column it is sorted by; `pinned`: the pinned messages, which come first,
 * are a group of their own. */
export interface Grouping {
  column: SortColumn;
  pinned: boolean;
}

const BY_DATE: Grouping = { column: 'date', pinned: false };

/** The group (header label) a message belongs to. */
export function groupOf(m: ListMessage, now: Date, by: Grouping = BY_DATE, locale?: string): string {
  return by.column !== 'date' ? columnGroup(m, by.column) : by.pinned && m.isPinned ? 'Pinned' : groupLabel(new Date(m.receivedDateTime), now, locale);
}

/** The rows of the list: a header before each group, then its messages (in the list's order) unless the group is
 * collapsed. */
export function buildRows(
  messages: readonly ListMessage[],
  now: Date,
  locale?: string,
  collapsed: ReadonlySet<string> = new Set(),
  expanded: ReadonlyMap<string, readonly MessageSummary[]> = new Map(),
  by: Grouping = BY_DATE,
): Row[] {
  const rows: Row[] = [];
  // A label can come back further down (the server compares strings its own way): the keys stay unique.
  const seen = new Map<string, number>();
  let header = null as Extract<Row, { kind: 'header' }> | null;
  for (const m of messages) {
    const label = groupOf(m, now, by, locale);
    // Names that differ in case only sort as equals: one group.
    if (label.toLowerCase() !== header?.label.toLowerCase()) {
      const n = seen.get(label) ?? 0;
      seen.set(label, n + 1);
      header = { kind: 'header', key: n ? `h:${label}:${n}` : `h:${label}`, label, collapsed: collapsed.has(label), count: 0 };
      rows.push(header);
    }
    header.count++;
    if (header.collapsed) continue;
    const children = expanded.get(m.id);
    rows.push({ kind: 'message', key: m.id, message: m, expanded: children !== undefined });
    children?.forEach((c, i) => rows.push({ kind: 'child', key: `${m.id}/${c.id}`, message: c, parent: m.id, last: i === children.length - 1 }));
  }
  return rows;
}

/** The messages the rows show (collapsed groups left out), in list order: what the arrow keys move through. */
export function shownMessages(rows: readonly Row[]): ListMessage[] {
  return rows.flatMap((r) => (r.kind === 'message' ? [r.message] : []));
}

/** Where the keyboard is in the list: on a group header (by label) or on a message. */
export type ListStop = { header: string } | { message: string };

/**
 * One arrow-key step through the list with the group headers as stops of their own (365: owa.AppBoot, the mail list
 * selection navigator, cases Next and Previous). Down on a message goes to the next message; the stop after the last
 * message of a group is the next group's header. Down on an expanded header goes to the group's first message; Up on
 * the first message of a group goes to its header; Up on a header goes to the last message of the previous group, or
 * to that group's header when it is collapsed. At either end the keyboard stays where it is. `rows` leaves the
 * messages of collapsed groups out, which makes a collapsed header the single stop of its group.
 */
export function stepStop(rows: readonly Row[], from: ListStop | undefined, delta: 1 | -1): ListStop | undefined {
  const stops: ListStop[] = [];
  for (const r of rows) {
    if (r.kind === 'header') stops.push({ header: r.label });
    else if (r.kind === 'message') stops.push({ message: r.message.id });
  }
  const same = (a: ListStop, b: ListStop) => ('header' in a ? 'header' in b && a.header === b.header : 'message' in b && a.message === b.message);
  const i = from ? stops.findIndex((t) => same(t, from)) : -1;
  // Nothing (or something no longer shown) is current: the first message.
  if (i < 0) return stops.find((t) => 'message' in t);
  return stops[Math.max(0, Math.min(stops.length - 1, i + delta))];
}

/** Top offset of every row, plus the total height as the last entry. */
export function rowOffsets(rows: readonly Row[], metrics: RowMetrics = ROOMY): number[] {
  const out = new Array<number>(rows.length + 1);
  let y = 0;
  rows.forEach((r, i) => {
    out[i] = y;
    y += r.kind === 'header' ? HEADER_HEIGHT : r.kind === 'child' ? CHILD_HEIGHT : messageRowHeight(r.message, metrics);
  });
  out[rows.length] = y;
  return out;
}

/** The first row whose bottom is below `y` (binary search over the offsets). */
function rowAt(offsets: readonly number[], y: number): number {
  let lo = 0;
  let hi = Math.max(0, offsets.length - 2);
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (offsets[mid + 1] <= y) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

/** The rows to draw: `[start, end)` covering the viewport plus `overscan` pixels on each side. */
export function visibleRange(offsets: readonly number[], scrollTop: number, height: number, overscan = 400): [number, number] {
  const n = offsets.length - 1;
  if (n <= 0) return [0, 0];
  const start = rowAt(offsets, Math.max(0, scrollTop - overscan));
  const end = Math.min(n, rowAt(offsets, scrollTop + height + overscan) + 1);
  return [start, end];
}

/** The scroll position that shows row `i` whole, or null when it already is. */
export function scrollToShow(offsets: readonly number[], i: number, scrollTop: number, height: number): number | null {
  const top = offsets[i];
  const bottom = offsets[i + 1];
  if (top === undefined || bottom === undefined) return null;
  if (top < scrollTop) return top;
  if (bottom > scrollTop + height) return bottom - height;
  return null;
}

/** The message `delta` places from the selected one (clamped); the first message when none is selected. */
export function moveSelection(messages: readonly MessageSummary[], selectedId: string | undefined, delta: number): string | undefined {
  if (messages.length === 0) return undefined;
  const i = messages.findIndex((m) => m.id === selectedId);
  if (i < 0) return messages[0].id;
  return messages[Math.max(0, Math.min(messages.length - 1, i + delta))].id;
}

/**
 * The message to select after `id` leaves the list: the next one, else the previous one (Settings > Mail > Message handling >
 * Message options; Exchange: `AfterMoveOrDeleteBehavior`: the previous one first, or none when it returns to the list).
 */
export function selectionAfterRemoval(messages: readonly MessageSummary[], id: string, behavior: 'previous' | 'next' | 'returnToView' = 'next'): string | undefined {
  const i = messages.findIndex((m) => m.id === id);
  if (i < 0 || behavior === 'returnToView') return undefined;
  return (behavior === 'previous' ? (messages[i - 1] ?? messages[i + 1]) : (messages[i + 1] ?? messages[i - 1]))?.id;
}

/** The list with a local change applied to one message (a new array; the same one when nothing changed). */
export function applyPatch<T extends ListMessage>(messages: readonly T[], id: string, patch: MessagePatch): T[] {
  return messages.map((m) => (m.id === id ? (patchRow(m, patch) as T) : m));
}

export function removeMessage(messages: readonly MessageSummary[], id: string): MessageSummary[] {
  return messages.filter((m) => m.id !== id);
}

/** The sender's display text: the name, else the address. */
export function senderName(m: Pick<MessageSummary, 'from'>): string {
  const e = m.from?.emailAddress;
  return (e?.name || e?.address || '').trim() || '(Unknown sender)';
}

/** A human file size: "512 B", "12 KB", "3.4 MB". */
export function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}
