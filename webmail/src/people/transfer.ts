// Import and export of contacts (365's "Import contacts" / "Export contacts" / "Share as vCard"): vCard 3.0 files and
// CSV with Outlook's column names (Google's "Given Name" family is read too). Parsed in the browser into ContactInput;
// the files are client input, so the size and the count are bounded.

import type { Contact, ContactInput } from './api';

/** Largest import file and most contacts taken from one. */
export const MAX_IMPORT_BYTES = 5 << 20;
export const MAX_IMPORT_CONTACTS = 2000;

// ---------------------------------------------------------------------------------------------- vCard

function esc(s: string): string {
  return s.replace(/\\/g, '\\\\').replace(/\r?\n/g, '\\n').replace(/,/g, '\\,').replace(/;/g, '\\;');
}

function unesc(s: string): string {
  return s.replace(/\\([nN,;\\])/g, (_, c: string) => (c === 'n' || c === 'N' ? '\n' : c));
}

/** A vCard 3.0 for one contact. */
export function contactToVCard(c: Contact): string {
  const l = ['BEGIN:VCARD', 'VERSION:3.0'];
  l.push(`N:${[c.surname, c.givenName, c.middleName, '', ''].map(esc).join(';')}`);
  l.push(`FN:${esc(c.displayName || [c.givenName, c.surname].filter(Boolean).join(' '))}`);
  if (c.nickName) l.push(`NICKNAME:${esc(c.nickName)}`);
  if (c.companyName || c.department) l.push(`ORG:${esc(c.companyName)};${esc(c.department)}`);
  if (c.jobTitle) l.push(`TITLE:${esc(c.jobTitle)}`);
  for (const e of c.emailAddresses) l.push(`EMAIL;TYPE=INTERNET:${esc(e.address)}`);
  for (const p of c.businessPhones) l.push(`TEL;TYPE=WORK,VOICE:${esc(p)}`);
  for (const p of c.homePhones) l.push(`TEL;TYPE=HOME,VOICE:${esc(p)}`);
  if (c.mobilePhone) l.push(`TEL;TYPE=CELL,VOICE:${esc(c.mobilePhone)}`);
  for (const [type, a] of [['WORK', c.businessAddress], ['HOME', c.homeAddress], ['OTHER', c.otherAddress]] as const) {
    if (a && (a.street || a.city || a.state || a.postalCode || a.countryOrRegion)) {
      l.push(`ADR;TYPE=${type}:;;${[a.street, a.city, a.state, a.postalCode, a.countryOrRegion].map(esc).join(';')}`);
    }
  }
  if (c.businessHomePage) l.push(`URL:${esc(c.businessHomePage)}`);
  if (c.birthday) l.push(`BDAY:${c.birthday.slice(0, 10)}`);
  if (c.categories.length) l.push(`CATEGORIES:${c.categories.map(esc).join(',')}`);
  if (c.personalNotes) l.push(`NOTE:${esc(c.personalNotes)}`);
  l.push('END:VCARD');
  return l.join('\r\n') + '\r\n';
}

export function contactsToVCard(list: readonly Contact[]): string {
  return list.map(contactToVCard).join('');
}

function splitUnescaped(s: string, sep: string): string[] {
  const out: string[] = [];
  let cur = '';
  for (let i = 0; i < s.length; i++) {
    if (s[i] === '\\' && i + 1 < s.length) {
      cur += s[i] + s[i + 1];
      i++;
    } else if (s[i] === sep) {
      out.push(cur);
      cur = '';
    } else cur += s[i];
  }
  out.push(cur);
  return out;
}

