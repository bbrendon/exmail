import { describe, expect, it } from 'vitest';
import { looksLikeAddress, type Contact } from './api';
import { contactInput } from './ContactForm';
import { filterContacts } from './PeopleView';

const contact = (over: Partial<Contact>): Contact => ({
  id: '1',
  changeKey: '1',
  parentFolderId: '9',
  displayName: '',
  givenName: '',
  middleName: '',
  surname: '',
  nickName: '',
  companyName: '',
  department: '',
  jobTitle: '',
  officeLocation: '',
  businessHomePage: '',
  birthday: null,
  emailAddresses: [],
  businessPhones: [],
  homePhones: [],
  mobilePhone: null,
  personalNotes: '',
  categories: [],
  homeAddress: null,
  businessAddress: null,
  otherAddress: null,
  ...over,
});

const ADDR = { street: '', city: '', state: '', postalCode: '', countryOrRegion: '' };
const fields = {
  givenName: 'Ann',
  surname: 'Lee',
  displayName: '',
  companyName: '',
  jobTitle: '',
  department: '',
  email1: 'ann@example.com',
  email2: '',
  email3: '',
  mobilePhone: '',
  businessPhone: '',
  homePhone: '',
  business: ADDR,
  home: ADDR,
  birthday: '',
  personalNotes: '',
};

describe('people helpers', () => {
  it('checks addresses', () => {
    expect(looksLikeAddress('a@b.co')).toBe(true);
    expect(looksLikeAddress('a@b')).toBe(false);
    expect(looksLikeAddress('a b@c.de')).toBe(false);
  });

  it('filters contacts by every word', () => {
    const list = [
      contact({ id: '1', displayName: 'Ann Lee', emailAddresses: [{ name: 'Ann', address: 'ann@contoso.com' }] }),
      contact({ id: '2', displayName: 'Bob Stone', companyName: 'Contoso' }),
    ];
    expect(filterContacts(list, '').map((c) => c.id)).toEqual(['1', '2']);
    expect(filterContacts(list, 'contoso').map((c) => c.id)).toEqual(['1', '2']);
    expect(filterContacts(list, 'ann CONTOSO').map((c) => c.id)).toEqual(['1']);
  });

  it('sends every field on create and only changes on edit', () => {
    const created = contactInput(fields, null);
    expect(created).toMatchObject({ givenName: 'Ann', surname: 'Lee', emailAddresses: [{ address: 'ann@example.com' }], birthday: null });
    const edited = contactInput({ ...fields, mobilePhone: ' 555 ', birthday: '1990-02-03' }, fields);
    expect(edited).toEqual({ mobilePhone: '555', birthday: '1990-02-03T00:00:00Z' });
    expect(contactInput({ ...fields, email1: '' }, fields)).toEqual({ emailAddresses: [] });
  });
});
