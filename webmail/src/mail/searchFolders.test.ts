import { describe as suite, expect, it } from 'vitest';
import { GROUPS, KINDS, bodyOf, buildQuery, dayToInstant, defaultOlder, describe, draftOf, newDraft, parsePeople, parseQuery, parseWords, problem, type Draft, type SearchFolder } from './searchFolders';

const draft = (p: Partial<Draft>): Draft => ({ ...newDraft(), name: 'x', ...p });

suite('search folder queries', () => {
  it('offers 365s 15 types in its three groups', () => {
    expect(GROUPS.map((g) => g.label)).toEqual(['Reading mail', 'Mail from people and lists', 'Organizing mail']);
    expect(KINDS.map((k) => k.label)).toEqual([
      'Unread mail',
      'Flagged for follow-up',
      'Mail either unread or flagged for follow-up',
      'Important mail',
      'Mail sent directly to me',
      'Mail from specific people',
      'Mail from and to specific people',
      'Mail sent to public groups',
      'Categorized mail',
      'Mail with attachments',
      'Large mail',
      'Old mail',
      'Mail with specific words',
      'Pinned mail',
    ]);
  });

  it('every type builds a query the parser reads back', () => {
    const cases: Draft[] = [
      draft({ kind: 'unread' }),
      draft({ kind: 'flagged' }),
      draft({ kind: 'unreadOrFlagged' }),
      draft({ kind: 'important' }),
      draft({ kind: 'toMe' }),
      draft({ kind: 'people', people: ['a@example.com', "o'x@example.com"] }),
      draft({ kind: 'fromTo', people: ['a@example.com', 'b@example.com'] }),
      draft({ kind: 'groups', people: ['team@example.com'] }),
      draft({ kind: 'categories', categories: ['Red category', "It's"] }),
      draft({ kind: 'attachments' }),
      draft({ kind: 'large', largeKb: 5 }),
      draft({ kind: 'old', olderThan: '2026-10-10' }),
      draft({ kind: 'words', words: "budget; Q4 'plan'" }),
      draft({ kind: 'pinned' }),
    ];
    expect(cases.map((c) => c.kind).sort()).toEqual(KINDS.map((k) => k.key).sort());
    for (const c of cases) {
      expect(problem(c), c.kind).toBeNull();
      const p = parseQuery(buildQuery(c));
      expect(p, buildQuery(c)).toMatchObject({ kind: c.kind });
      // The parser's default date is relative to today; only the old-mail case carries one.
      const back = { ...c, ...p, olderThan: c.kind === 'old' ? p!.olderThan : c.olderThan };
      // Words come back normalised ("; " separated); everything else exactly.
      expect(back, c.kind).toEqual(c.kind === 'words' ? { ...c, words: "budget; Q4 'plan'" } : c);
    }
    expect(buildQuery(draft({ kind: 'large', largeKb: 100 }))).toBe('size ge 102400');
    expect(buildQuery(draft({ kind: 'people', people: ['a@b.c'] }))).toBe("from/emailAddress/address eq 'a@b.c'");
    expect(buildQuery(draft({ kind: 'fromTo', people: ['a@b.c', 'd@e.f'] }))).toBe("(participants/any(p:p/emailAddress/address eq 'a@b.c') or participants/any(p:p/emailAddress/address eq 'd@e.f'))");
    expect(buildQuery(draft({ kind: 'words', words: 'a;b' }))).toBe("(subjectOrBody contains 'a' or subjectOrBody contains 'b')");
    expect(buildQuery(draft({ kind: 'pinned' }))).toBe('isPinned eq true');
  });

  it('the old-mail day is local midnight, 70 days before today by default', () => {
    expect(defaultOlder(new Date(2026, 11, 19))).toBe('2026-10-10');
    const t = dayToInstant('2026-10-10')!;
    expect(t).toMatch(/^2026-10-1\dT\d\d:00:00Z$/);
    expect(new Date(t).getTime()).toBe(new Date(2026, 9, 10).getTime());
    expect(dayToInstant('2026-02-30')).toBeNull();
    expect(dayToInstant('soon')).toBeNull();
    expect(dayToInstant('1960-01-01')).toBeNull();
    expect(dayToInstant('2200-01-01')).toBeNull();
  });

  it('refuses a draft the server would refuse, in 365 words where it has them', () => {
    expect(problem(draft({ name: '  ', kind: 'unread' }))).toBe('Please enter a search folder name');
    expect(problem(draft({ kind: '' }))).toBe('Please select a search folder type');
    expect(problem(draft({ kind: 'categories', categories: Array.from({ length: 11 }, (_, i) => `c${i}`) }))).toBe("You can't add more than 10 categories to a search folder.");
    expect(problem(draft({ kind: 'people', people: ['not an address'] }))).not.toBeNull();
    expect(problem(draft({ kind: 'fromTo', people: [] }))).not.toBeNull();
    expect(problem(draft({ kind: 'groups', people: Array.from({ length: 11 }, (_, i) => `p${i}@example.com`) }))).toMatch(/more than 10 people/);
    expect(problem(draft({ kind: 'large', largeKb: 0 }))).not.toBeNull();
    expect(problem(draft({ kind: 'large', largeKb: 2_000_001 }))).not.toBeNull();
    expect(problem(draft({ kind: 'old', olderThan: '' }))).not.toBeNull();
    expect(problem(draft({ kind: 'words', words: ' ; ' }))).not.toBeNull();
    expect(problem(draft({ kind: 'words', words: Array.from({ length: 11 }, (_, i) => `w${i}`).join(';') }))).toMatch(/more than 10 keywords/);
    expect(problem(draft({ kind: 'words', words: 'x'.repeat(257) }))).toMatch(/at most 256/);
    expect(problem(draft({ kind: 'unread', filterFolders: true, sources: [] }))).not.toBeNull();
    expect(problem(draft({ kind: 'unread', filterFolders: false, sources: [] }))).toBeNull();
  });

  it('a query the form cannot show is not editable', () => {
    expect(parseQuery(null)).toBeNull();
    expect(parseQuery("isRead eq false and importance eq 'high'")).toBeNull();
    expect(parseQuery('size ge 1000')).toBeNull();
    expect(parseQuery('receivedDateTime lt yesterday')).toBeNull();
  });

  it('parses typed addresses and keywords', () => {
    expect(parsePeople('A@b.c; d@e.f, a@b.c  g@h.i')).toEqual(['a@b.c', 'd@e.f', 'g@h.i']);
    expect(parseWords(' Budget ; budget;; plan b ')).toEqual(['Budget', 'plan b']);
  });

  it('reads a folder of the server into a draft and describes it', () => {
    const f: SearchFolder = { '@odata.type': '#microsoft.graph.mailSearchFolder', id: '9', displayName: 'Mine', parentFolderId: '1', unreadItemCount: 0, totalItemCount: 0, isSupported: true, includeNestedFolders: true, sourceFolderIds: ['5'], filterQuery: 'isRead eq false' };
    expect(draftOf(f)).toMatchObject({ name: 'Mine', kind: 'unread', nested: true, filterFolders: true, sources: ['5'] });
    expect(draftOf({ ...f, sourceFolderIds: ['msgfolderroot'] })).toMatchObject({ filterFolders: false, sources: [], nested: true });
    expect(draftOf({ ...f, isSupported: false })).toBeNull();
    expect(describe(f, new Map([['5', 'Inbox']]))).toBe('Searches Inbox and their subfolders');
    expect(bodyOf(draft({ kind: 'unread', name: ' Mine ' }))).toMatchObject({ displayName: 'Mine', filterQuery: 'isRead eq false', sourceFolderIds: ['msgfolderroot'], includeNestedFolders: true });
    expect(bodyOf(draft({ kind: 'unread', filterFolders: true, sources: ['5'], nested: false }))).toMatchObject({ sourceFolderIds: ['5'], includeNestedFolders: false });
  });
});
