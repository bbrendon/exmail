// The logic of the Scheduling assistant: free/busy bars of one day per attendee (from getSchedule's scheduleItems,
// else its availabilityView), each person's working periods of the day (from getSchedule's workSegments), and the
// suggested meeting times of the server's findMeetingTimes as dates.

import { addDays, parseLocal, startOfDay } from './dates';
import type { MeetingTimeSuggestion, ScheduleInformation, ShowAs } from './types';

export interface Bar {
  /** Minutes after the day's midnight, [from, to). */
  from: number;
  to: number;
  status: ShowAs;
  subject?: string;
}

/** The availabilityView digits (Graph): 0 free, 1 tentative, 2 busy, 3 away, 4 working elsewhere. */
const DIGIT_STATUS: Record<string, ShowAs> = { '1': 'tentative', '2': 'busy', '3': 'oof', '4': 'workingElsewhere' };

/** The busy bars of one person on `day` (free time is not drawn). */
export function barsOf(info: ScheduleInformation | undefined, day: Date, interval: number): Bar[] {
  if (!info || info.error) return [];
  const d0 = startOfDay(day).getTime();
  const d1 = addDays(startOfDay(day), 1).getTime();
  if (info.scheduleItems) {
    return info.scheduleItems.flatMap((it) => {
      const s = parseLocal(it.start.dateTime);
      const e = parseLocal(it.end.dateTime);
      if (!s || !e || it.status === 'free' || e.getTime() <= d0 || s.getTime() >= d1) return [];
      const from = Math.max(0, Math.round((s.getTime() - d0) / 60_000));
      const to = Math.min(24 * 60, Math.round((e.getTime() - d0) / 60_000));
      return to > from ? [{ from, to, status: it.status, ...(it.subject ? { subject: it.subject } : {}) }] : [];
    });
  }
  // Only the view: runs of the same digit.
  const out: Bar[] = [];
  const view = info.availabilityView ?? '';
  for (let i = 0; i < view.length; i++) {
    const status = DIGIT_STATUS[view[i]];
    if (!status) continue;
    const last = out[out.length - 1];
    if (last && last.status === status && last.to === i * interval) last.to = (i + 1) * interval;
    else out.push({ from: i * interval, to: (i + 1) * interval, status });
  }
  return out;
}

/**
 * The working periods of one person on `day` as minutes after midnight, from the server's workSegments (their working
 * hours in the shown zone, DST included). `null` when the server gave none (not loaded, no access): the caller falls back
 * to the user's own working hours.
 */
export function workPeriods(info: ScheduleInformation | undefined, day: Date): Bar[] | null {
  if (!info || info.error || !info.workSegments) return null;
  const d0 = startOfDay(day).getTime();
  const d1 = addDays(startOfDay(day), 1).getTime();
  const out: Bar[] = [];
  for (const seg of info.workSegments) {
    const s = parseLocal(seg.start.dateTime);
    const e = parseLocal(seg.end.dateTime);
    if (!s || !e || e.getTime() <= d0 || s.getTime() >= d1) continue;
    const from = Math.max(0, Math.round((s.getTime() - d0) / 60_000));
    const to = Math.min(24 * 60, Math.round((e.getTime() - d0) / 60_000));
    if (to > from) out.push({ from, to, status: 'free' });
  }
  return out;
}

/** The time ranges of `day` outside `work` (a sorted, non-overlapping list of periods), as minutes. */
export function offHours(work: { from: number; to: number }[]): { from: number; to: number }[] {
  const out: { from: number; to: number }[] = [];
  let at = 0;
  for (const w of [...work].sort((a, b) => a.from - b.from)) {
    if (w.from > at) out.push({ from: at, to: w.from });
    at = Math.max(at, w.to);
  }
  if (at < 24 * 60) out.push({ from: at, to: 24 * 60 });
  return out;
}

export interface SuggestedTime {
  start: Date;
  end: Date;
  /** 0 to 100. */
  confidence: number;
  /** Everybody the server knows is free (confidence 100). */
  everyoneFree: boolean;
}

/** The server's suggestions as local dates, in the server's order (best first). */
export function suggestedTimes(list: MeetingTimeSuggestion[] | undefined): SuggestedTime[] {
  return (list ?? []).flatMap((m) => {
    const start = parseLocal(m.meetingTimeSlot.start.dateTime);
    const end = parseLocal(m.meetingTimeSlot.end.dateTime);
    return start && end && end > start ? [{ start, end, confidence: m.confidence, everyoneFree: m.confidence >= 100 }] : [];
  });
}

/**
 * The bars without the event being edited: everybody's copy of it lies at its original time (minutes of the day),
 * and must not count as a conflict with itself.
 */
export function withoutSelf(bars: Bar[], self: { from: number; to: number } | null): Bar[] {
  return self ? bars.filter((b) => !(b.from === self.from && b.to === self.to)) : bars;
}
