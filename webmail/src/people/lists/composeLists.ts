// Contact lists in the compose recipient picker (small additive hook for mail/compose/RecipientWell.tsx).
//
// 365 keeps a private distribution list as one "PrivateDL" recipient and the server expands it when the message is sent
// (owamail bundles: MailboxType "PrivateDL"). exmail expands a list into its members when it is chosen: the same
// recipients receive the message, and the sender sees them before sending. Open: keeping the list as one pill.

import type { ApiClient } from '../../api/client';
import type { EmailAddress } from '../../api/types';
import type { Person } from '../api';
import { ContactListsApi, type ContactList } from './api';

export const LIST_SUBCLASS = 'PersonalDistributionList';
const LIST_PREFIX = 'list:';
const MAX_SUGGESTED = 5;

/** A list as a suggestion row (a Person without an address; its id says which list). */
export function listAsPerson(l: ContactList): Person {
  return { id: LIST_PREFIX + l.id, displayName: l.displayName, scoredEmailAddresses: [], personType: { class: 'Group', subclass: LIST_SUBCLASS } };
}

export function isListPerson(p: Person): boolean {
  return p.personType.subclass === LIST_SUBCLASS && p.id.startsWith(LIST_PREFIX);
}

/** The lists whose name contains every word of `text` (the lists are read once per call; there are few). */
export async function searchLists(client: ApiClient, text: string): Promise<Person[]> {
  const words = text.toLowerCase().split(/\s+/).filter(Boolean);
  if (!words.length) return [];
  try {
    const lists = await new ContactListsApi(client).lists();
    return lists.filter((l) => l.memberCount > 0 && words.every((w) => l.displayName.toLowerCase().includes(w))).slice(0, MAX_SUGGESTED).map(listAsPerson);
  } catch {
    return [];
  }
}

/** The members of the list a suggestion stands for. */
export async function expandList(client: ApiClient, p: Person): Promise<EmailAddress[]> {
  try {
    const l = await new ContactListsApi(client).get(p.id.slice(LIST_PREFIX.length));
    return (l.members ?? []).map((m) => ({ name: m.name || m.address, address: m.address }));
  } catch {
    return [];
  }
}
