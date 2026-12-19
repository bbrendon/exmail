// The Flag submenu's dates (365 locale: "Today", "Tomorrow", "This week" = "start in two days and due at the end of the
// work week" (`dYIaPb`), "Next week", "No date" (`CQEuFd`), "Set date"). The flag's start and due dates are the
// message's follow-up dates: the server writes them as Exchange does (`Item.SetFlag(start, due)`, messages.rs
// `apply_flags`), as dates at local midnight sent in UTC.

export type FlagWhen = 'today' | 'tomorrow' | 'thisWeek' | 'nextWeek' | 'noDate';

export interface DateTimeTimeZone {
  dateTime: string;
  timeZone: 'UTC';
}

export interface FlagDates {
  start?: Date;
  due?: Date;
}

function day(now: Date, add: number): Date {
  return new Date(now.getFullYear(), now.getMonth(), now.getDate() + add);
}

/** Outlook's quick flags relative to `now` (local days; weeks run Monday to Friday). */
export function flagDates(when: FlagWhen, now: Date): FlagDates {
  switch (when) {
    case 'today':
      return { start: day(now, 0), due: day(now, 0) };
    case 'tomorrow':
      return { start: day(now, 1), due: day(now, 1) };
    case 'thisWeek': {
      // Start in two days, due at the end of the work week (the Friday of this week, never before the start).
      const toFriday = (5 - now.getDay() + 7) % 7;
      const start = day(now, 2);
      const due = day(now, toFriday);
      return { start, due: due < start ? start : due };
    }
    case 'nextWeek': {
      const toMonday = ((8 - now.getDay()) % 7) || 7;
      return { start: day(now, toMonday), due: day(now, toMonday + 4) };
    }
    case 'noDate':
      return {};
  }
}

export function utc(d: Date): DateTimeTimeZone {
  return { dateTime: d.toISOString().replace(/Z$/, ''), timeZone: 'UTC' };
}

/** The PATCH member of a flag with these dates. */
export function flagPatch(d: FlagDates): { flagStatus: 'flagged'; startDateTime?: DateTimeTimeZone; dueDateTime?: DateTimeTimeZone } {
  return { flagStatus: 'flagged', ...(d.start ? { startDateTime: utc(d.start) } : {}), ...(d.due ? { dueDateTime: utc(d.due) } : {}) };
}

/** `yyyy-mm-dd` of a local date (an <input type="date"> value). */
export function dateInput(d: Date): string {
  const p = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
}

export function parseDateInput(s: string): Date | undefined {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(s);
  if (!m) return undefined;
  const d = new Date(Number(m[1]), Number(m[2]) - 1, Number(m[3]));
  return Number.isNaN(d.getTime()) ? undefined : d;
}
