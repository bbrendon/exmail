import { describe, expect, it } from 'vitest';
import { NO_FILTERS, filterCount, filtersToQuery, queryToFilters } from './filters';

describe('search filters', () => {
  it('builds a query and reads it back', () => {
    const f = { ...NO_FILTERS, keywords: 'budget', from: 'carol', cc: 'dave', subject: 'q3 plan', start: '2026-12-01', end: '2026-12-10', hasAttachments: true, readStatus: 'unread' as const, categories: ['Red category'], flagged: true, mentioned: true };
    const q = filtersToQuery(f);
    expect(q).toBe('budget from:carol cc:dave subject:"q3 plan" received>=2026-12-01 received<=2026-12-10 hasattachments:yes isread:no category:"Red category" isflagged:yes ismentioned:yes');
    expect(queryToFilters(q)).toEqual(f);
    expect(filterCount(f)).toBe(10);
  });
  it('reads Read status both ways', () => {
    expect(queryToFilters('isread:yes').readStatus).toBe('read');
    expect(queryToFilters('isread:no').readStatus).toBe('unread');
    expect(filtersToQuery({ ...NO_FILTERS, readStatus: 'read' })).toBe('isread:yes');
  });
  it('keeps unknown terms as keywords and ignores bad dates', () => {
    expect(queryToFilters('hello "a b" kind:x isread:maybe').keywords).toBe('hello "a b" kind:x isread:maybe');
    expect(filtersToQuery({ ...NO_FILTERS, start: 'soon' })).toBe('');
    expect(filtersToQuery({ ...NO_FILTERS, from: 'a"b' })).toBe('from:ab');
  });
});
