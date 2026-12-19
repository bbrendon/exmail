import { describe, expect, it } from 'vitest';
import { parseLocal } from './dates';
import { attendeeList, eventInput, type EventDraft } from './eventInput';
import { defaultCustom } from './recurrence';

const d = (s: string) => parseLocal(s) as Date;
const Z = 'Europe/Berlin';

const base: EventDraft = {
  id: '42',
  calendarId: '7',
  subject: 'Board meeting',
  start: d('2027-01-12T09:00:00'),
  end: d('2027-01-12T10:00:00'),
  allDay: false,
  location: 'Room 1',
  attendees: [
    { name: 'Ann', address: 'ann@example.com' },
    { name: 'Opt', address: 'opt@example.com' },
  ],
  original: [
    { type: 'required', emailAddress: { name: 'Ann', address: 'ann@example.com' } },
    { type: 'optional', emailAddress: { name: 'Opt', address: 'opt@example.com' } },
    { type: 'resource', emailAddress: { name: 'Room 1', address: 'room1@example.com' } },
  ],
  body: 'Agenda',
  showAs: 'busy',
  reminder: 15,
  // A "second Tuesday" series shows as custom in the form; it must not be rewritten unless touched.
  repeat: 'custom',
  custom: { ...defaultCustom(d('2027-01-12')), unit: 'month' },
  canRepeat: true,
};

describe('event requests', () => {
  it('sends only the title when only the title changed', () => {
    expect(eventInput({ ...base, subject: 'Board review' }, base, Z, false)).toEqual({ subject: 'Board review' });
    expect(eventInput(base, base, Z, false)).toEqual({});
  });

  it('keeps attendee types and resources when the people change', () => {
    const next = { ...base, attendees: [...base.attendees, { name: 'New', address: 'new@example.com' }] };
    expect(eventInput(next, base, Z, false)).toEqual({ attendees: attendeeList(next) });
    expect(attendeeList(next).map((a) => [a.emailAddress.address, a.type])).toEqual([
      ['ann@example.com', 'required'],
      ['opt@example.com', 'optional'],
      ['new@example.com', 'required'],
      ['room1@example.com', 'resource'],
    ]);
  });

  it('sends times together, and the recurrence when the day moves', () => {
    const later = { ...base, start: d('2027-01-12T11:00:00'), end: d('2027-01-12T12:00:00') };
    expect(eventInput(later, base, Z, false)).toEqual({
      start: { dateTime: '2027-01-12T11:00:00', timeZone: Z },
      end: { dateTime: '2027-01-12T12:00:00', timeZone: Z },
      isAllDay: false,
    });
    const otherDay = { ...base, repeat: 'weekly' as const, start: d('2027-01-13T09:00:00'), end: d('2027-01-13T10:00:00') };
    expect(eventInput(otherDay, { ...base, repeat: 'weekly' }, Z, false).recurrence?.pattern.daysOfWeek).toEqual(['wednesday']);
  });

  it('sends everything for a new event, with all-day ends at the next midnight', () => {
    const fresh = { ...base, id: null, allDay: true, start: d('2027-01-12'), end: d('2027-01-13'), repeat: 'none' as const, attendees: [], original: [] };
    const r = eventInput(fresh, null, Z, false);
    expect(r).toMatchObject({
      subject: 'Board meeting',
      start: { dateTime: '2027-01-12T00:00:00' },
      end: { dateTime: '2027-01-14T00:00:00' },
      isAllDay: true,
      attendees: [],
      body: { contentType: 'text', content: 'Agenda' },
      isReminderOn: true,
      reminderMinutesBeforeStart: 15,
      recurrence: null,
    });
  });

  it('turns the reminder off and leaves the series alone for one occurrence', () => {
    expect(eventInput({ ...base, reminder: null }, base, Z, false)).toEqual({ isReminderOn: false });
    const occ = { ...base, canRepeat: false };
    expect(eventInput({ ...occ, repeat: 'daily' }, occ, Z, true)).toEqual({ body: { contentType: 'text', content: 'Agenda' } });
  });
});

describe('event form additions', () => {
  it('marks optional attendees by address and keeps the resources', () => {
    const list = attendeeList({ attendees: base.attendees, original: base.original, optional: ['ann@example.com'] });
    expect(list.map((a) => [a.emailAddress.address, a.type])).toEqual([
      ['ann@example.com', 'optional'],
      ['opt@example.com', 'required'],
      ['room1@example.com', 'resource'],
    ]);
  });
  it('sends category, sensitivity and response options only when they changed', () => {
    const before: EventDraft = { ...base, categories: [], sensitivity: 'normal', responseRequested: true, allowNewTimeProposals: true };
    expect(eventInput(before, before, Z, false)).toEqual({});
    expect(eventInput({ ...before, categories: ['Red'], sensitivity: 'private', responseRequested: false, allowNewTimeProposals: false }, before, Z, false)).toEqual({
      categories: ['Red'],
      sensitivity: 'private',
      responseRequested: false,
      allowNewTimeProposals: false,
    });
  });
  it('sends the description as HTML once the editor produced it', () => {
    expect(eventInput({ ...base, bodyHtml: '<b>Agenda</b>' }, base, Z, true)).toMatchObject({ body: { contentType: 'html', content: '<b>Agenda</b>' } });
  });
});
