// The calendar and people calls of /mail/api/v1 (crates/ex-webmail/src/calendar.rs, schedule.rs, people.rs), on top
// of the shared ApiClient. Times are asked for and sent in the browser's zone.

import type { ApiClient } from '../api/client';
import type { Collection } from '../api/types';
import { browserTimeZone, toLocalText, toUtcText } from './dates';
import type { Calendar, CalendarEvent, CalendarPermission, EventInput, FindMeetingTimesResult, ResponseAction, ScheduleInformation, SharedCalendar, SharingRole, ViewEvent } from './types';

/** The server's longest calendar view (MAX_WINDOW_DAYS). */
export const MAX_VIEW_DAYS = 62;
/** The server's longest event search window (SEARCH_WINDOW_DAYS) and text (MAX_SEARCH). */
export const MAX_SEARCH_DAYS = 366;
export const MAX_SEARCH = 255;

function prefer(zone = browserTimeZone()): Record<string, string> {
  return { Prefer: `outlook.timezone="${zone}"` };
}

const enc = encodeURIComponent;

export class CalendarApi {
  constructor(private readonly api: ApiClient) {}

  calendars(): Promise<Calendar[]> {
    return this.api.collection<Calendar>('/me/calendars');
  }

  createCalendar(name: string): Promise<Calendar> {
    return this.api.request<Calendar>('/me/calendars', { method: 'POST', body: { name } });
  }

  renameCalendar(id: string, name: string): Promise<Calendar> {
    return this.api.request<Calendar>(`/me/calendars/${enc(id)}`, { method: 'PATCH', body: { name } });
  }

  deleteCalendar(id: string): Promise<void> {
    return this.api.request<void>(`/me/calendars/${enc(id)}`, { method: 'DELETE' });
  }

  permissions(calendarId: string): Promise<CalendarPermission[]> {
    return this.api.collection<CalendarPermission>(`/me/calendars/${enc(calendarId)}/calendarPermissions`);
  }

  share(calendarId: string, address: string, role: SharingRole): Promise<CalendarPermission> {
    return this.api.request<CalendarPermission>(`/me/calendars/${enc(calendarId)}/calendarPermissions`, { method: 'POST', body: { emailAddress: { address }, role } });
  }

  changeSharing(calendarId: string, address: string, role: SharingRole): Promise<CalendarPermission> {
    return this.api.request<CalendarPermission>(`/me/calendars/${enc(calendarId)}/calendarPermissions/${enc(address)}`, { method: 'PATCH', body: { role } });
  }

  stopSharing(calendarId: string, address: string): Promise<void> {
    return this.api.request<void>(`/me/calendars/${enc(calendarId)}/calendarPermissions/${enc(address)}`, { method: 'DELETE' });
  }

  sharedCalendars(): Promise<SharedCalendar[]> {
    return this.api.collection<SharedCalendar>('/me/sharedCalendars');
  }

  addSharedCalendar(address: string): Promise<SharedCalendar> {
    return this.api.request<SharedCalendar>('/me/sharedCalendars', { method: 'POST', body: { address } });
  }

  removeSharedCalendar(address: string): Promise<void> {
    return this.api.request<void>(`/me/sharedCalendars/${enc(address)}`, { method: 'DELETE' });
  }

  /**
   * The events of another person's calendar the owner shared with Reviewer rights or more (`/me/sharedCalendars/{address}/calendarView`):
   * the events themselves, private ones as "Private appointment". `canEdit`: the viewer may change them.
   */
  async sharedView(address: string, ownerName: string, canEdit: boolean, start: Date, end: Date): Promise<ViewEvent[]> {
    const limit = new Date(start.getTime() + MAX_VIEW_DAYS * 86_400_000);
    const to = end > limit ? limit : end;
    const out: ViewEvent[] = [];
    let path: string | undefined = `/me/sharedCalendars/${enc(address)}/calendarView?startDateTime=${enc(toUtcText(start))}&endDateTime=${enc(toUtcText(to))}&$top=500`;
    for (let page = 0; path && page < 20; page++) {
      const body: Collection<CalendarEvent> = await this.api.request<Collection<CalendarEvent>>(path, { headers: prefer() });
      for (const e of body.value ?? []) out.push({ ...e, calendarId: `shared:${address}`, sharedOwner: address, readOnly: !canEdit, organizer: e.organizer ?? { emailAddress: { name: ownerName, address } } });
      const next = body['@odata.nextLink'];
      path = next && next.startsWith('/mail/api/v1/') ? next : undefined;
    }
    return out;
  }

  sharedEvent(address: string, id: string): Promise<CalendarEvent> {
    return this.api.request<CalendarEvent>(`/me/sharedCalendars/${enc(address)}/events/${enc(id)}`, { headers: prefer() });
  }

  createShared(address: string, input: EventInput): Promise<CalendarEvent> {
    return this.api.request<CalendarEvent>(`/me/sharedCalendars/${enc(address)}/events`, { method: 'POST', body: input, headers: prefer() });
  }

  updateShared(address: string, id: string, patch: EventInput): Promise<CalendarEvent> {
    return this.api.request<CalendarEvent>(`/me/sharedCalendars/${enc(address)}/events/${enc(id)}`, { method: 'PATCH', body: patch, headers: prefer() });
  }

  removeSharedEvent(address: string, id: string): Promise<void> {
    return this.api.request<void>(`/me/sharedCalendars/${enc(address)}/events/${enc(id)}`, { method: 'DELETE' });
  }

