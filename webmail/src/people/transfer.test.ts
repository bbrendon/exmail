import { describe, expect, it } from 'vitest';
import type { Contact, ContactFolder } from './api';
import { contactName, navEntries } from './PeopleView';
import { MAX_IMPORT_CONTACTS, contactToVCard, contactsToCsv, parseCsv, parseVCards } from './transfer';

const base: Contact = {
  id: '1', changeKey: '1', parentFolderId: '9', displayName: 'Carol Jones', givenName: 'Carol', middleName: '', surname: 'Jones', nickName: '',
  companyName: 'Contoso', department: '', jobTitle: 'Engineer', officeLocation: '', businessHomePage: '', birthday: '1990-05-17T00:00:00Z',
  emailAddresses: [{ name: 'Carol', address: 'carol@contoso.test' }], businessPhones: ['+1 555 0100'], homePhones: [], mobilePhone: '+1 555 0101',
  personalNotes: 'Line1\nLine2, with; chars', categories: ['Friends'], homeAddress: { street: '1 Main St', city: 'Springfield', state: '', postalCode: '12345', countryOrRegion: 'US' },
  businessAddress: null, otherAddress: null,
};

describe('contact names', () => {
  it('falls back from name to company to address', () => {
    expect(contactName({ displayName: '', companyName: 'Contoso', emailAddresses: [] })).toBe('Contoso');
    expect(contactName({ displayName: '', companyName: '', emailAddresses: [{ name: '', address: 'a@b.test' }] })).toBe('a@b.test');
    expect(contactName({ displayName: 'X', companyName: 'Y', emailAddresses: [] })).toBe('X');
  });
});

describe('vCard', () => {
  it('round-trips a contact', () => {
    const [c] = parseVCards(contactToVCard(base));
    expect(c).toMatchObject({ givenName: 'Carol', surname: 'Jones', companyName: 'Contoso', jobTitle: 'Engineer', mobilePhone: '+1 555 0101', businessPhones: ['+1 555 0100'], birthday: '1990-05-17', categories: ['Friends'], personalNotes: base.personalNotes });
    expect(c.emailAddresses).toEqual([{ address: 'carol@contoso.test' }]);
    expect(c.homeAddress).toMatchObject({ street: '1 Main St', city: 'Springfield', countryOrRegion: 'US' });
  });
  it('bounds the number of cards and skips empty ones', () => {
    const many = 'BEGIN:VCARD\nFN:A\nEND:VCARD\nBEGIN:VCARD\nEND:VCARD\n'.repeat(MAX_IMPORT_CONTACTS);
    expect(parseVCards(many).length).toBe(MAX_IMPORT_CONTACTS);
  });
  it('unfolds long lines', () => {
    expect(parseVCards('BEGIN:VCARD\nFN:Long\n  Name\nEND:VCARD')[0].displayName).toBe('Long Name');
  });
});

describe('CSV', () => {
  it('round-trips through the Outlook columns', () => {
    const [c] = parseCsv(contactsToCsv([base]));
    expect(c).toMatchObject({ givenName: 'Carol', surname: 'Jones', companyName: 'Contoso', mobilePhone: '+1 555 0101', personalNotes: base.personalNotes, categories: ['Friends'] });
    expect(c.homeAddress).toMatchObject({ city: 'Springfield' });
  });
  it('reads Google headers and ignores unknown columns and bad addresses', () => {
    const l = parseCsv('Given Name,Family Name,E-mail 1 - Value,Weird\nAnn,Lee,not-an-address,x\nBo,Li,bo@x.test,y\n');
    expect(l[0]).toEqual({ givenName: 'Ann', surname: 'Lee' });
    expect(l[1].emailAddresses).toEqual([{ address: 'bo@x.test' }]);
  });
  it('does not export formulas', () => {
    expect(contactsToCsv([{ ...base, companyName: '=HYPERLINK("x")' }])).toContain(`"'=HYPERLINK(""x"")"`);
  });
});

describe('navigation tree', () => {
  const f = (id: string, over: Partial<ContactFolder>): ContactFolder => ({ id, displayName: id, parentFolderId: null, wellKnownName: null, ...over });
  it('puts folders below Deleted Items under Deleted', () => {
    const e = navEntries([f('1', { wellKnownName: 'contacts', displayName: 'Contacts' }), f('2', { displayName: 'Work' }), f('3', { displayName: 'Hiri Suggested Contacts', inDeletedItems: true })], ['Red']);
    expect(e.map((x) => `${x.depth}:${x.label}`)).toEqual(['0:Your contacts', '1:Work', '0:Favorites', '0:Your contact lists', '0:Deleted', '1:Hiri Suggested Contacts', '0:Categories', '1:Red']);
  });
});
