import { describe, expect, it } from 'vitest';
import { addRecipients, fromRecipients, isAddress, parseRecipient, parseRecipients, pillLabel, splitRecipients, toRecipients } from './recipients';

describe('recipient text', () => {
  it('splits at ; , and line breaks outside quotes and brackets', () => {
    expect(splitRecipients('a@b.c; d@e.f,g@h.i\nj@k.l')).toEqual(['a@b.c', 'd@e.f', 'g@h.i', 'j@k.l']);
    expect(splitRecipients('"Doe, Jane" <jane@x.org>; ;  ')).toEqual(['"Doe, Jane" <jane@x.org>']);
    expect(splitRecipients('Odd <a,b@x.org>')).toEqual(['Odd <a,b@x.org>']);
  });

  it('parses bare, bracketed, named and quoted entries', () => {
    expect(parseRecipient('bob@example.com')).toEqual({ name: 'bob@example.com', address: 'bob@example.com' });
    expect(parseRecipient('<bob@example.com>')).toEqual({ name: 'bob@example.com', address: 'bob@example.com' });
    expect(parseRecipient('Bob Example <bob@example.com>')).toEqual({ name: 'Bob Example', address: 'bob@example.com' });
    expect(parseRecipient('"Doe, Jane" <jane@x.org>')).toEqual({ name: 'Doe, Jane', address: 'jane@x.org' });
    expect(parseRecipient('mailto:a@b.co')).toEqual({ name: 'a@b.co', address: 'a@b.co' });
    for (const bad of ['bob', 'bob@', '@x.org', 'a b@x.org', 'Name <nope>', 'a@b', '']) expect(parseRecipient(bad)).toBeNull();
  });

  it('keeps the order, drops repeats (any case) and reports what is not an address', () => {
    const r = parseRecipients('a@b.co; Bob <B@x.org>; nonsense; b@X.org; A@B.CO');
    expect(r.valid.map((v) => v.address)).toEqual(['a@b.co', 'B@x.org']);
    expect(r.invalid).toEqual(['nonsense']);
  });

  it('adds without repeats and labels pills by name', () => {
    const list = addRecipients([{ name: 'Bob', address: 'bob@x.org' }], [{ name: 'bob@x.org', address: 'BOB@x.org' }, { name: 'c@x.org', address: 'c@x.org' }]);
    expect(list.map((r) => r.address)).toEqual(['bob@x.org', 'c@x.org']);
    expect(list.map(pillLabel)).toEqual(['Bob', 'c@x.org']);
    expect(isAddress('x@y.z')).toBe(true);
  });

  it('maps to and from Graph recipients (no name when it is the address)', () => {
    const graph = toRecipients([{ name: 'Bob', address: 'bob@x.org' }, { name: 'c@x.org', address: 'c@x.org' }]);
    expect(graph).toEqual([{ emailAddress: { name: 'Bob', address: 'bob@x.org' } }, { emailAddress: { name: '', address: 'c@x.org' } }]);
    expect(fromRecipients(graph)).toEqual([{ name: 'Bob', address: 'bob@x.org' }, { name: 'c@x.org', address: 'c@x.org' }]);
    expect(fromRecipients(undefined)).toEqual([]);
  });
});

import { splitRecipients as splitR } from './recipients';
describe('recipient separators setting', () => {
  it('without commas only ";" and line breaks separate', () => {
    expect(splitR('a@x.com, b@y.com; c@z.com', false)).toEqual(['a@x.com, b@y.com', 'c@z.com']);
    expect(splitR('a@x.com, b@y.com; c@z.com')).toEqual(['a@x.com', 'b@y.com', 'c@z.com']);
  });
});
