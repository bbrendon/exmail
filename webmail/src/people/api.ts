// The contacts and people calls of /mail/api/v1 (crates/ex-webmail/src/people.rs), shaped like Microsoft Graph's
// contact, contactFolder and person resources.

import type { ApiClient } from '../api/client';
import type { EmailAddress } from '../api/types';

export interface ContactFolder {
  id: string;
  displayName: string;
  parentFolderId: string | null;
  wellKnownName: string | null;
  /** The folder lies below Deleted Items (365 lists it under "Deleted"). */
  inDeletedItems?: boolean;
}

export interface PhysicalAddress {
  street: string;
  city: string;
  state: string;
  postalCode: string;
  countryOrRegion: string;
}

export interface Contact {
  id: string;
  changeKey: string;
  parentFolderId: string;
  displayName: string;
  givenName: string;
  middleName: string;
  surname: string;
  nickName: string;
  companyName: string;
  department: string;
  jobTitle: string;
  officeLocation: string;
  businessHomePage: string;
  birthday: string | null;
  emailAddresses: EmailAddress[];
  businessPhones: string[];
  homePhones: string[];
  mobilePhone: string | null;
  personalNotes: string;
  categories: string[];
  homeAddress: PhysicalAddress | null;
  businessAddress: PhysicalAddress | null;
  otherAddress: PhysicalAddress | null;
}

/** What POST and PATCH take (field by field; null or "" clears). */
export type ContactInput = Partial<Omit<Contact, 'id' | 'changeKey' | 'parentFolderId' | 'emailAddresses' | 'homeAddress' | 'businessAddress' | 'otherAddress'>> & {
  emailAddresses?: { name?: string; address: string }[];
  homeAddress?: Partial<PhysicalAddress> | null;
  businessAddress?: Partial<PhysicalAddress> | null;
};

/** A person from GET /me/people: the mailbox's contacts first, then the directory. */
export interface Person {
  id: string;
  displayName: string;
  givenName?: string;
  surname?: string;
  companyName?: string;
  jobTitle?: string;
  scoredEmailAddresses: { address: string; relevanceScore: number }[];
  personType: { class: string; subclass: string };
}

/** The server's longest search text. */
export const MAX_SEARCH = 255;

const enc = encodeURIComponent;

export class PeopleApi {
  constructor(private readonly api: ApiClient) {}

  folders(): Promise<ContactFolder[]> {
    return this.api.collection<ContactFolder>('/me/contactFolders');
  }

  /** Every contact of a folder, by display name. */
  contacts(folderId: string): Promise<Contact[]> {
    return this.api.collection<Contact>(`/me/contactFolders/${enc(folderId)}/contacts?$top=1000`);
  }

  contact(id: string): Promise<Contact> {
    return this.api.request<Contact>(`/me/contacts/${enc(id)}`);
  }

  create(folderId: string, input: ContactInput): Promise<Contact> {
    return this.api.request<Contact>(`/me/contactFolders/${enc(folderId)}/contacts`, { method: 'POST', body: input });
  }

  update(id: string, patch: ContactInput): Promise<Contact> {
    return this.api.request<Contact>(`/me/contacts/${enc(id)}`, { method: 'PATCH', body: patch });
  }

  remove(id: string): Promise<void> {
    return this.api.request<void>(`/me/contacts/${enc(id)}`, { method: 'DELETE' });
  }

  /** People matching `text` (an empty text finds nobody). */
  async search(text: string, top = 10, groupsOnly = false): Promise<Person[]> {
    const q = text.trim().replace(/"/g, '').slice(0, MAX_SEARCH - 2);
    if (!q) return [];
    // Graph's people filter: the directory's groups alone (the "Mail sent to public groups" search folder).
    const filter = groupsOnly ? `&$filter=${enc("personType/class eq 'Group'")}` : '';
    const body = await this.api.request<{ value: Person[] }>(`/me/people?$search=${enc(`"${q}"`)}&$top=${top}${filter}`);
    return body.value ?? [];
  }
}

/** The first e-mail address of a person. */
export function personAddress(p: Person): string {
  return p.scoredEmailAddresses[0]?.address ?? '';
}

/** A plausible e-mail address (the server checks it for real). */
export function looksLikeAddress(s: string): boolean {
  return /^[^\s@<>"]+@[^\s@<>"]+\.[^\s@<>"]+$/.test(s.trim());
}
