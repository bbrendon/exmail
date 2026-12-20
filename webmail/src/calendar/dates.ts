// Date math of the calendar. Times are wall-clock times in the browser's zone: the client asks the server for that
// zone (`Prefer: outlook.timezone`) and sends it back with every time it writes. All arithmetic works on the
// y/m/d/h/min components (`new Date(y, m, d + n, ...)`), never by adding milliseconds, so a view across a DST change
// keeps its days and its 09:00 stays 09:00.

export type CalendarViewKind = 'day' | 'workweek' | 'week' | 'month';

export const VIEW_KINDS: CalendarViewKind[] = ['day', 'workweek', 'week', 'month'];

/**
 * Outlook's defaults: the week starts on Sunday (the capture's Week view is Sun–Sat), the work week is Mon–Fri, working
 * hours 8:00–17:00, a 30-minute time scale. Settings > Calendar > View and the mailbox's working hours replace them
 * ([`setCalendarPrefs`], called by settings/context.tsx); the views read these bindings when they render.
 */
export let WEEK_START = 0;
export let WORK_DAYS = [1, 2, 3, 4, 5];
export let WORK_START_MIN = 8 * 60;
export let WORK_END_MIN = 17 * 60;
/** Minutes per row of the time grid. */
export let TIME_SCALE = 30;
/**
 * The slot lengths of 365's Calendar View > Time scale (owa.mail.runtime "Time scale" `EXyq4d`; 5/10/30 minutes, 1 hour). Exchange's
 * server setting (`HourIncrement`) knows only 15 and 30: the other lengths are kept in this browser (`wm.calendar.timeScale`).
 */
export const TIME_SCALES = [60, 30, 15, 10, 6, 5] as const;
const SCALE_KEY = 'wm.calendar.timeScale';
export function timeScaleOverride(): number | undefined {
  try {
    const n = Number(localStorage.getItem(SCALE_KEY));
    return (TIME_SCALES as readonly number[]).includes(n) && n !== 15 && n !== 30 ? n : undefined;
  } catch {
    return undefined;
  }
}
export function setTimeScaleOverride(n: number | null): void {
  try {
    if (n === null) localStorage.removeItem(SCALE_KEY);
    else localStorage.setItem(SCALE_KEY, String(n));
  } catch {
    /* storage unavailable */
  }
}
export function timeScaleLabel(n: number): string {
  return n === 60 ? '1 hour' : `${n} minutes`;
}
/** Settings > Calendar > Events and invitations: the reminder of a new event (minutes) and its length (minutes). */
export let DEFAULT_REMINDER_MINUTES = 15;
export let DEFAULT_MEETING_MINUTES = 30;
/** Settings > Calendar > View > Show week numbers. */
export let SHOW_WEEK_NUMBERS = false;

export interface CalendarPrefs {
  weekStart: number;
  workDays: number[];
  workStartMin: number;
  workEndMin: number;
  timeScale: number;
  defaultReminderMinutes?: number;
  defaultMeetingMinutes?: number;
  showWeekNumbers?: boolean;
}

export function setCalendarPrefs(p: CalendarPrefs): void {
  WEEK_START = p.weekStart;
  WORK_DAYS = p.workDays;
  WORK_START_MIN = p.workStartMin;
  WORK_END_MIN = p.workEndMin;
  TIME_SCALE = p.timeScale;
  DEFAULT_REMINDER_MINUTES = p.defaultReminderMinutes ?? 15;
  DEFAULT_MEETING_MINUTES = p.defaultMeetingMinutes ?? 30;
  SHOW_WEEK_NUMBERS = p.showWeekNumbers === true;
}

export const MINUTE = 60_000;

export function startOfDay(d: Date): Date {
  return new Date(d.getFullYear(), d.getMonth(), d.getDate());
}

export function addDays(d: Date, n: number): Date {
  return new Date(d.getFullYear(), d.getMonth(), d.getDate() + n, d.getHours(), d.getMinutes(), d.getSeconds());
}

export function addMonths(d: Date, n: number): Date {
  // Clamp the day (Jan 31 + 1 month = Feb 28/29).
  const y = d.getFullYear();
  const m = d.getMonth() + n;
  const last = new Date(y, m + 1, 0).getDate();
  return new Date(y, m, Math.min(d.getDate(), last), d.getHours(), d.getMinutes());
}

/** `d` with its time of day set to `minutes` after midnight (component-wise, so DST-safe). */
export function atMinutes(d: Date, minutes: number): Date {
  return new Date(d.getFullYear(), d.getMonth(), d.getDate(), Math.floor(minutes / 60), minutes % 60);
}

export function minutesOfDay(d: Date): number {
  return d.getHours() * 60 + d.getMinutes();
}