/** The contacts of a vCard file (2.1/3.0/4.0 text), at most MAX_IMPORT_CONTACTS; cards without any usable field are skipped. */
export function parseVCards(text: string): ContactInput[] {
  const lines: string[] = [];
  for (const raw of text.split(/\r\n|\n|\r/)) {
    if (/^[ \t]/.test(raw) && lines.length) lines[lines.length - 1] += raw.slice(1);
    else lines.push(raw);
  }
  const out: ContactInput[] = [];
  let cur: ContactInput | null = null;
  let emails: string[] = [];
  let business: string[] = [];
  let home: string[] = [];
  for (const line of lines) {
    const upper = line.trim().toUpperCase();
    if (upper === 'BEGIN:VCARD') {
      cur = {};
      emails = [];
      business = [];
      home = [];
      continue;
    }
    if (upper === 'END:VCARD') {
      if (cur) {
        if (emails.length) cur.emailAddresses = emails.slice(0, 3).map((address) => ({ address }));
        if (business.length) cur.businessPhones = business.slice(0, 2);
        if (home.length) cur.homePhones = home.slice(0, 2);
        if (Object.values(cur).some((v) => (Array.isArray(v) ? v.length : !!v))) out.push(cur);
      }
      cur = null;
      if (out.length >= MAX_IMPORT_CONTACTS) break;
      continue;
    }
    if (!cur) continue;
    const colon = line.indexOf(':');
    if (colon < 1) continue;
    const head = line.slice(0, colon).split(';');
    const name = head[0].toUpperCase().replace(/^[^.]*\./, '');
    const types = head.slice(1).join(';').toUpperCase();
    const value = line.slice(colon + 1);
    const parts = splitUnescaped(value, ';').map(unesc);
    switch (name) {
      case 'N':
        cur.surname = parts[0] ?? '';
        cur.givenName = parts[1] ?? '';
        cur.middleName = parts[2] ?? '';
        break;
      case 'FN':
        cur.displayName = unesc(value);
        break;
      case 'NICKNAME':
        cur.nickName = unesc(value);
        break;
      case 'ORG':
        cur.companyName = parts[0] ?? '';
        if (parts[1]) cur.department = parts[1];
        break;
      case 'TITLE':
        cur.jobTitle = unesc(value);
        break;
      case 'EMAIL':
        if (unesc(value).trim()) emails.push(unesc(value).trim());
        break;
      case 'TEL': {
        const v = unesc(value).trim();
        if (!v) break;
        if (/CELL|MOBILE/.test(types)) cur.mobilePhone = v;
        else if (/HOME/.test(types)) home.push(v);
        else business.push(v);
        break;
      }
      case 'ADR': {
        const a = { street: parts[2] ?? '', city: parts[3] ?? '', state: parts[4] ?? '', postalCode: parts[5] ?? '', countryOrRegion: parts[6] ?? '' };
        if (Object.values(a).every((x) => !x)) break;
        if (/HOME/.test(types)) cur.homeAddress = a;
        else cur.businessAddress = a;
        break;
      }
      case 'URL':
        cur.businessHomePage = unesc(value);
        break;
      case 'BDAY': {
        const m = /^(\d{4})-?(\d{2})-?(\d{2})/.exec(value.trim());
        if (m) cur.birthday = `${m[1]}-${m[2]}-${m[3]}`;
        break;
      }
      case 'CATEGORIES':
        cur.categories = splitUnescaped(value, ',').map(unesc).map((s) => s.trim()).filter(Boolean).slice(0, 50);
        break;
      case 'NOTE':
        cur.personalNotes = unesc(value);
        break;
    }
  }
  return out;
}

// ---------------------------------------------------------------------------------------------- CSV

/** Outlook's export columns and how a contact fills them. */
const COLUMNS: [string, (c: Contact) => string][] = [
  ['First Name', (c) => c.givenName],
  ['Middle Name', (c) => c.middleName],
  ['Last Name', (c) => c.surname],
  ['E-mail Address', (c) => c.emailAddresses[0]?.address ?? ''],
  ['E-mail 2 Address', (c) => c.emailAddresses[1]?.address ?? ''],
  ['E-mail 3 Address', (c) => c.emailAddresses[2]?.address ?? ''],
  ['Mobile Phone', (c) => c.mobilePhone ?? ''],
  ['Business Phone', (c) => c.businessPhones[0] ?? ''],
  ['Home Phone', (c) => c.homePhones[0] ?? ''],
  ['Company', (c) => c.companyName],
  ['Department', (c) => c.department],
  ['Job Title', (c) => c.jobTitle],
  ['Office Location', (c) => c.officeLocation],
  ['Business Street', (c) => c.businessAddress?.street ?? ''],
  ['Business City', (c) => c.businessAddress?.city ?? ''],
  ['Business State', (c) => c.businessAddress?.state ?? ''],
  ['Business Postal Code', (c) => c.businessAddress?.postalCode ?? ''],
  ['Business Country/Region', (c) => c.businessAddress?.countryOrRegion ?? ''],
  ['Home Street', (c) => c.homeAddress?.street ?? ''],
  ['Home City', (c) => c.homeAddress?.city ?? ''],
  ['Home State', (c) => c.homeAddress?.state ?? ''],
  ['Home Postal Code', (c) => c.homeAddress?.postalCode ?? ''],
  ['Home Country/Region', (c) => c.homeAddress?.countryOrRegion ?? ''],
  ['Web Page', (c) => c.businessHomePage],
  ['Birthday', (c) => c.birthday?.slice(0, 10) ?? ''],
  ['Categories', (c) => c.categories.join(';')],
  ['Notes', (c) => c.personalNotes],
];

