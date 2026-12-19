import { describe, expect, it } from 'vitest';
import type { MessageSummary } from '../api/types';
import { headerBlock, relatedQuery, withBlocked } from './messageExtras';
import { meetingOf } from './meetingPrefill';

const m = (over: Partial<MessageSummary> = {}) => ({ subject: 'RE: Budget "plan"', from: { emailAddress: { name: 'Carol', address: 'Carol@Example.net' } }, toRecipients: [{ emailAddress: { name: 'Me', address: 'me@example.com' } }, { emailAddress: { name: 'Dan', address: 'dan@example.net' } }], ...over }) as MessageSummary;

describe('message extras', () => {
  it('unfolds the header block', () => {
    expect(headerBlock('A: 1\r\nB: two\r\n three\r\n\r\nbody: x')).toEqual(['A: 1', 'B: two three']);
  });
  it('keeps the blocked list free of duplicates', () => {
    expect(withBlocked(['a@x.com'], 'A@X.com', true)).toEqual(['a@x.com']);
    expect(withBlocked(['b@x.com'], 'A@X.com', true)).toEqual(['b@x.com', 'a@x.com']);
    expect(withBlocked(['a@x.com', 'b@x.com'], 'A@x.com', false)).toEqual(['b@x.com']);
  });
  it('builds the Find related searches', () => {
    expect(relatedQuery(m(), 'sender')).toBe('from:carol@example.net');
    expect(relatedQuery(m(), 'conversation')).toBe('subject:"Budget plan"');
    expect(relatedQuery(m({ from: null }), 'sender')).toBeUndefined();
  });
  it('takes the people of a reply with meeting, once and not the user', () => {
    const p = meetingOf(m(), 'me@example.com');
    expect(p.attendees.map((a) => a.address)).toEqual(['Carol@Example.net', 'dan@example.net']);
  });
});
