// Recipient text as Outlook on the web takes it in a To / Cc / Bcc well: addresses separated by ";" or "," (or line
// breaks, when pasted), each either a bare address or `Display Name <address>` (the name may be quoted). Pure: no
// React, no DOM (unit-tested in recipients.test.ts).

import type { EmailAddress, Recipient } from '../../api/types';

/** A plausible e-mail address (the server checks it for real). */
export function isAddress(s: string): boolean {
  return /^[^\s@<>"(),;:]+@[^\s@<>"(),;:]+\.[^\s@<>"(),;:]+$/.test(s);
}

/**
 * Splits recipient text at ";", line breaks and (with `commas`, Settings > Mail > Compose > Recipient separators, 365 `EHGJpc`) ","
 * that are not inside quotes or angle brackets.
 */
export function splitRecipients(text: string, commas = true): string[] {
  const parts: string[] = [];
  let cur = '';
  let quoted = false;
  let angle = false;
  for (const c of text) {
    if (c === '"' && !angle) quoted = !quoted;
    else if (c === '<' && !quoted) angle = true;
    else if (c === '>' && !quoted) angle = false;
    if (!quoted && !angle && (c === ';' || (commas && c === ',') || c === '\n' || c === '\r')) {
      if (cur.trim()) parts.push(cur.trim());
      cur = '';
      continue;
    }
    cur += c;
  }
  if (cur.trim()) parts.push(cur.trim());
  return parts;
}

/** One entry: `a@b.c`, `<a@b.c>`, `Name <a@b.c>` or `"Last, First" <a@b.c>`; null when it holds no address. */
export function parseRecipient(entry: string): EmailAddress | null {
  const s = entry.trim();
  const m = /^(.*?)<\s*([^<>\s]+)\s*>\s*$/.exec(s);
  if (m) {
    const address = m[2];
    if (!isAddress(address)) return null;
    const name = m[1].trim().replace(/^"(.*)"$/, '$1').replace(/\\"/g, '"').trim();
    return { name: name || address, address };
  }
  const bare = s.replace(/^mailto:/i, '');
  return isAddress(bare) ? { name: bare, address: bare } : null;
}

/** Recipient text into addresses (in order, without repeats) and the entries that are not addresses. */
export function parseRecipients(text: string, commas = true): { valid: EmailAddress[]; invalid: string[] } {
  const valid: EmailAddress[] = [];
  const invalid: string[] = [];
  for (const entry of splitRecipients(text, commas)) {
    const r = parseRecipient(entry);
    if (!r) invalid.push(entry);
    else if (!valid.some((v) => sameAddress(v.address, r.address))) valid.push(r);
  }
  return { valid, invalid };
}

export function sameAddress(a: string, b: string): boolean {
  return a.toLowerCase() === b.toLowerCase();
}

/** `list` plus `more`, without addresses it already has. */
export function addRecipients(list: readonly EmailAddress[], more: readonly EmailAddress[]): EmailAddress[] {
  const out = [...list];
  for (const r of more) if (!out.some((o) => sameAddress(o.address, r.address))) out.push(r);
  return out;
}

/** The pill's text: the display name, else the address. */
export function pillLabel(r: EmailAddress): string {
  return r.name && r.name !== r.address ? r.name : r.address;
}

export function toRecipients(list: readonly EmailAddress[]): Recipient[] {
  return list.map((r) => ({ emailAddress: { name: r.name && r.name !== r.address ? r.name : '', address: r.address } }));
}

export function fromRecipients(list: readonly Recipient[] | undefined): EmailAddress[] {
  return (list ?? []).map((r) => ({ name: r.emailAddress.name || r.emailAddress.address, address: r.emailAddress.address }));
}
