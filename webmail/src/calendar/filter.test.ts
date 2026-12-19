import { describe, expect, it } from 'vitest';
import { NO_FILTER, eventMatches, isFiltered } from './filter';
import type { ViewEvent } from './types';

function ev(over: Partial<ViewEvent>): ViewEvent {
  return {
    id: '1', type: 'singleInstance', attendees: [], isOrganizer: true, isCancelled: false, showAs: 'busy', sensitivity: 'normal', categories: [],
    responseStatus: { response: 'organizer' }, calendarId: 'c',
    ...over,
  } as ViewEvent;
}

describe('calendar filter', () => {
  it('keeps everything without a filter', () => {
    expect(isFiltered(NO_FILTER)).toBe(false);
    expect(eventMatches(NO_FILTER, ev({}))).toBe(true);
  });
  it('splits appointments and meetings', () => {
    const meeting = ev({ attendees: [{ type: 'required', status: { response: 'none' }, emailAddress: { name: '', address: 'b@x' } }] });
    expect(eventMatches({ ...NO_FILTER, kind: 'appointments' }, meeting)).toBe(false);
    expect(eventMatches({ ...NO_FILTER, kind: 'meetings' }, meeting)).toBe(true);
    expect(eventMatches({ ...NO_FILTER, kind: 'organizer' }, meeting)).toBe(true);
  });
  it('filters by my answer', () => {
    const invited = ev({ isOrganizer: false, responseStatus: { response: 'declined' }, attendees: [{ type: 'required', status: { response: 'declined' }, emailAddress: { name: '', address: 'me@x' } }] });
    expect(eventMatches({ ...NO_FILTER, kind: 'declined' }, invited)).toBe(true);
    expect(eventMatches({ ...NO_FILTER, kind: 'accepted' }, invited)).toBe(false);
  });
  it('filters show as, recurrence, sensitivity and categories', () => {
    expect(eventMatches({ ...NO_FILTER, showAs: ['free'] }, ev({}))).toBe(false);
    expect(eventMatches({ ...NO_FILTER, recurrence: 'series' }, ev({ type: 'occurrence' }))).toBe(true);
    expect(eventMatches({ ...NO_FILTER, recurrence: 'single' }, ev({ type: 'occurrence' }))).toBe(false);
    expect(eventMatches({ ...NO_FILTER, sensitivity: 'private' }, ev({ sensitivity: 'private' }))).toBe(true);
    expect(eventMatches({ ...NO_FILTER, categories: ['Red'] }, ev({ categories: ['Blue'] }))).toBe(false);
    expect(eventMatches({ ...NO_FILTER, categories: ['Red'] }, ev({ categories: ['Red', 'Blue'] }))).toBe(true);
  });
});
