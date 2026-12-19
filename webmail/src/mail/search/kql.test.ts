import { describe, expect, it } from 'vitest';
import { highlightTerms, parseQuery, searchFromUrl, searchToUrl, splitHighlight, tokenize } from './kql';
import { addToHistory, loadHistory, matchingHistory, saveHistory, HISTORY_KEY, MAX_HISTORY } from './history';

describe('KQL parsing', () => {
  it('keeps quoted runs together', () => {
    expect(tokenize('a "b c"  from:"Dana D" x')).toEqual(['a', '"b c"', 'from:"Dana D"', 'x']);
  });

  it('reads fields, free words and phrases', () => {
    const p = parseQuery('Budget from:carol subject:"q3 plan" to:Bob hasattachments:yes "net revenue"');
    expect(p.terms).toEqual(['budget', 'net revenue']);
    expect(p.from).toEqual(['carol']);
    expect(p.to).toEqual(['Bob']);
    expect(p.subject).toEqual(['q3 plan']);
    expect(p.hasAttachments).toBe(true);
  });

  it('is case-insensitive in keys and handles odd input', () => {
    expect(parseQuery('FROM:dan HasAttachments:No').from).toEqual(['dan']);
    expect(parseQuery('HasAttachments:No').hasAttachments).toBe(false);
    // An empty value or an unknown key is free text (only the value counts, as on the server).
    expect(parseQuery('from: kind:email').terms).toEqual(['email']);
    expect(parseQuery('hasattachments:maybe').terms).toEqual(['maybe']);
    expect(parseQuery('a-b and c').terms).toEqual(['a', 'b', 'c']);
    expect(parseQuery('   ').terms).toEqual([]);
  });

  it('keeps received ranges with real dates', () => {
    expect(parseQuery('received>=2026-12-01 received:12/13/2026 report').received).toEqual(['received>=2026-12-01', 'received:12/13/2026']);
    expect(parseQuery('received:soon').terms).toEqual(['soon']);
  });

  it('highlights the free text and field words, longest first', () => {
    expect(highlightTerms('budget from:carol subject:"q3 plan"')).toEqual(['q3 plan', 'budget', 'carol']);
    expect(highlightTerms('hasattachments:yes')).toEqual([]);
  });
});

describe('highlighting', () => {
  it('marks word starts only, ignoring case', () => {
    expect(splitHighlight('Budget for the budgeting team', ['budget'])).toEqual([
      { text: 'Budget', hit: true },
      { text: ' for the ', hit: false },
      { text: 'budget', hit: true },
      { text: 'ing team', hit: false },
    ]);
    expect(splitHighlight('zebra', ['ebra'])).toEqual([{ text: 'zebra', hit: false }]);
  });

  it('marks phrases anywhere and merges overlaps', () => {
    expect(splitHighlight('the q3 plan is set', ['q3 plan', 'plan'])).toEqual([
      { text: 'the ', hit: false },
      { text: 'q3 plan', hit: true },
      { text: ' is set', hit: false },
    ]);
    expect(splitHighlight('', ['x'])).toEqual([{ text: '', hit: false }]);
    expect(splitHighlight('abc', [])).toEqual([{ text: 'abc', hit: false }]);
  });
});

describe('search in the URL', () => {
  it('round-trips query and scope', () => {
    expect(searchFromUrl(searchToUrl({ query: 'from:carol budget', scope: 'folder' }))).toEqual({ query: 'from:carol budget', scope: 'folder' });
    expect(searchFromUrl(searchToUrl({ query: 'x', scope: 'all' }))).toEqual({ query: 'x', scope: 'all' });
    expect(searchToUrl({ query: '  ', scope: 'all' })).toBe('');
    expect(searchFromUrl('?search=%20%20')).toBeNull();
    expect(searchFromUrl('?search=' + 'y'.repeat(400))?.query.length).toBe(255);
  });
});

describe('search history', () => {
  it('puts the newest first, once, bounded', () => {
    let h: string[] = [];
    for (let i = 0; i < 15; i++) h = addToHistory(h, `q${i}`);
    expect(h.length).toBe(MAX_HISTORY);
    expect(h[0]).toBe('q14');
    h = addToHistory(h, 'Q10');
    expect(h[0]).toBe('Q10');
    expect(h.filter((x) => x.toLowerCase() === 'q10').length).toBe(1);
    expect(addToHistory(h, '  ')).toEqual(h);
  });

  it('survives junk in storage', () => {
    const store = new Map<string, string>();
    const s = { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => void store.set(k, v) };
    expect(loadHistory(s)).toEqual([]);
    store.set(HISTORY_KEY, '{"x":1}');
    expect(loadHistory(s)).toEqual([]);
    store.set(HISTORY_KEY, JSON.stringify(['a', 3, '', 'a', 'b']));
    expect(loadHistory(s)).toEqual(['a', 'b']);
    saveHistory(['c'], s);
    expect(loadHistory(s)).toEqual(['c']);
  });

  it('filters by what is typed', () => {
    expect(matchingHistory(['budget', 'from:carol'], 'CAR')).toEqual(['from:carol']);
    expect(matchingHistory(['a', 'b'], '')).toEqual(['a', 'b']);
  });
});