export function sameDay(a: Date, b: Date): boolean {
  return a.getFullYear() === b.getFullYear() && a.getMonth() === b.getMonth() && a.getDate() === b.getDate();
}

/** Whole calendar days from `a` to `b` (both taken at their date; DST-proof). */
export function dayDiff(a: Date, b: Date): number {
  const ua = Date.UTC(a.getFullYear(), a.getMonth(), a.getDate());
  const ub = Date.UTC(b.getFullYear(), b.getMonth(), b.getDate());
  return Math.round((ub - ua) / 86_400_000);
}

export function startOfWeek(d: Date, weekStart = WEEK_START): Date {
  const day = startOfDay(d);
  return addDays(day, -((day.getDay() - weekStart + 7) % 7));
}

export function startOfMonth(d: Date): Date {
  return new Date(d.getFullYear(), d.getMonth(), 1);
}

/** The days a view shows around `anchor`. Month: the whole weeks that cover the month (5 or 6 rows). */
export function viewDays(kind: CalendarViewKind, anchor: Date, weekStart = WEEK_START): Date[] {
  const a = startOfDay(anchor);
  switch (kind) {
    case 'day':
      return [a];
    case 'week': {
      const s = startOfWeek(a, weekStart);
      return Array.from({ length: 7 }, (_, i) => addDays(s, i));
    }
    case 'workweek': {
      // The work days of the week (Sun-Sat) that holds the anchor.
      const s = startOfWeek(a, weekStart);
      return WORK_DAYS.map((wd) => addDays(s, (wd - weekStart + 7) % 7)).sort((a, b) => a.getTime() - b.getTime());
    }
    case 'month': {
      const first = startOfMonth(a);
      const s = startOfWeek(first, weekStart);
      const last = new Date(a.getFullYear(), a.getMonth() + 1, 0);
      const weeks = Math.ceil((dayDiff(s, last) + 1) / 7);
      return Array.from({ length: weeks * 7 }, (_, i) => addDays(s, i));
    }
  }
}

/** The anchor after "next" (+1) or "previous" (-1) in a view. */
export function stepAnchor(kind: CalendarViewKind, anchor: Date, dir: 1 | -1): Date {
  switch (kind) {
    case 'day':
      return addDays(anchor, dir);
    case 'week':
    case 'workweek':
      return addDays(anchor, 7 * dir);
    case 'month':
      return addMonths(startOfMonth(anchor), dir);
  }
}

/** [start, end) of the days a view shows (end = the day after the last). */
export function viewRange(kind: CalendarViewKind, anchor: Date): { start: Date; end: Date } {
  const days = viewDays(kind, anchor);
  return { start: days[0], end: addDays(days[days.length - 1], 1) };
}

const MONTHS = ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December'];
export const WEEKDAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];

/** The weekday names in the order of a week starting on WEEK_START (column heads). */
export function weekdayHeads(weekStart = WEEK_START): string[] {
  return WEEKDAYS.map((_, i) => WEEKDAYS[(i + weekStart) % 7]);
}

/**
 * The number of a week row of a month view or date picker: the week that holds January 1 is week 1 (Outlook's "first week of the
 * year starts on Jan 1", the en-US rule), weeks start on the user's first day of the week. A row that spans two years takes the
 * number of the new year (week 1), as 365 shows it. `week` is the row's seven days.
 */
export function weekNumber(week: Date[], weekStart = WEEK_START): number {
  const last = week[week.length - 1];
  const first = week[0];
  const jan1 = Date.UTC(last.getFullYear(), 0, 1);
  const jan1Dow = new Date(jan1).getUTCDay();
  const firstWeek = jan1 - ((jan1Dow - weekStart + 7) % 7) * 86_400_000;
  const row = Date.UTC(first.getFullYear(), first.getMonth(), first.getDate());
  return Math.max(1, Math.floor((row - firstWeek) / (7 * 86_400_000)) + 1);
}

export function monthName(m: number): string {
  return MONTHS[m];
}

/** The date-range button of the toolbar: "December 13, 2026", "December 13–19, 2026", "Nov 29 – Dec 5, 2026", "December 2026". */
export function rangeLabel(kind: CalendarViewKind, anchor: Date): string {
  if (kind === 'month') return `${MONTHS[anchor.getMonth()]} ${anchor.getFullYear()}`;
  const days = viewDays(kind, anchor);
  const a = days[0];
  const b = days[days.length - 1];
  if (kind === 'day') return `${MONTHS[a.getMonth()]} ${a.getDate()}, ${a.getFullYear()}`;
  if (a.getFullYear() !== b.getFullYear())
    return `${MONTHS[a.getMonth()].slice(0, 3)} ${a.getDate()}, ${a.getFullYear()} – ${MONTHS[b.getMonth()].slice(0, 3)} ${b.getDate()}, ${b.getFullYear()}`;
  if (a.getMonth() !== b.getMonth()) return `${MONTHS[a.getMonth()].slice(0, 3)} ${a.getDate()} – ${MONTHS[b.getMonth()].slice(0, 3)} ${b.getDate()}, ${b.getFullYear()}`;
  return `${MONTHS[a.getMonth()]} ${a.getDate()}–${b.getDate()}, ${a.getFullYear()}`;
}

