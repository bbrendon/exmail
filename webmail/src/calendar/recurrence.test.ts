import { describe, expect, it } from 'vitest';
import { parseLocal } from './dates';
import { buildRecurrence, choiceOf, describeRecurrence, needsSeriesPrompt, repeatLabel, targetId, type RepeatChoice } from './recurrence';

const mon = parseLocal('2027-01-04T09:00:00') as Date; // a Monday
const Z = 'Europe/Berlin';

describe('repeat choices', () => {
  it('labels the choices from the start date', () => {
    expect(repeatLabel('weekly', mon)).toBe('Every week on Monday');
    expect(repeatLabel('monthly', mon)).toBe('Every month on day 4');
    expect(repeatLabel('yearly', mon)).toBe('Every year on January 4');
  });

  it('builds what the server accepts', () => {
    expect(buildRecurrence('none', mon, Z)).toBeNull();
    expect(buildRecurrence('weekdays', mon, Z)?.pattern).toMatchObject({ type: 'weekly', daysOfWeek: ['monday', 'tuesday', 'wednesday', 'thursday', 'friday'] });
    // Weekly always names its day (the server refuses weekly without daysOfWeek).
    expect(buildRecurrence('weekly', mon, Z)?.pattern.daysOfWeek).toEqual(['monday']);
    expect(buildRecurrence('monthly', mon, Z)?.pattern).toEqual({ type: 'absoluteMonthly', interval: 1, dayOfMonth: 4 });
    expect(buildRecurrence('yearly', mon, Z)?.pattern).toEqual({ type: 'absoluteYearly', interval: 1, dayOfMonth: 4, month: 1 });
    expect(buildRecurrence('daily', mon, Z)?.range).toEqual({ type: 'noEnd', startDate: '2027-01-04', recurrenceTimeZone: Z });
  });

  it('builds custom patterns within the server limits', () => {
    const r = buildRecurrence('custom', mon, Z, { interval: 2, unit: 'week', days: [3, 1, 3], end: { type: 'numbered', count: 5000 } });
    expect(r?.pattern).toMatchObject({ type: 'weekly', interval: 2, daysOfWeek: ['monday', 'wednesday'] });
    expect(r?.range).toMatchObject({ type: 'numbered', numberOfOccurrences: 999 });
    const e = buildRecurrence('custom', mon, Z, { interval: 0, unit: 'day', days: [], end: { type: 'endDate', date: '2027-02-01' } });
    expect(e?.pattern.interval).toBe(1);
    expect(e?.range).toMatchObject({ type: 'endDate', endDate: '2027-02-01' });
  });

  it('round-trips the simple choices and falls back to custom', () => {
    for (const c of ['none', 'daily', 'weekdays', 'weekly', 'monthly', 'yearly'] as RepeatChoice[]) {
      expect(choiceOf(buildRecurrence(c, mon, Z), mon).choice).toBe(c);
    }
    const custom = choiceOf(buildRecurrence('custom', mon, Z, { interval: 3, unit: 'day', days: [], end: { type: 'noEnd' } }), mon);
    expect(custom).toMatchObject({ choice: 'custom', custom: { interval: 3, unit: 'day' } });
    const ended = choiceOf({ pattern: { type: 'daily', interval: 1 }, range: { type: 'numbered', numberOfOccurrences: 6 } }, mon);
    expect(ended).toMatchObject({ choice: 'custom', custom: { end: { type: 'numbered', count: 6 } } });
  });

  it('describes recurrences', () => {
    expect(describeRecurrence(buildRecurrence('weekdays', mon, Z)!)).toBe('Occurs every weekday');
    expect(describeRecurrence({ pattern: { type: 'daily', interval: 2 }, range: { type: 'noEnd' } })).toBe('Occurs every 2 days');
  });
});

describe('occurrence or series', () => {
  it('asks only for occurrences and exceptions of a series', () => {
    expect(needsSeriesPrompt({ type: 'singleInstance', seriesMasterId: null })).toBe(false);
    expect(needsSeriesPrompt({ type: 'occurrence', seriesMasterId: '7' })).toBe(true);
    expect(needsSeriesPrompt({ type: 'exception', seriesMasterId: '7' })).toBe(true);
    expect(needsSeriesPrompt({ type: 'seriesMaster', seriesMasterId: null })).toBe(false);
  });

  it('sends a series action to the master', () => {
    const occ = { id: '7.20270104T080000', type: 'occurrence' as const, seriesMasterId: '7' };
    expect(targetId(occ, 'occurrence')).toBe('7.20270104T080000');
    expect(targetId(occ, 'series')).toBe('7');
    expect(targetId({ id: '9', type: 'singleInstance', seriesMasterId: null }, 'series')).toBe('9');
  });
});