  /**
   * The events of one calendar between two instants (expanded occurrences), every page. The window is cut to the
   * server's limit; callers ask for the days they show plus a margin.
   */
  async view(calendarId: string, start: Date, end: Date): Promise<ViewEvent[]> {
    const limit = new Date(start.getTime() + MAX_VIEW_DAYS * 86_400_000);
    const to = end > limit ? limit : end;
    const out: ViewEvent[] = [];
    let path: string | undefined =
      `/me/calendars/${enc(calendarId)}/calendarView?startDateTime=${enc(toUtcText(start))}&endDateTime=${enc(toUtcText(to))}&$top=500`;
    for (let page = 0; path && page < 20; page++) {
      const body: Collection<CalendarEvent> = await this.api.request<Collection<CalendarEvent>>(path, { headers: prefer() });
      for (const e of body.value ?? []) out.push({ ...e, calendarId });
      const next = body['@odata.nextLink'];
      path = next && next.startsWith('/mail/api/v1/') ? next : undefined;
    }
    return out;
  }

  /**
   * Events of every calendar whose subject or location holds every word of `text`, occurrences in [start, end)
   * (the server allows a year), in start order; at most `max`.
   */
  async search(text: string, start: Date, end: Date, max = 200): Promise<CalendarEvent[]> {
    const q = text.trim().replace(/"/g, '').slice(0, MAX_SEARCH - 2);
    if (!q) return [];
    const limit = new Date(start.getTime() + MAX_SEARCH_DAYS * 86_400_000);
    const to = end > limit ? limit : end;
    const out: CalendarEvent[] = [];
    let path: string | undefined =
      `/me/events?$search=${enc(`"${q}"`)}&startDateTime=${enc(toUtcText(start))}&endDateTime=${enc(toUtcText(to))}&$top=100`;
    for (let page = 0; path && out.length < max && page < 10; page++) {
      const body: Collection<CalendarEvent> = await this.api.request<Collection<CalendarEvent>>(path, { headers: prefer() });
      out.push(...(body.value ?? []));
      const next = body['@odata.nextLink'];
      path = next && next.startsWith('/mail/api/v1/') ? next : undefined;
    }
    return out.slice(0, max);
  }

  event(id: string): Promise<CalendarEvent> {
    return this.api.request<CalendarEvent>(`/me/events/${enc(id)}`, { headers: prefer() });
  }

  create(calendarId: string | null, input: EventInput): Promise<CalendarEvent> {
    const path = calendarId ? `/me/calendars/${enc(calendarId)}/events` : '/me/events';
    return this.api.request<CalendarEvent>(path, { method: 'POST', body: input, headers: prefer() });
  }

  update(id: string, patch: EventInput): Promise<CalendarEvent> {
    return this.api.request<CalendarEvent>(`/me/events/${enc(id)}`, { method: 'PATCH', body: patch, headers: prefer() });
  }

  remove(id: string): Promise<void> {
    return this.api.request<void>(`/me/events/${enc(id)}`, { method: 'DELETE' });
  }

  /** An attendee's answer; `proposed` (tentative or decline only): a new time for the organizer, in the browser's zone. */
  respond(id: string, action: ResponseAction, sendResponse: boolean, proposed?: { start: Date; end: Date }, comment?: string): Promise<void> {
    const zone = browserTimeZone();
    const body: Record<string, unknown> = { sendResponse };
    if (comment) body.comment = comment;
    if (proposed && action !== 'accept') {
      body.proposedNewTime = {
        start: { dateTime: toLocalText(proposed.start), timeZone: zone },
        end: { dateTime: toLocalText(proposed.end), timeZone: zone },
      };
    }
    return this.api.request<void>(`/me/events/${enc(id)}/${action}`, { method: 'POST', body });
  }

  cancel(id: string, comment?: string): Promise<void> {
    return this.api.request<void>(`/me/events/${enc(id)}/cancel`, { method: 'POST', body: comment ? { comment } : {} });
  }

  /** Free/busy of `addresses` over one window, in `interval`-minute slots. */
  async schedule(addresses: string[], start: Date, end: Date, interval = 30): Promise<ScheduleInformation[]> {
    const zone = browserTimeZone();
    const local = (d: Date) => ({ dateTime: toUtcText(d).replace('Z', ''), timeZone: 'UTC' });
    const body = await this.api.request<{ value: ScheduleInformation[] }>('/me/calendar/getSchedule', {
      method: 'POST',
      body: { schedules: addresses.slice(0, 100), startTime: local(start), endTime: local(end), availabilityViewInterval: interval },
      headers: prefer(zone),
    });
    return body.value ?? [];
  }

  /**
   * The server's suggested meeting times (MeetingSuggester): `minutes` long, from the start of `from`'s day for `days` days,
   * for the signed-in user and the attendees. Times come back in the browser's zone.
   */
  async findMeetingTimes(attendees: { address: string; name?: string }[], from: Date, days: number, minutes: number, max = 6): Promise<FindMeetingTimesResult> {
    const zone = browserTimeZone();
    const local = (d: Date) => ({ dateTime: toLocalText(d), timeZone: zone });
    const start = new Date(from.getFullYear(), from.getMonth(), from.getDate());
    const end = new Date(start.getFullYear(), start.getMonth(), start.getDate() + days);
    return this.api.request<FindMeetingTimesResult>('/me/findMeetingTimes', {
      method: 'POST',
      body: {
        attendees: attendees.slice(0, 100).map((a) => ({ type: 'required', emailAddress: { address: a.address, name: a.name ?? '' } })),
        timeConstraint: { activityDomain: 'work', timeslots: [{ start: local(start), end: local(end) }] },
        meetingDuration: `PT${Math.max(30, Math.min(1440, Math.round(minutes / 30) * 30))}M`,
        maxCandidates: max,
        returnSuggestionReasons: true,
      },
      headers: prefer(zone),
    });
  }
}