/** "9:00 AM", "12:30 PM". */
export function formatTime(d: Date): string {
  const h = d.getHours();
  const m = d.getMinutes();
  return `${h % 12 === 0 ? 12 : h % 12}:${String(m).padStart(2, '0')} ${h < 12 ? 'AM' : 'PM'}`;
}

/** "9 AM" (hour labels of the time grid). */
export function hourLabel(h: number): string {
  return `${h % 12 === 0 ? 12 : h % 12} ${h < 12 ? 'AM' : 'PM'}`;
}

/** "Mon 12/14/2026". */
export function formatShortDate(d: Date): string {
  return `${WEEKDAYS[d.getDay()].slice(0, 3)} ${d.getMonth() + 1}/${d.getDate()}/${d.getFullYear()}`;
}

/** "Monday, December 14, 2026". */
export function formatLongDate(d: Date): string {
  return `${WEEKDAYS[d.getDay()]}, ${MONTHS[d.getMonth()]} ${d.getDate()}, ${d.getFullYear()}`;
}

/** The peek card's time line: "Mon 12/14/2026 9:00 AM - 10:00 AM", or "... (all day)". */
export function formatEventTime(start: Date, end: Date, allDay: boolean): string {
  if (allDay) {
    const last = addDays(end, -1);
    return sameDay(start, last) || last < start ? `${formatShortDate(start)} (all day)` : `${formatShortDate(start)} - ${formatShortDate(last)} (all day)`;
  }
  if (sameDay(start, end)) return `${formatShortDate(start)} ${formatTime(start)} - ${formatTime(end)}`;
  return `${formatShortDate(start)} ${formatTime(start)} - ${formatShortDate(end)} ${formatTime(end)}`;
}

/** Parses the server's wall-clock `dateTime` ("2027-01-04T09:00:00.0000000") as a local time; null when malformed. */
export function parseLocal(s: string): Date | null {
  const m = /^(\d{4})-(\d{2})-(\d{2})(?:T(\d{2}):(\d{2})(?::(\d{2}))?)?/.exec(s);
  if (!m) return null;
  return new Date(+m[1], +m[2] - 1, +m[3], +(m[4] ?? 0), +(m[5] ?? 0), +(m[6] ?? 0));
}

const p2 = (n: number) => String(n).padStart(2, '0');

/** "2027-01-04T09:00:00" (the wall-clock time the server reads with a `timeZone`). */
export function toLocalText(d: Date): string {
  return `${d.getFullYear()}-${p2(d.getMonth() + 1)}-${p2(d.getDate())}T${p2(d.getHours())}:${p2(d.getMinutes())}:00`;
}

/** "2027-01-04" (`<input type="date">`, recurrence dates). */
export function toDateText(d: Date): string {
  return `${d.getFullYear()}-${p2(d.getMonth() + 1)}-${p2(d.getDate())}`;
}

/** The UTC instant of a local time, as `calendarView` takes it ("2027-01-04T08:00:00Z"). */
export function toUtcText(d: Date): string {
  return d.toISOString().replace(/\.\d{3}Z$/, 'Z');
}

/** The browser's IANA zone (sent with every time), UTC when the browser does not say. */
export function browserTimeZone(): string {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
  } catch {
    return 'UTC';
  }
}

/** The times of the time pickers: every 30 minutes of a day, as minutes after midnight. */
export const HALF_HOURS: number[] = Array.from({ length: 48 }, (_, i) => i * 30);

/** Rounds minutes to `step` (down, or up with `up`). */
export function snapMinutes(min: number, step: number, up = false): number {
  return (up ? Math.ceil(min / step) : Math.floor(min / step)) * step;
}

/** The default times of a new event: from the next half hour (today) or 9:00 (other days), half an hour long. */
export function defaultNewEventTimes(day: Date, now: Date): { start: Date; end: Date } {
  const base = sameDay(day, now) ? atMinutes(day, snapMinutes(minutesOfDay(now), 30, true)) : atMinutes(day, 9 * 60);
  // 23:30 rounds up to 24:00, which is the next day's midnight.
  return { start: base, end: new Date(base.getFullYear(), base.getMonth(), base.getDate(), base.getHours(), base.getMinutes() + DEFAULT_MEETING_MINUTES) };
}

export function parseDateText(s: string): Date | null {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(s);
  return m ? new Date(+m[1], +m[2] - 1, +m[3]) : null;
}
