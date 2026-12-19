// The list's Filter and Sort menus (analysis/95-webmail.md §2.4.1): which choices a folder has, their labels and default
// directions, the group a row belongs to under each sort order, and the sort order remembered per folder. The server
// does the filtering and sorting (crates/ex-webmail/src/view.rs). No React: unit-tested in listView.test.ts.

import type { InferenceClass, MessageSummary } from '../api/types';
import type { ListMessage } from './conversations';

// ------------------------------------------------------------------------------------------------ filter

export type ListFilter = 'all' | 'unread' | 'flagged' | 'toMe' | 'files' | 'mentions' | 'invites';

interface FilterInfo {
  label: string;
  /** The `$filter` clause. */
  clause?: string;
  /** The list's text when nothing matches (none for "To me": the folder's own). */
  empty?: string;
}

/** In the order of the menu. */
export const FILTERS: Record<ListFilter, FilterInfo> = {
  all: { label: 'All' },
  unread: { label: 'Unread', clause: 'isRead eq false', empty: 'No unread messages' },
  flagged: { label: 'Flagged', clause: "flag/flagStatus eq 'flagged'", empty: 'No flagged messages' },
  toMe: { label: 'To me', clause: 'toOrCcMe eq true' },
  files: { label: 'Has files', clause: 'hasAttachments eq true', empty: 'No messages with files' },
  mentions: { label: 'Mentions me', clause: 'mentionsMe eq true', empty: 'No @mentions for now' },
  invites: { label: 'Has calendar invites', clause: 'hasCalendarInvite eq true', empty: 'No calendar invites for now' },
};

export const FILTER_ORDER = Object.keys(FILTERS) as ListFilter[];

// ------------------------------------------------------------------------------------------------ sort

export type SortColumn = 'date' | 'from' | 'to' | 'category' | 'flag' | 'size' | 'importance' | 'subject' | 'type';

export interface Sort {
  column: SortColumn;
  desc: boolean;
}

export const DEFAULT_SORT: Sort = { column: 'date', desc: true };

interface ColumnInfo {
  label: string;
  /** The `$orderby` property. */
  orderby: string;
  /** The direction a column starts with. */
  desc: boolean;
  /** The directions' names. */
  asc: string;
  dsc: string;
  /** The direction icon's family. */
  icon: 'lines' | 'text' | 'importance';
}

const A_Z = { asc: 'A to Z', dsc: 'Z to A', icon: 'text' } as const;

export const COLUMNS: Record<SortColumn, ColumnInfo> = {
  date: { label: 'Date', orderby: 'receivedDateTime', desc: true, asc: 'Oldest on top', dsc: 'Newest on top', icon: 'lines' },
  from: { label: 'From', orderby: 'from', desc: false, ...A_Z },
  to: { label: 'To', orderby: 'toRecipients', desc: false, ...A_Z },
  category: { label: 'Category', orderby: 'categories', desc: true, ...A_Z },
  flag: { label: 'Flag status', orderby: 'flag', desc: true, asc: 'Unflagged on top', dsc: 'Completed on top', icon: 'lines' },
  size: { label: 'Size', orderby: 'size', desc: true, asc: 'Smallest on top', dsc: 'Largest on top', icon: 'lines' },
  importance: { label: 'Importance', orderby: 'importance', desc: true, asc: 'Low on top', dsc: 'High on top', icon: 'importance' },
  subject: { label: 'Subject', orderby: 'subject', desc: false, ...A_Z },
  type: { label: 'Type', orderby: 'itemClass', desc: false, asc: 'Messages on top', dsc: 'Meeting requests on top', icon: 'lines' },
};

export function directionLabel(s: Sort): string {
  return s.desc ? COLUMNS[s.column].dsc : COLUMNS[s.column].asc;
}

/** The columns a folder's menu offers. `conversations`: the list shows conversations now. */
export function columnsFor(wellKnown: string, conversations: boolean): SortColumn[] {
  const person: SortColumn = wellKnown === 'sentitems' || wellKnown === 'drafts' ? 'to' : 'from';
  return ['date', person, 'category', ...(conversations ? (['flag'] as const) : []), 'size', 'importance', 'subject', 'type'];
}

/** These columns exist for messages only: the list shows messages while it is sorted by one. */
export function needsMessages(column: SortColumn): boolean {
  return column === 'category' || column === 'subject' || column === 'type';
}

/** A column chosen in the menu: the current one keeps its direction, another one starts with its own. */
export function pickColumn(current: Sort, column: SortColumn): Sort {
  return column === current.column ? current : { column, desc: COLUMNS[column].desc };
}

/** The remembered order as this folder can show it, else the default one. `conversationView`: the user's setting (off
 * for Drafts). A message list has no flag order. */
export function effectiveSort(stored: Sort | undefined, wellKnown: string, conversationView: boolean): Sort {
  return stored && columnsFor(wellKnown, conversationView).includes(stored.column) ? stored : DEFAULT_SORT;
}

/** Pinned messages are a group of their own, at the top: newest first only, and not in these folders. */
export function showsPinned(sort: Sort, wellKnown: string): boolean {
  return sort.column === 'date' && sort.desc && !['deleteditems', 'drafts', 'junkemail', 'archive', 'outbox'].includes(wellKnown);
}

/** The list in date order, newest first, nothing filtered. */
export function isPlain(filter: ListFilter, sort: Sort): boolean {
  return filter === 'all' && sort.column === 'date' && sort.desc;
}

/** Ids the server takes to keep in an Unread list. */
const MAX_KEEP = 500;

