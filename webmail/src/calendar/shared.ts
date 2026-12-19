// The calendar of another person (Add calendar > From directory): its events come from getSchedule, which applies Exchange's
// free/busy rules (EWS GetUserAvailability) to what the owner shared: busy times only, or with the subject and location,
// never the private ones' details. They are drawn read-only in the person's colour.

import type { ScheduleInformation, ScheduleItem, ShowAs, ViewEvent } from './types';

const SHOWN_AS: Record<ShowAs, string> = { free: 'Free', tentative: 'Tentative', busy: 'Busy', oof: 'Away', workingElsewhere: 'Working elsewhere', unknown: 'Busy' };

export function sharedEventOf(address: string, ownerName: string, it: ScheduleItem, index: number): ViewEvent {
  const subject = it.subject?.trim() || (it.isPrivate ? 'Private appointment' : SHOWN_AS[it.status] ?? 'Busy');
  return {
    id: `shared:${address}:${index}:${it.start.dateTime}`,
    type: 'singleInstance',
    seriesMasterId: null,
    iCalUId: '',
    changeKey: '',
    subject,
    bodyPreview: '',
    body: { contentType: 'text', content: '' },
    start: it.start,
    end: it.end,
    originalStartTimeZone: it.start.timeZone,
    isAllDay: false,
    location: { displayName: it.location ?? '' },
    attendees: [],
    organizer: { emailAddress: { name: ownerName, address } },
    isOrganizer: false,
    responseStatus: { response: 'none' },
    responseRequested: false,
    showAs: it.status,
    isReminderOn: false,
    reminderMinutesBeforeStart: 0,
    sensitivity: it.isPrivate ? 'private' : 'normal',
    importance: 'normal',
    categories: [],
    isCancelled: false,
    isDraft: false,
    recurrence: null,
    calendarId: `shared:${address}`,
    readOnly: true,
  };
}

/** The events of one schedule entry; a person who shared nothing (an error entry) has none. */
export function sharedEvents(address: string, ownerName: string, info: ScheduleInformation | undefined): ViewEvent[] {
  if (!info || info.error) return [];
  return (info.scheduleItems ?? []).filter((i) => i.status !== 'free').map((i, n) => sharedEventOf(address, ownerName, i, n));
}
