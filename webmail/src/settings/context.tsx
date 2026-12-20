// The Settings dialog's place in the shell: opening it (title bar gear) and the settings other views read while they
// render, the calendar's first day of the week, work days, working hours and time scale (applied to calendar/dates.ts).

import { createContext, useCallback, useContext, useEffect, useMemo, useState, type ReactNode } from 'react';
import { useApi } from '../api/context';
import { setCalendarPrefs, setTimeScaleOverride, timeScaleOverride } from '../calendar/dates';
import { DAY_NAMES, SettingsApi, type CalendarSettings, type WorkingHours } from './api';

export interface SettingsContextValue {
  /** Opens the dialog, at a page (`mail/rules`, ...) or the first one. */
  open: (page?: string) => void;
  /** Changes with every change of the calendar settings. */
  calendarVersion: number;
  /** Reads the calendar settings again (after the dialog saved them). */
  reloadCalendar: () => void;
  /** Sets the calendar's time scale (minutes per slot): 15 and 30 are saved as Exchange's `HourIncrement`, the others kept in the browser. */
  setTimeScale: (minutes: number) => Promise<void>;
}

export const SettingsContext = createContext<SettingsContextValue | null>(null);

export function useSettings(): SettingsContextValue | null {
  return useContext(SettingsContext);
}

export function useCalendarPrefsVersion(): number {
  return useContext(SettingsContext)?.calendarVersion ?? 0;
}

/** `HH:MM:SS...` as minutes after midnight, or `fallback`. */
export function clockMinutes(t: string | undefined, fallback: number): number {
  const m = /^(\d{1,2}):(\d{2})/.exec(t ?? '');
  if (!m) return fallback;
  const n = Number(m[1]) * 60 + Number(m[2]);
  return n >= 0 && n <= 24 * 60 ? n : fallback;
}

export function calendarPrefsOf(hours: WorkingHours | undefined, view: CalendarSettings | undefined) {
  const days = (hours?.daysOfWeek ?? []).map((d) => DAY_NAMES.indexOf(d)).filter((d) => d >= 0).sort((a, b) => a - b);
  const start = clockMinutes(hours?.startTime, 8 * 60);
  const end = clockMinutes(hours?.endTime, 17 * 60);
  return {
    weekStart: Math.max(0, DAY_NAMES.indexOf(view?.firstDayOfWeek ?? 'sunday')),
    workDays: days.length ? days : [1, 2, 3, 4, 5],
    workStartMin: start < end ? start : 8 * 60,
    workEndMin: start < end ? end : 17 * 60,
    timeScale: timeScaleOverride() ?? (view?.timeScale === 15 ? 15 : 30),
    defaultReminderMinutes: view?.defaultReminderMinutes ?? 15,
    defaultMeetingMinutes: view?.defaultMeetingDuration ?? 30,
    showWeekNumbers: view?.showWeekNumbers === true,
  };
}

export function SettingsProvider({ open, children }: { open: (page?: string) => void; children: ReactNode }) {
  const client = useApi();
  const [calendarVersion, setVersion] = useState(0);
  const [reload, setReload] = useState(0);
  useEffect(() => {
    let live = true;
    const api = new SettingsApi(client);
    Promise.all([api.mailboxSettings().catch(() => undefined), api.page('calendar').catch(() => undefined)]).then(([s, view]) => {
      if (!live || (!s && !view)) return;
      setCalendarPrefs(calendarPrefsOf(s?.workingHours, view));
      setVersion((v) => v + 1);
    });
    return () => {
      live = false;
    };
  }, [client, reload]);
  const reloadCalendar = useCallback(() => setReload((r) => r + 1), []);
  const setTimeScale = useCallback(
    async (minutes: number) => {
      if (minutes === 15 || minutes === 30) {
        setTimeScaleOverride(null);
        await new SettingsApi(client).updatePage('calendar', { timeScale: minutes }).catch(() => undefined);
      } else setTimeScaleOverride(minutes);
      setReload((r) => r + 1);
    },
    [client],
  );
  const value = useMemo(() => ({ open, calendarVersion, reloadCalendar, setTimeScale }), [open, calendarVersion, reloadCalendar, setTimeScale]);
  return <SettingsContext.Provider value={value}>{children}</SettingsContext.Provider>;
}
