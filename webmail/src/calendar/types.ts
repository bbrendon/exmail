// Shapes of exmail's calendar endpoints (crates/ex-webmail/src/calendar.rs, event.rs, schedule.rs), modelled on
// Microsoft Graph's calendar, event and getSchedule resources.

import type { EmailAddress } from '../api/types';

export interface Calendar {
  id: string;
  name: string;
  /** Always "auto" from exmail; the client picks the colour (calendar/colors.ts). */
  color: string;
  hexColor: string;
  isDefaultCalendar: boolean;
  canEdit: boolean;
  canShare?: boolean;
  isRemovable?: boolean;
  owner: { name: string; address: string };
}

/** The calendar of another person kept in "Other calendars" (GET /me/sharedCalendars). */
export interface SharedCalendar {
  /** The owner's address. */
  id: string;
  name: string;
  owner: { name: string; address: string };
  canEdit: boolean;
  isShared: boolean;
  /** The level the owner gave (`freeBusyRead`, `limitedRead`, `read`, `write`). */
  role?: SharingRole;
  /** `events`: the owner's folder rights let the viewer read the events themselves; `schedule`: free/busy only (getSchedule). */
  detail?: 'events' | 'schedule';
  /** Private events show their details (the owner, FullAccess, or a delegate who may see private items). */
  canViewPrivateItems?: boolean;
}

/** Graph's calendarPermission, as the folder's permission table gives it (crates/ex-webmail/src/sharing.rs). */
export type SharingRole = 'freeBusyRead' | 'limitedRead' | 'read' | 'write';

export interface CalendarPermission {
  /** The person's address. */
  id: string;
  role: SharingRole;
  allowedRoles: SharingRole[];
  emailAddress: { name: string; address: string };
}

/** A wall-clock time in `timeZone` (exmail answers in the zone of `Prefer: outlook.timezone`). */
export interface DateTimeTimeZone {
  dateTime: string;
  timeZone: string;
}

export type ShowAs = 'free' | 'tentative' | 'busy' | 'oof' | 'workingElsewhere' | 'unknown';
export type ResponseType = 'none' | 'organizer' | 'tentativelyAccepted' | 'accepted' | 'declined' | 'notResponded';
export type AttendeeType = 'required' | 'optional' | 'resource';
export type EventType = 'singleInstance' | 'occurrence' | 'exception' | 'seriesMaster';

export interface Attendee {
  type: AttendeeType;
  status: { response: ResponseType; time?: string };
  emailAddress: EmailAddress;
}

export type PatternType = 'daily' | 'weekly' | 'absoluteMonthly' | 'relativeMonthly' | 'absoluteYearly' | 'relativeYearly';
export type DayOfWeek = 'sunday' | 'monday' | 'tuesday' | 'wednesday' | 'thursday' | 'friday' | 'saturday';
export type WeekIndex = 'first' | 'second' | 'third' | 'fourth' | 'last';

export interface RecurrencePattern {
  type: PatternType;
  interval: number;
  month?: number;
  dayOfMonth?: number;
  daysOfWeek?: DayOfWeek[];
  firstDayOfWeek?: DayOfWeek;
  index?: WeekIndex;
}

export interface RecurrenceRange {
  type: 'endDate' | 'noEnd' | 'numbered';
  startDate?: string;
  endDate?: string;
  numberOfOccurrences?: number;
  recurrenceTimeZone?: string;
}

export interface PatternedRecurrence {
  pattern: RecurrencePattern;
  range: RecurrenceRange;
}

export interface CalendarEvent {
  id: string;
  type: EventType;
  seriesMasterId: string | null;
  iCalUId: string;
  changeKey: string;
  subject: string;
  bodyPreview: string;
  body: { contentType: 'html' | 'text'; content: string };
  start: DateTimeTimeZone;
  end: DateTimeTimeZone;
  originalStartTimeZone: string;
  isAllDay: boolean;
  location: { displayName: string };
  attendees: Attendee[];
  organizer: { emailAddress: EmailAddress };
  isOrganizer: boolean;
  responseStatus: { response: ResponseType; time?: string };
  responseRequested: boolean;
  allowNewTimeProposals?: boolean;
  showAs: ShowAs;
  isReminderOn: boolean;
  reminderMinutesBeforeStart: number;
  sensitivity: 'normal' | 'personal' | 'private' | 'confidential';
  importance: 'low' | 'normal' | 'high';
  categories: string[];
  isCancelled: boolean;
  isDraft: boolean;
  recurrence: PatternedRecurrence | null;
}

/** An event of a view, with the calendar it came from. */
export interface ViewEvent extends CalendarEvent {
  calendarId: string;
  /** An event of another person's calendar (what free/busy shows of it): no peek actions. */
  readOnly?: boolean;
  /** The owner's address when the event is in a shared calendar read through the folder rights (not free/busy): its calls go through `/me/sharedCalendars/{address}`. */
  sharedOwner?: string;
}

/** What POST /me/events takes (and PATCH, field by field). */
export interface EventInput {
  subject?: string;
  body?: { contentType: 'html' | 'text'; content: string };
  start?: DateTimeTimeZone;
  end?: DateTimeTimeZone;
  isAllDay?: boolean;
  location?: { displayName: string } | null;
  attendees?: { type: AttendeeType; emailAddress: EmailAddress }[];
  showAs?: ShowAs;
  isReminderOn?: boolean;
  reminderMinutesBeforeStart?: number;
  categories?: string[];
  sensitivity?: CalendarEvent['sensitivity'];
  responseRequested?: boolean;
  allowNewTimeProposals?: boolean;
  recurrence?: PatternedRecurrence | null;
}

export type ResponseAction = 'accept' | 'tentativelyAccept' | 'decline';

export interface ScheduleItem {
  isPrivate: boolean;
  status: ShowAs;
  subject?: string;
  location?: string;
  start: DateTimeTimeZone;
  end: DateTimeTimeZone;
}

/** Graph's workingHours: days and hours in the mailbox's own zone (a Windows name, or the customized zone's rules). */
export interface WorkingHours {
  daysOfWeek: string[];
  startTime: string;
  endTime: string;
  timeZone: { name: string; '@odata.type'?: string };
}

/** One working period of a mailbox in the zone the answer is shown in (exmail's addition to getSchedule). */
export interface WorkSegment {
  start: DateTimeTimeZone;
  end: DateTimeTimeZone;
}

export interface ScheduleInformation {
  scheduleId: string;
  availabilityView?: string;
  scheduleItems?: ScheduleItem[];
  workingHours?: WorkingHours;
  workSegments?: WorkSegment[];
  error?: { responseCode: string; message: string };
}

/** An event as the views draw it: its times parsed as local wall-clock times, and its colour. */
export interface ShownEvent {
  ev: ViewEvent;
  start: Date;
  end: Date;
  color: string;
}

/** One answer of POST /me/findMeetingTimes (Graph's meetingTimeSuggestion). */
export interface MeetingTimeSuggestion {
  /** 0 to 100: how much of the meeting is free for the required attendees. */
  confidence: number;
  order: number;
  organizerAvailability: ShowAs;
  attendeeAvailability: { attendee: { type: AttendeeType; emailAddress: { address: string; name: string } }; availability: ShowAs }[];
  meetingTimeSlot: { start: DateTimeTimeZone; end: DateTimeTimeZone };
  suggestionReason?: string;
}

export interface FindMeetingTimesResult {
  emptySuggestionsReason: string;
  meetingTimeSuggestions: MeetingTimeSuggestion[];
}
