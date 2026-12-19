// The "Repeat" choices of the event form and the Graph recurrence they make (the server's parser:
// crates/ex-webmail/src/event.rs parse_recurrence: weekly and relative patterns need daysOfWeek, absolute ones
// dayOfMonth / month; numbered ranges 1-999), plus the occurrence-or-series question for recurring events.

import { WEEKDAYS, monthName, toDateText } from './dates';
import type { CalendarEvent, DayOfWeek, PatternedRecurrence } from './types';

export type RepeatChoice = 'none' | 'daily' | 'weekdays' | 'weekly' | 'monthly' | 'yearly' | 'custom';

export type CustomUnit = 'day' | 'week' | 'month' | 'year';

export interface CustomRepeat {
  interval: number;
  unit: CustomUnit;
  /** Weekly: the days (0 = Sunday). */
  days: number[];
  end: { type: 'noEnd' } | { type: 'endDate'; date: string } | { type: 'numbered'; count: number };
}

export const DAY_NAMES: DayOfWeek[] = ['sunday', 'monday', 'tuesday', 'wednesday', 'thursday', 'friday', 'saturday'];

const WEEKDAY_SET: DayOfWeek[] = ['monday', 'tuesday', 'wednesday', 'thursday', 'friday'];

/** The menu text of a choice for an event starting on `start`. */
export function repeatLabel(choice: RepeatChoice, start: Date): string {
  switch (choice) {
    case 'none':
      return "Don't repeat";
    case 'daily':
      return 'Every day';
    case 'weekdays':
      return 'Every weekday';
    case 'weekly':
      return `Every week on ${WEEKDAYS[start.getDay()]}`;
    case 'monthly':
      return `Every month on day ${start.getDate()}`;
    case 'yearly':
      return `Every year on ${monthName(start.getMonth())} ${start.getDate()}`;
    case 'custom':
      return 'Custom';
  }
}

export function defaultCustom(start: Date): CustomRepeat {
  return { interval: 1, unit: 'week', days: [start.getDay()], end: { type: 'noEnd' } };
}

function range(start: Date, end: CustomRepeat['end'], zone: string): PatternedRecurrence['range'] {
  const startDate = toDateText(start);
  switch (end.type) {
    case 'noEnd':
      return { type: 'noEnd', startDate, recurrenceTimeZone: zone };
    case 'endDate':
      return { type: 'endDate', startDate, endDate: end.date, recurrenceTimeZone: zone };
    case 'numbered':
      return { type: 'numbered', startDate, numberOfOccurrences: Math.max(1, Math.min(999, Math.round(end.count))), recurrenceTimeZone: zone };
  }
}

/** The Graph recurrence of a choice (null: no recurrence). */
export function buildRecurrence(choice: RepeatChoice, start: Date, zone: string, custom?: CustomRepeat): PatternedRecurrence | null {
  const day = DAY_NAMES[start.getDay()];
  const noEnd = range(start, { type: 'noEnd' }, zone);
  switch (choice) {
    case 'none':
      return null;
    case 'daily':
      return { pattern: { type: 'daily', interval: 1 }, range: noEnd };
    case 'weekdays':
      return { pattern: { type: 'weekly', interval: 1, daysOfWeek: WEEKDAY_SET, firstDayOfWeek: 'sunday' }, range: noEnd };
    case 'weekly':
      return { pattern: { type: 'weekly', interval: 1, daysOfWeek: [day], firstDayOfWeek: 'sunday' }, range: noEnd };
    case 'monthly':
      return { pattern: { type: 'absoluteMonthly', interval: 1, dayOfMonth: start.getDate() }, range: noEnd };
    case 'yearly':
      return { pattern: { type: 'absoluteYearly', interval: 1, dayOfMonth: start.getDate(), month: start.getMonth() + 1 }, range: noEnd };
    case 'custom': {
      const c = custom ?? defaultCustom(start);
      const interval = Math.max(1, Math.min(999, Math.round(c.interval) || 1));
      const r = range(start, c.end, zone);
      switch (c.unit) {
        case 'day':
          return { pattern: { type: 'daily', interval }, range: r };
        case 'week': {
          const days = (c.days.length ? [...new Set(c.days)].sort() : [start.getDay()]).map((d) => DAY_NAMES[d]);
          return { pattern: { type: 'weekly', interval, daysOfWeek: days, firstDayOfWeek: 'sunday' }, range: r };
        }
        case 'month':
          return { pattern: { type: 'absoluteMonthly', interval, dayOfMonth: start.getDate() }, range: r };
        case 'year':
          return { pattern: { type: 'absoluteYearly', interval, dayOfMonth: start.getDate(), month: start.getMonth() + 1 }, range: r };
      }
    }
  }
}

