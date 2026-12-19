import { describe, expect, it } from 'vitest';
import { parseLocal } from './dates';
import { barsOf, offHours, suggestedTimes, withoutSelf, workPeriods } from './scheduling';

const day = parseLocal('2027-01-12') as Date;
const item = (s: string, e: string, status: 'busy' | 'tentative' | 'oof' | 'free' | 'workingElsewhere', subject?: string) => ({
  isPrivate: false,
  status,
  subject,
  start: { dateTime: `2027-01-${s}.0000000`, timeZone: 'Europe/Berlin' },
  end: { dateTime: `2027-01-${e}.0000000`, timeZone: 'Europe/Berlin' },
});

describe('scheduling assistant', () => {
  it('turns schedule items into bars of the day, clipped, without free time', () => {
    const bars = barsOf(
      {
        scheduleId: 'a@x',
        scheduleItems: [
          item('11T22:00:00', '12T01:00:00', 'oof'),
          item('12T09:00:00', '12T10:30:00', 'busy', 'Standup'),
          item('12T12:00:00', '12T13:00:00', 'free'),
          item('12T23:00:00', '13T02:00:00', 'tentative'),
          item('13T09:00:00', '13T10:00:00', 'busy'),
        ],
      },
      day,
      30,
    );
    expect(bars).toEqual([
      { from: 0, to: 60, status: 'oof' },
      { from: 540, to: 630, status: 'busy', subject: 'Standup' },
      { from: 1380, to: 1440, status: 'tentative' },
    ]);
  });

  it('falls back to the availability view, and shows nothing for an error', () => {
    const view = '0'.repeat(18) + '22' + '1' + '0'.repeat(5) + '44' + '3';
    expect(barsOf({ scheduleId: 'a@x', availabilityView: view }, day, 30)).toEqual([
      { from: 540, to: 600, status: 'busy' },
      { from: 600, to: 630, status: 'tentative' },
      { from: 780, to: 840, status: 'workingElsewhere' },
      { from: 840, to: 870, status: 'oof' },
    ]);
    expect(barsOf({ scheduleId: 'a@x', error: { responseCode: 'ErrorNoFreeBusyAccess', message: 'no' } }, day, 30)).toEqual([]);
    expect(barsOf(undefined, day, 30)).toEqual([]);
  });

  it('reads each person\'s working periods of the day from the server, clipped to the day', () => {
    const seg = (a: string, b: string) => ({ start: { dateTime: `2027-01-${a}.0000000`, timeZone: 'Europe/Berlin' }, end: { dateTime: `2027-01-${b}.0000000`, timeZone: 'Europe/Berlin' } });
    const info = { scheduleId: 'a@x', workSegments: [seg('11T09:00:00', '11T17:00:00'), seg('12T09:00:00', '12T12:30:00'), seg('12T13:30:00', '12T17:00:00'), seg('12T23:00:00', '13T08:00:00')] };
    expect(workPeriods(info, day)).toEqual([
      { from: 540, to: 750, status: 'free' },
      { from: 810, to: 1020, status: 'free' },
      { from: 1380, to: 1440, status: 'free' },
    ]);
    // A day off: nothing is working time. Not loaded, or an error: no answer (the caller shows its own hours).
    expect(workPeriods({ scheduleId: 'a@x', workSegments: [] }, day)).toEqual([]);
    expect(workPeriods({ scheduleId: 'a@x' }, day)).toBeNull();
    expect(workPeriods({ scheduleId: 'a@x', workSegments: [], error: { responseCode: 'x', message: 'y' } }, day)).toBeNull();
    expect(workPeriods(undefined, day)).toBeNull();
  });

  it('shades what lies outside the working periods', () => {
    expect(offHours([{ from: 540, to: 750 }, { from: 810, to: 1020 }])).toEqual([
      { from: 0, to: 540 },
      { from: 750, to: 810 },
      { from: 1020, to: 1440 },
    ]);
    expect(offHours([])).toEqual([{ from: 0, to: 1440 }]);
    expect(offHours([{ from: 0, to: 1440 }])).toEqual([]);
  });

  it('turns the server\'s meeting time suggestions into dates in its order', () => {
    const m = (a: string, b: string, confidence: number) => ({
      confidence,
      order: 1,
      organizerAvailability: 'free' as const,
      attendeeAvailability: [],
      meetingTimeSlot: { start: { dateTime: `2027-01-${a}.0000000`, timeZone: 'Europe/Berlin' }, end: { dateTime: `2027-01-${b}.0000000`, timeZone: 'Europe/Berlin' } },
    });
    const out = suggestedTimes([m('12T09:00:00', '12T10:00:00', 100), m('13T14:30:00', '13T15:30:00', 75), m('13T15:00:00', '13T14:00:00', 100)]);
    expect(out).toEqual([
      { start: new Date(2027, 0, 12, 9, 0), end: new Date(2027, 0, 12, 10, 0), confidence: 100, everyoneFree: true },
      { start: new Date(2027, 0, 13, 14, 30), end: new Date(2027, 0, 13, 15, 30), confidence: 75, everyoneFree: false },
    ]);
    expect(suggestedTimes(undefined)).toEqual([]);
  });

  it('leaves out the edited event itself', () => {
    const bars = [
      { from: 540, to: 600, status: 'busy' as const },
      { from: 600, to: 660, status: 'busy' as const },
    ];
    expect(withoutSelf(bars, { from: 600, to: 660 })).toEqual([bars[0]]);
    expect(withoutSelf(bars, null)).toEqual(bars);
  });
});
