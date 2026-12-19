// The contact list calls of /mail/api/v1 (crates/ex-webmail/src/contactlists.rs): private distribution lists.

import type { ApiClient } from '../../api/client';
import type { Contact } from '../api';

export interface ContactListMember {
  id: string;
  name: string;
  address: string;
  kind: 'contact' | 'mailbox' | 'oneOff';
  contactId?: string;
}

export interface ContactList {
  id: string;
  changeKey: string;
  parentFolderId: string;
  displayName: string;
  memberCount: number;
  description?: string;
  /** Only on a single list. */
  members?: ContactListMember[];
}

/** What POST and PATCH take for a member: a contact of the mailbox, or a name and address (GAL entry or one-off). */
export type MemberInput = { contactId: string; emailIndex?: number } | { name?: string; address: string };

const enc = encodeURIComponent;

export class ContactListsApi {
  constructor(private readonly api: ApiClient) {}

  lists(): Promise<ContactList[]> {
    return this.api.collection<ContactList>('/me/contactLists');
  }

  get(id: string): Promise<ContactList> {
    return this.api.request<ContactList>(`/me/contactLists/${enc(id)}`);
  }

  create(displayName: string, members: MemberInput[], description = ''): Promise<ContactList> {
    return this.api.request<ContactList>('/me/contactLists', { method: 'POST', body: { displayName, members, description } });
  }

  update(id: string, patch: { displayName?: string; members?: MemberInput[]; description?: string }): Promise<ContactList> {
    return this.api.request<ContactList>(`/me/contactLists/${enc(id)}`, { method: 'PATCH', body: patch });
  }

  remove(id: string): Promise<void> {
    return this.api.request<void>(`/me/contactLists/${enc(id)}`, { method: 'DELETE' });
  }

  removeMember(id: string, memberId: string): Promise<void> {
    return this.api.request<void>(`/me/contactLists/${enc(id)}/members/${enc(memberId)}`, { method: 'DELETE' });
  }
}

/** The member inputs for a chosen set of addresses: an address of a contact keeps the contact. */
export function toMemberInputs(chosen: { name: string; address: string }[], contacts: Contact[]): MemberInput[] {
  return chosen.map((c) => {
    const lower = c.address.toLowerCase();
    for (const k of contacts) {
      const i = k.emailAddresses.findIndex((e) => e.address.toLowerCase() === lower);
      if (i >= 0 && i < 3) return { contactId: k.id, emailIndex: i };
    }
    return { name: c.name && c.name !== c.address ? c.name : '', address: c.address };
  });
}

/** 365's row text of a list: "Contact list • N email addresses". */
// 365: owamail locale SNj6Td, qz63Ac.
export function listSummary(n: number): string {
  return n === 1 ? 'Contact list \u2022 1 email address' : `Contact list \u2022 ${n} email addresses`;
}

/** The recipients of a message to the list: its members, once each. */
export function listRecipients(l: ContactList): { emailAddress: { name: string; address: string } }[] {
  const seen = new Set<string>();
  const out: { emailAddress: { name: string; address: string } }[] = [];
  for (const m of l.members ?? []) {
    const k = m.address.toLowerCase();
    if (seen.has(k)) continue;
    seen.add(k);
    out.push({ emailAddress: { name: m.name && m.name !== m.address ? m.name : '', address: m.address } });
  }
  return out;
}
