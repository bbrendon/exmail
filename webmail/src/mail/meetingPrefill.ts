// "Reply with meeting" (365 Home > Meeting; string "Reply with meeting"): the mail view leaves the subject and the people
// of the message here and opens the calendar, whose new event form takes it once (calendar/CalendarView.tsx).

import type { EmailAddress, Message, MessageSummary } from '../api/types';

export const MEETING_PREFILL_KEY = 'exmail.webmail.meetingPrefill';

export interface MeetingPrefill {
  subject: string;
  attendees: EmailAddress[];
}

/** The meeting of a message: its subject and its sender and recipients (not the user), each once. */
export function meetingOf(m: MessageSummary | Message, self?: string): MeetingPrefill {
  const all = [m.from, ...m.toRecipients, ...('ccRecipients' in m ? m.ccRecipients : [])].flatMap((r) => (r ? [r.emailAddress] : []));
  const seen = new Set<string>(self ? [self.toLowerCase()] : []);
  const attendees = all.filter((a) => {
    const k = a.address.toLowerCase();
    if (!k || seen.has(k)) return false;
    seen.add(k);
    return true;
  });
  return { subject: m.subject, attendees: attendees.slice(0, 50) };
}

export function leaveMeetingPrefill(p: MeetingPrefill, storage: Pick<Storage, 'setItem'> | undefined = globalThis.sessionStorage): void {
  try {
    storage?.setItem(MEETING_PREFILL_KEY, JSON.stringify(p));
  } catch {
    // Storage blocked: the form opens empty.
  }
}

/** The prefill left by the mail view, once. */
export function takeMeetingPrefill(storage: Pick<Storage, 'getItem' | 'removeItem'> | undefined = globalThis.sessionStorage): MeetingPrefill | null {
  try {
    const raw = storage?.getItem(MEETING_PREFILL_KEY);
    if (!raw) return null;
    storage?.removeItem(MEETING_PREFILL_KEY);
    const o = JSON.parse(raw) as Partial<MeetingPrefill>;
    if (typeof o.subject !== 'string' || !Array.isArray(o.attendees)) return null;
    const attendees = o.attendees.filter((a): a is EmailAddress => !!a && typeof a.address === 'string').slice(0, 50);
    return { subject: o.subject.slice(0, 255), attendees };
  } catch {
    return null;
  }
}
