import { describe, expect, it } from 'vitest';
import { sharedEvents } from './shared';

const t = (s: string) => ({ dateTime: s, timeZone: 'Europe/Berlin' });

describe('another person\'s calendar', () => {
  it('draws busy times read-only, with the subject when the owner shared it', () => {
    const ev = sharedEvents('ann@example.com', 'Ann', {
      scheduleId: 'ann@example.com',
      scheduleItems: [
        { isPrivate: false, status: 'busy', subject: 'Review', location: 'R1', start: t('2027-01-12T09:00:00'), end: t('2027-01-12T10:00:00') },
        { isPrivate: false, status: 'tentative', start: t('2027-01-12T11:00:00'), end: t('2027-01-12T12:00:00') },
        { isPrivate: true, status: 'busy', start: t('2027-01-12T13:00:00'), end: t('2027-01-12T14:00:00') },
        { isPrivate: false, status: 'free', start: t('2027-01-12T15:00:00'), end: t('2027-01-12T16:00:00') },
      ],
    });
    expect(ev.map((e) => e.subject)).toEqual(['Review', 'Tentative', 'Private appointment']);
    expect(ev.every((e) => e.readOnly && e.calendarId === 'shared:ann@example.com')).toBe(true);
    expect(new Set(ev.map((e) => e.id)).size).toBe(3);
  });
  it('shows nothing of a person who shared nothing', () => {
    expect(sharedEvents('b@x', 'B', { scheduleId: 'b@x', error: { responseCode: 'ErrorNoFreeBusyAccess', message: 'no' } })).toEqual([]);
    expect(sharedEvents('b@x', 'B', undefined)).toEqual([]);
  });
});
