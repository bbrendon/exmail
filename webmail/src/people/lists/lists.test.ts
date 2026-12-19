import { describe, expect, it } from 'vitest';
import { listRecipients, listSummary, toMemberInputs, type ContactList } from './api';
import type { Contact } from '../api';

describe('contact lists', () => {
  it('words the row like 365', () => {
    expect(listSummary(1)).toBe('Contact list \u2022 1 email address');
    expect(listSummary(3)).toBe('Contact list \u2022 3 email addresses');
  });

  it('keeps the contact of an address that belongs to one', () => {
    const c = { id: '7', emailAddresses: [{ name: 'a', address: 'a@x.test' }, { name: 'a', address: 'B@x.test' }] } as unknown as Contact;
    expect(toMemberInputs([{ name: 'B', address: 'b@x.test' }, { name: 'z@y.test', address: 'z@y.test' }], [c])).toEqual([{ contactId: '7', emailIndex: 1 }, { name: '', address: 'z@y.test' }]);
  });

  it('mails each member once', () => {
    const l = { members: [{ id: '1', name: 'A', address: 'a@x.test', kind: 'oneOff' }, { id: '2', name: 'A2', address: 'A@x.test', kind: 'oneOff' }] } as unknown as ContactList;
    expect(listRecipients(l)).toHaveLength(1);
  });
});