/** The query part of a list: `&$filter=...&$orderby=...`. `keep`: messages that stay in an Unread list once read. */
export function viewQuery(cls: InferenceClass | undefined, filter: ListFilter, sort: Sort, keep: readonly string[] = []): string {
  const clauses = [cls && `inferenceClassification eq '${cls}'`, FILTERS[filter].clause].filter((c) => !!c);
  let q = clauses.length ? `&$filter=${encodeURIComponent(clauses.join(' and '))}` : '';
  if (sort.column !== 'date' || !sort.desc) q += `&$orderby=${COLUMNS[sort.column].orderby}%20${sort.desc ? 'desc' : 'asc'}`;
  if (filter === 'unread' && keep.length) q += `&keep=${keep.slice(0, MAX_KEEP).join(',')}`;
  return q;
}

// ------------------------------------------------------------------------------------------------ groups

const KB = 1024;
const MB = 1024 * KB;
const SIZES: [number, string][] = [
  [25 * MB, 'Enormous ( > 25 MB)'],
  [10 * MB, 'Huge (10 - 25 MB)'],
  [5 * MB, 'Very large (5 - 10 MB)'],
  [MB, 'Large (1 - 5 MB)'],
  [25 * KB, 'Medium (25 KB - 1 MB)'],
  [10 * KB, 'Small (10 - 25 KB)'],
];

export function sizeGroup(bytes: number): string {
  return SIZES.find(([over]) => bytes > over)?.[1] ?? 'Tiny ( < 10 KB)';
}

const TYPES: [string, string][] = [
  ['ipm.schedule.meeting.canceled', 'Meeting Cancelation'],
  ['ipm.schedule.meeting.request', 'Meeting Request'],
  ['ipm.schedule.meeting.resp.neg', 'Meeting Decline'],
  ['ipm.schedule.meeting.resp.pos', 'Meeting Acceptance'],
  ['ipm.schedule.meeting.resp.tent', 'Meeting Tentative Acceptance'],
  ['ipm.schedule.meeting', 'Meeting Request'],
  ['ipm.note.rules.ooftemplate.microsoft', 'Automatic Reply'],
  ['ipm.note.rules.replytemplate.microsoft', 'Automatic Reply'],
  ['ipm.note.nondeliveryreceipt', 'Undelivered Report'],
  ['ipm.note.deliveryreceipt', 'Undelivered Report'],
  ['report.ipm.note.ndr', 'Undelivered Report'],
  ['ipm.note', 'Message'],
];

export function typeGroup(itemClass: string): string {
  const c = itemClass.toLowerCase();
  return TYPES.find(([prefix]) => c.startsWith(prefix))?.[1] ?? 'Other';
}

/** The subject without its answer and approval prefixes, however many. */
export function subjectGroup(subject: string): string {
  return subject.replace(/^(\s*(re|fw|approve|reject): )+/i, '').trim() || 'None';
}

function person(p: MessageSummary['from'] | undefined): string {
  return (p?.emailAddress.name || p?.emailAddress.address || '').trim() || '[Unknown]';
}

/** The group header of a row in a list that is not in date order. */
export function columnGroup(m: ListMessage, column: Exclude<SortColumn, 'date'>): string {
  switch (column) {
    case 'from':
      return person(m.from);
    case 'to':
      return person(m.toRecipients[0]);
    case 'category':
      return m.categories?.[0] ?? 'None';
    case 'flag':
      return m.flag.flagStatus === 'complete' ? 'Completed' : m.flag.flagStatus === 'flagged' ? 'Followup Flag' : 'Unflagged';
    case 'size':
      return sizeGroup(m.conversation?.size ?? m.size ?? 0);
    case 'importance':
      return { high: 'High', normal: 'Normal', low: 'Low' }[m.conversation?.importance ?? m.importance];
    case 'subject':
      return subjectGroup(m.subject);
    case 'type':
      return typeGroup(m.itemClass ?? '');
  }
}

// ------------------------------------------------------------------------------------------------ remembered order

// Outlook keeps the order in the mailbox (the folder's view state in `OWA.ViewStateConfiguration`), which exmail does
// not store: here it is the browser's, as the other view choices (settings/local.ts).
export const SORTS_KEY = 'exmail.webmail.sorts';
/** Folders whose order is remembered; the oldest choice goes first. */
const MAX_SORTS = 500;

type Store = Pick<Storage, 'getItem' | 'setItem'> | undefined;

function readSorts(storage: Store): Record<string, unknown> {
  try {
    const o: unknown = JSON.parse(storage?.getItem(SORTS_KEY) ?? 'null');
    return o && typeof o === 'object' && !Array.isArray(o) ? (o as Record<string, unknown>) : {};
  } catch {
    return {};
  }
}

/** `key`: the mailbox and the folder. */
export function loadSort(key: string, storage: Store = globalThis.localStorage): Sort | undefined {
  const all = readSorts(storage);
  const v = Object.hasOwn(all, key) ? (all[key] as Partial<Sort> | null) : undefined;
  return v && typeof v === 'object' && typeof v.column === 'string' && Object.hasOwn(COLUMNS, v.column) && typeof v.desc === 'boolean' ? { column: v.column, desc: v.desc } : undefined;
}

export function saveSort(key: string, sort: Sort, storage: Store = globalThis.localStorage): void {
  const rest = Object.entries(readSorts(storage)).filter(([k]) => k !== key);
  const isDefault = sort.column === DEFAULT_SORT.column && sort.desc === DEFAULT_SORT.desc;
  const next = isDefault ? rest : [...rest.slice(-(MAX_SORTS - 1)), [key, sort] as const];
  try {
    storage?.setItem(SORTS_KEY, JSON.stringify(Object.fromEntries(next)));
  } catch {
    // Storage blocked: the choice lasts for this page only.
  }
}
