import { describe, expect, it } from 'vitest';
import { weekNumber } from './dates';
import { isSharingInvitation } from './SharingInviteBar';

function row(y: number, m: number, d: number): Date[] {
  return Array.from({ length: 7 }, (_, i) => new Date(y, m, d + i));
}

describe('weekNumber', () => {
  it('numbers the week that holds January 1 as week 1, weeks starting on the first day of the week', () => {
    // 2027-01-01 is a Friday: the Sunday-start week Dec 27 - Jan 2 is week 1, Jan 3 - 9 is week 2.
    expect(weekNumber(row(2026, 11, 27), 0)).toBe(1);
    expect(weekNumber(row(2027, 0, 3), 0)).toBe(2);
    // Monday start: Dec 28 - Jan 3.
    expect(weekNumber(row(2026, 11, 28), 1)).toBe(1);
    expect(weekNumber(row(2027, 0, 4), 1)).toBe(2);
    expect(weekNumber(row(2026, 11, 14), 0)).toBe(51);
  });
});

describe('isSharingInvitation', () => {
  const from = { emailAddress: { name: 'Bob', address: 'bob@example.com' } };
  it('knows an IPM.Sharing message with a sender', () => {
    expect(isSharingInvitation({ itemClass: 'IPM.Sharing', from, isDraft: false })).toBe(true);
    expect(isSharingInvitation({ itemClass: 'ipm.sharing.x', from, isDraft: false })).toBe(true);
    expect(isSharingInvitation({ itemClass: 'IPM.Note', from, isDraft: false })).toBe(false);
    expect(isSharingInvitation({ itemClass: 'IPM.Sharing', from: null, isDraft: false })).toBe(false);
    expect(isSharingInvitation({ itemClass: 'IPM.Sharing', from, isDraft: true })).toBe(false);
  });
});
