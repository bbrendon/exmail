// The event form's draft and the request it makes: every field for a new event; for an edit only the fields that
// changed, so a title-only edit of a meeting does not rewrite its attendees (keeping rooms and optional attendees)
// or its recurrence (keeping a pattern the form cannot show, such as "second Tuesday").

import type { EmailAddress } from '../api/types';
import { addDays, startOfDay, toLocalText } from './dates';
import { buildRecurrence, type CustomRepeat, type RepeatChoice } from './recurrence';
import type { Attendee, AttendeeType, EventInput, ShowAs } from './types';

export interface EventDraft {
  /** The event changed (an occurrence, or the series master), or null for a new one. */
  id: string | null;
  calendarId: string;
  subject: string;
  start: Date;
  /** For an all-day event: its last day (the form shows it so). */
  end: Date;
  allDay: boolean;
  location: string;
  /** The people of the picker (not rooms or equipment). */
  attendees: EmailAddress[];
  /** The attendees as loaded, with their types and the resources (kept when the picker changes). */
  original: Pick<Attendee, 'type' | 'emailAddress'>[];
  /** The description as text (sent back only when changed). */
  body: string;
  /** The description as HTML, once the rich text editor produced it; sent instead of `body` then. */
  bodyHtml?: string;
  /** Addresses (lower case) of the attendees that are optional; unset keeps the types the event had. */
  optional?: string[];
  categories?: string[];
  sensitivity?: 'normal' | 'private';
  responseRequested?: boolean;
  allowNewTimeProposals?: boolean;
  showAs: ShowAs;
  reminder: number | null;
  repeat: RepeatChoice;
  custom: CustomRepeat;
  /** False for one occurrence of a series (its recurrence cannot change). */
  canRepeat: boolean;
}

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

/** The [start, end) the server stores: an all-day event runs from midnight to midnight after its last day. */
export function draftTimes(d: Pick<EventDraft, 'start' | 'end' | 'allDay'>): { start: Date; end: Date } {
  return d.allDay ? { start: startOfDay(d.start), end: addDays(startOfDay(d.end), 1) } : { start: d.start, end: d.end };
}

/** The attendee list to send: the picked people with their old type (new ones required), plus the resources. */
export function attendeeList(d: Pick<EventDraft, 'attendees' | 'original' | 'optional'>): { type: AttendeeType; emailAddress: EmailAddress }[] {
  const typeOf = new Map(d.original.map((a) => [a.emailAddress.address.toLowerCase(), a.type]));
  return [
    ...d.attendees.map((a) => {
      const key = a.address.toLowerCase();
      const type: AttendeeType = d.optional ? (d.optional.includes(key) ? 'optional' : 'required') : (typeOf.get(key) ?? 'required');
      return { type, emailAddress: a };
    }),
    ...d.original.filter((a) => a.type === 'resource').map((a) => ({ type: a.type, emailAddress: a.emailAddress })),
  ];
}

/**
 * The request of a draft. `before`: the draft as the form opened it (null for a new event); `bodyChanged`: whether
 * the description was typed in.
 */
export function eventInput(d: EventDraft, before: EventDraft | null, zone: string, bodyChanged: boolean): EventInput {
  const t = draftTimes(d);
  const out: EventInput = {};
  const changed = (k: keyof EventDraft) => !before || !same(before[k], d[k]);
  if (changed('subject')) out.subject = d.subject;
  const timesChanged = !before || !same(draftTimes(before), t) || before.allDay !== d.allDay;
  if (timesChanged) {
    out.start = { dateTime: toLocalText(t.start), timeZone: zone };
    out.end = { dateTime: toLocalText(t.end), timeZone: zone };
    out.isAllDay = d.allDay;
  }
  if (changed('location')) out.location = { displayName: d.location };
  if (changed('attendees') || changed('optional')) out.attendees = attendeeList(d);
  if (changed('showAs')) out.showAs = d.showAs;
  if (changed('reminder')) {
    out.isReminderOn = d.reminder !== null;
    if (d.reminder !== null) out.reminderMinutesBeforeStart = d.reminder;
  }
  if (!before || bodyChanged) out.body = d.bodyHtml !== undefined ? { contentType: 'html', content: d.bodyHtml } : { contentType: 'text', content: d.body };
  if (changed('categories') && (before || (d.categories ?? []).length > 0)) out.categories = d.categories ?? [];
  if (changed('sensitivity') && (before || d.sensitivity === 'private')) out.sensitivity = d.sensitivity ?? 'normal';
  if (changed('responseRequested') && (before || d.responseRequested === false)) out.responseRequested = d.responseRequested ?? true;
  if (changed('allowNewTimeProposals') && (before || d.allowNewTimeProposals === false)) out.allowNewTimeProposals = d.allowNewTimeProposals ?? true;
  // The recurrence: when its controls changed, or when a repeating event moved to another day (a weekly or
  // monthly pattern follows its start day).
  const movedDay = !!before && startOfDay(before.start).getTime() !== startOfDay(d.start).getTime();
  if (d.canRepeat && (!before || changed('repeat') || changed('custom') || (movedDay && d.repeat !== 'none'))) {
    out.recurrence = buildRecurrence(d.repeat, t.start, zone, d.custom);
  }
  return out;
}
