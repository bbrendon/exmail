import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import {
  addDays,
  addMonths,
  dayDiff,
  defaultNewEventTimes,
  formatEventTime,
  parseLocal,
  rangeLabel,
  startOfWeek,
  stepAnchor,
  toLocalText,
  toUtcText,
  viewDays,
} from './dates';

// Berlin: summer time starts on 2027-03-28 (02:00 -> 03:00) and ends on 2027-10-31.
let saved: string | undefined;
beforeAll(() => {
  saved = process.env.TZ;
  process.env.TZ = 'Europe/Berlin';
});
afterAll(() => {
  if (saved === undefined) delete process.env.TZ;
  else process.env.TZ = saved;
});

const d = (s: string) => parseLocal(s) as Date;

describe('calendar dates', () => {
  it('starts weeks on Sunday and work weeks on Monday', () => {
    const sat = d('2026-12-19T15:00:00');
    expect(toLocalText(startOfWeek(sat))).toBe('2026-12-13T00:00:00');
    expect(viewDays('week', sat).map((x) => x.getDate())).toEqual([13, 14, 15, 16, 17, 18, 19]);
    // A Sunday's work week is the one after it.
    expect(viewDays('workweek', d('2026-12-13')).map((x) => x.getDate())).toEqual([14, 15, 16, 17, 18]);
    expect(viewDays('workweek', d('2026-12-19')).map((x) => x.getDate())).toEqual([14, 15, 16, 17, 18]);
    expect(startOfWeek(d('2026-12-16'), 1).getDate()).toBe(14);
  });

  it('covers whole weeks in the month view', () => {
    const days = viewDays('month', d('2026-12-13'));
    expect(days.length).toBe(35);
    expect(toLocalText(days[0])).toBe('2026-11-29T00:00:00');
    expect(toLocalText(days[34])).toBe('2027-01-02T00:00:00');
    // May 2027 starts on a Saturday: 6 rows.
    expect(viewDays('month', d('2027-05-10')).length).toBe(42);
  });

  it('keeps wall-clock times and whole days across DST changes', () => {
    const before = d('2027-03-27T09:00:00');
    expect(toLocalText(addDays(before, 1))).toBe('2027-03-28T09:00:00');
    expect(toLocalText(addDays(before, 2))).toBe('2027-03-29T09:00:00');
    expect(dayDiff(d('2027-03-27'), d('2027-03-29'))).toBe(2);
    expect(dayDiff(d('2027-10-30'), d('2027-11-01'))).toBe(2);
    const week = viewDays('week', d('2027-03-30'));
    expect(week.map((x) => x.getHours())).toEqual([0, 0, 0, 0, 0, 0, 0]);
    expect(week.map((x) => x.getDate())).toEqual([28, 29, 30, 31, 1, 2, 3]);
    // The UTC instants the view asks for follow the offset change.
    expect(toUtcText(d('2027-03-28T00:00:00'))).toBe('2027-03-27T23:00:00Z');
    expect(toUtcText(d('2027-03-29T00:00:00'))).toBe('2027-03-28T22:00:00Z');
  });

  it('steps views and clamps month ends', () => {
    expect(toLocalText(addMonths(d('2027-01-31'), 1))).toBe('2027-02-28T00:00:00');
    expect(toLocalText(stepAnchor('month', d('2027-01-31'), -1))).toBe('2026-12-01T00:00:00');
    expect(toLocalText(stepAnchor('week', d('2027-03-25'), 1))).toBe('2027-04-01T00:00:00');
    expect(toLocalText(stepAnchor('day', d('2027-03-27'), 1))).toBe('2027-03-28T00:00:00');
  });

  it('labels the date range like Outlook', () => {
    expect(rangeLabel('day', d('2026-12-13'))).toBe('December 13, 2026');
    expect(rangeLabel('week', d('2026-12-15'))).toBe('December 13–19, 2026');
    expect(rangeLabel('week', d('2026-12-01'))).toBe('Nov 29 – Dec 5, 2026');
    expect(rangeLabel('week', d('2026-12-29'))).toBe('Dec 27, 2026 – Jan 2, 2027');
    expect(rangeLabel('month', d('2026-12-13'))).toBe('December 2026');
  });

  it('parses server times and formats event times', () => {
    expect(toLocalText(d('2027-01-04T09:00:00.0000000'))).toBe('2027-01-04T09:00:00');
    expect(parseLocal('nonsense')).toBeNull();
    expect(formatEventTime(d('2027-01-04T09:00:00'), d('2027-01-04T10:30:00'), false)).toBe('Mon 1/4/2027 9:00 AM - 10:30 AM');
    expect(formatEventTime(d('2027-12-24'), d('2027-12-26'), true)).toBe('Fri 12/24/2027 - Sat 12/25/2027 (all day)');
    expect(formatEventTime(d('2027-12-24'), d('2027-12-25'), true)).toBe('Fri 12/24/2027 (all day)');
  });

  it('starts a new event at the next half hour today, at 9:00 on other days', () => {
    const now = d('2027-01-04T10:10:00');
    const t = defaultNewEventTimes(d('2027-01-04'), now);
    expect([toLocalText(t.start), toLocalText(t.end)]).toEqual(['2027-01-04T10:30:00', '2027-01-04T11:00:00']);
    expect(toLocalText(defaultNewEventTimes(d('2027-01-05'), now).start)).toBe('2027-01-05T09:00:00');
    const late = defaultNewEventTimes(d('2027-01-04'), d('2027-01-04T23:40:00'));
    expect(toLocalText(late.start)).toBe('2027-01-05T00:00:00');
  });
});
