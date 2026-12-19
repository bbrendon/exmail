// The calendar's Filter menu (365: Filter, owa.16158 `calendarFilters`: General, ShowAs, Recurrence, Sensitivity and
// category groups, by "Filter by {0}"): which events the views show. Pure, client side: the events are loaded anyway.

import type { ViewEvent } from './types';

export type EventKindFilter = 'all' | 'appointments' | 'meetings' | 'organizer' | 'accepted' | 'tentative' | 'declined' | 'cancelled' | 'notResponded';

export interface CalendarFilter {
  kind: EventKindFilter;
  /** Show as values to keep; empty keeps all. */
  showAs: string[];
  /** `single` keeps events that do not repeat, `series` the repeating ones. */
  recurrence: 'any' | 'single' | 'series';
  sensitivity: 'any' | 'private' | 'notPrivate';
  /** Categories to keep (an event with at least one); empty keeps all. */
  categories: string[];
}

export const NO_FILTER: CalendarFilter = { kind: 'all', showAs: [], recurrence: 'any', sensitivity: 'any', categories: [] };

export const KIND_LABEL: Record<EventKindFilter, string> = {
  all: 'All events',
  appointments: 'Appointments',
  meetings: 'Meetings',
  organizer: 'Organizer',
  accepted: 'Accepted',
  tentative: 'Tentative',
  declined: 'Declined',
  cancelled: 'Canceled',
  notResponded: 'Not responded',
};

export const SHOW_AS_LABEL: Record<string, string> = { free: 'Free', tentative: 'Tentative', busy: 'Busy', oof: 'Out of office', workingElsewhere: 'Working elsewhere' };

export function isFiltered(f: CalendarFilter): boolean {
  return f.kind !== 'all' || f.showAs.length > 0 || f.recurrence !== 'any' || f.sensitivity !== 'any' || f.categories.length > 0;
}

function isMeeting(e: ViewEvent): boolean {
  return e.attendees.length > 0;
}

function kindMatches(kind: EventKindFilter, e: ViewEvent): boolean {
  const r = e.responseStatus?.response;
  switch (kind) {
    case 'all':
      return true;
    case 'appointments':
      return !isMeeting(e);
    case 'meetings':
      return isMeeting(e);
    case 'organizer':
      return isMeeting(e) && e.isOrganizer;
    case 'accepted':
      return isMeeting(e) && !e.isOrganizer && r === 'accepted';
    case 'tentative':
      return isMeeting(e) && !e.isOrganizer && r === 'tentativelyAccepted';
    case 'declined':
      return isMeeting(e) && !e.isOrganizer && r === 'declined';
    case 'cancelled':
      return e.isCancelled;
    case 'notResponded':
      return isMeeting(e) && !e.isOrganizer && (r === 'notResponded' || r === 'none');
  }
}

export function eventMatches(f: CalendarFilter, e: ViewEvent): boolean {
  if (!kindMatches(f.kind, e)) return false;
  if (f.showAs.length && !f.showAs.includes(e.showAs)) return false;
  const repeats = e.type !== 'singleInstance';
  if (f.recurrence === 'single' && repeats) return false;
  if (f.recurrence === 'series' && !repeats) return false;
  const priv = e.sensitivity === 'private';
  if (f.sensitivity === 'private' && !priv) return false;
  if (f.sensitivity === 'notPrivate' && priv) return false;
  if (f.categories.length && !(e.categories ?? []).some((c) => f.categories.includes(c))) return false;
  return true;
}

const KEY = 'wm.calendar.filter';

export function loadFilter(): CalendarFilter {
  try {
    const v = JSON.parse(globalThis.localStorage?.getItem(KEY) ?? 'null') as Partial<CalendarFilter> | null;
    if (!v || typeof v !== 'object') return NO_FILTER;
    return {
      kind: v.kind && v.kind in KIND_LABEL ? v.kind : 'all',
      showAs: Array.isArray(v.showAs) ? v.showAs.filter((x): x is string => typeof x === 'string') : [],
      recurrence: v.recurrence === 'single' || v.recurrence === 'series' ? v.recurrence : 'any',
      sensitivity: v.sensitivity === 'private' || v.sensitivity === 'notPrivate' ? v.sensitivity : 'any',
      categories: Array.isArray(v.categories) ? v.categories.filter((x): x is string => typeof x === 'string') : [],
    };
  } catch {
    return NO_FILTER;
  }
}

export function saveFilter(f: CalendarFilter): void {
  globalThis.localStorage?.setItem(KEY, JSON.stringify(f));
}