/** The choice (and custom settings) that show an existing recurrence in the form. */
export function choiceOf(rec: PatternedRecurrence | null, start: Date): { choice: RepeatChoice; custom: CustomRepeat } {
  const custom = defaultCustom(start);
  if (!rec) return { choice: 'none', custom };
  const p = rec.pattern;
  const r = rec.range;
  const end: CustomRepeat['end'] =
    r.type === 'numbered' ? { type: 'numbered', count: r.numberOfOccurrences ?? 1 } : r.type === 'endDate' && r.endDate ? { type: 'endDate', date: r.endDate } : { type: 'noEnd' };
  const interval = Math.max(1, p.interval || 1);
  const days = (p.daysOfWeek ?? []).map((d) => DAY_NAMES.indexOf(d)).filter((d) => d >= 0);
  const simple = interval === 1 && end.type === 'noEnd';
  if (p.type === 'daily') return simple ? { choice: 'daily', custom } : { choice: 'custom', custom: { interval, unit: 'day', days: custom.days, end } };
  if (p.type === 'weekly') {
    const sorted = [...days].sort().join(',');
    if (simple && sorted === '1,2,3,4,5') return { choice: 'weekdays', custom };
    if (simple && sorted === String(start.getDay())) return { choice: 'weekly', custom };
    return { choice: 'custom', custom: { interval, unit: 'week', days, end } };
  }
  if (p.type === 'absoluteMonthly' && p.dayOfMonth === start.getDate())
    return simple ? { choice: 'monthly', custom } : { choice: 'custom', custom: { interval, unit: 'month', days: custom.days, end } };
  if (p.type === 'absoluteYearly' && p.dayOfMonth === start.getDate() && p.month === start.getMonth() + 1)
    return simple ? { choice: 'yearly', custom } : { choice: 'custom', custom: { interval, unit: 'year', days: custom.days, end } };
  // A pattern the form cannot express (relative monthly/yearly): shown as custom of the nearest unit.
  return { choice: 'custom', custom: { interval, unit: p.type.endsWith('Yearly') ? 'year' : 'month', days, end } };
}

/** A short text of a recurrence for the peek card: "Occurs every Monday", "Occurs every 2 days". */
export function describeRecurrence(rec: PatternedRecurrence): string {
  const p = rec.pattern;
  const n = Math.max(1, p.interval || 1);
  const every = (unit: string) => (n === 1 ? `every ${unit}` : `every ${n} ${unit}s`);
  const names = (p.daysOfWeek ?? []).map((d) => d[0].toUpperCase() + d.slice(1));
  switch (p.type) {
    case 'daily':
      return `Occurs ${every('day')}`;
    case 'weekly':
      if (n === 1 && names.join() === 'Monday,Tuesday,Wednesday,Thursday,Friday') return 'Occurs every weekday';
      return `Occurs ${every('week')} on ${names.join(', ')}`;
    case 'absoluteMonthly':
      return `Occurs ${every('month')} on day ${p.dayOfMonth}`;
    case 'relativeMonthly':
      return `Occurs ${every('month')} on the ${p.index ?? 'first'} ${names.join(', ')}`;
    case 'absoluteYearly':
      return `Occurs ${every('year')} on ${monthName((p.month ?? 1) - 1)} ${p.dayOfMonth}`;
    case 'relativeYearly':
      return `Occurs ${every('year')} on the ${p.index ?? 'first'} ${names.join(', ')} of ${monthName((p.month ?? 1) - 1)}`;
  }
}

/** Whether opening, changing or deleting `e` must first ask "this event or the whole series". */
export function needsSeriesPrompt(e: Pick<CalendarEvent, 'type' | 'seriesMasterId'>): boolean {
  return (e.type === 'occurrence' || e.type === 'exception') && !!e.seriesMasterId;
}

export type SeriesScope = 'occurrence' | 'series';

/** The id an action on `e` in `scope` goes to: the occurrence itself, or its series master. */
export function targetId(e: Pick<CalendarEvent, 'id' | 'type' | 'seriesMasterId'>, scope: SeriesScope): string {
  return scope === 'series' && needsSeriesPrompt(e) ? (e.seriesMasterId as string) : e.id;
}