function csvCell(s: string): string {
  // A leading = + - @ would run as a formula when the file is opened in a spreadsheet.
  const safe = /^[=+\-@]/.test(s) && !/^[+-]?[\d\s().-]+$/.test(s) ? `'${s}` : s;
  return /[",\r\n]/.test(safe) ? `"${safe.replace(/"/g, '""')}"` : safe;
}

export function contactsToCsv(list: readonly Contact[]): string {
  const rows = [COLUMNS.map(([h]) => h).join(',')];
  for (const c of list) rows.push(COLUMNS.map(([, f]) => csvCell(f(c))).join(','));
  return rows.join('\r\n') + '\r\n';
}

/** Rows of cells (RFC 4180); a BOM is dropped. Stops after `maxRows`. */
export function parseCsvRows(text: string, maxRows = MAX_IMPORT_CONTACTS + 1): string[][] {
  const rows: string[][] = [];
  let row: string[] = [];
  let cell = '';
  let quoted = false;
  const t = text.replace(/^\uFEFF/, '');
  for (let i = 0; i < t.length && rows.length < maxRows; i++) {
    const ch = t[i];
    if (quoted) {
      if (ch === '"' && t[i + 1] === '"') {
        cell += '"';
        i++;
      } else if (ch === '"') quoted = false;
      else cell += ch;
    } else if (ch === '"') quoted = true;
    else if (ch === ',') {
      row.push(cell);
      cell = '';
    } else if (ch === '\n' || ch === '\r') {
      if (ch === '\r' && t[i + 1] === '\n') i++;
      row.push(cell);
      cell = '';
      if (row.some((x) => x.trim())) rows.push(row);
      row = [];
    } else cell += ch;
  }
  if (rows.length < maxRows && (cell || row.length)) {
    row.push(cell);
    if (row.some((x) => x.trim())) rows.push(row);
  }
  return rows;
}

type Setter = (i: ContactInput, v: string) => void;

const IN: Record<string, Setter> = {
  'first name': (i, v) => (i.givenName = v),
  'given name': (i, v) => (i.givenName = v),
  'middle name': (i, v) => (i.middleName = v),
  'additional name': (i, v) => (i.middleName = v),
  'last name': (i, v) => (i.surname = v),
  'family name': (i, v) => (i.surname = v),
  name: (i, v) => (i.displayName = v),
  'display name': (i, v) => (i.displayName = v),
  nickname: (i, v) => (i.nickName = v),
  'e-mail address': (i, v) => addEmail(i, v),
  'e-mail 1 - value': (i, v) => addEmail(i, v),
  'e-mail 2 address': (i, v) => addEmail(i, v),
  'e-mail 2 - value': (i, v) => addEmail(i, v),
  'e-mail 3 address': (i, v) => addEmail(i, v),
  'mobile phone': (i, v) => (i.mobilePhone = v),
  'business phone': (i, v) => (i.businessPhones = [...(i.businessPhones ?? []), v].slice(0, 2)),
  'home phone': (i, v) => (i.homePhones = [...(i.homePhones ?? []), v].slice(0, 2)),
  company: (i, v) => (i.companyName = v),
  'organization name': (i, v) => (i.companyName = v),
  department: (i, v) => (i.department = v),
  'job title': (i, v) => (i.jobTitle = v),
  'organization title': (i, v) => (i.jobTitle = v),
  'office location': (i, v) => (i.officeLocation = v),
  'web page': (i, v) => (i.businessHomePage = v),
  birthday: (i, v) => {
    const m = /^(\d{4})-(\d{2})-(\d{2})/.exec(v);
    if (m) i.birthday = m[0];
  },
  categories: (i, v) => (i.categories = v.split(/[;,]/).map((s) => s.trim()).filter(Boolean).slice(0, 50)),
  notes: (i, v) => (i.personalNotes = v),
};
for (const [prefix, key] of [['business', 'businessAddress'], ['home', 'homeAddress']] as const) {
  for (const [col, field] of [['street', 'street'], ['city', 'city'], ['state', 'state'], ['postal code', 'postalCode'], ['country/region', 'countryOrRegion']] as const) {
    IN[`${prefix} ${col}`] = (i, v) => (i[key] = { ...(i[key] ?? {}), [field]: v });
  }
}

function addEmail(i: ContactInput, v: string): void {
  if (/^[^\s@<>"]+@[^\s@<>"]+$/.test(v)) i.emailAddresses = [...(i.emailAddresses ?? []), { address: v }].slice(0, 3);
}

/** The contacts of a CSV file with a header row; unknown columns are ignored. */
export function parseCsv(text: string): ContactInput[] {
  const rows = parseCsvRows(text);
  if (rows.length < 2) return [];
  const setters = rows[0].map((h) => IN[h.trim().toLowerCase()]);
  const out: ContactInput[] = [];
  for (const row of rows.slice(1, MAX_IMPORT_CONTACTS + 1)) {
    const i: ContactInput = {};
    row.forEach((cell, n) => {
      const v = cell.trim();
      if (v && setters[n]) setters[n](i, v);
    });
    if (Object.values(i).some((v) => (Array.isArray(v) ? v.length : !!v))) out.push(i);
  }
  return out;
}

/** The contacts of an import file, by its name's extension (or its content). */
export function parseImport(name: string, text: string): ContactInput[] {
  return /\.vcf$/i.test(name) || /^\s*BEGIN:VCARD/i.test(text) ? parseVCards(text) : parseCsv(text);
}

/** Starts a download of `text` in the browser. */
export function download(name: string, text: string, type: string): void {
  const url = URL.createObjectURL(new Blob([text], { type }));
  const a = document.createElement('a');
  a.href = url;
  a.download = name;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}
