// The Scheduling assistant tab of the event form: a row per attendee (you first) across the hours of the day, with
// their free/busy from getSchedule (busy solid, tentative striped, away purple, working elsewhere dotted), the
// meeting time as a highlighted band that can be dragged (15-minute steps) or widened at its right edge, the day
// switcher, each person's non-working hours shaded from their own working hours (getSchedule's workSegments), and
// the server's suggested times (findMeetingTimes).

import { Avatar, Button, Text, Tooltip, makeStyles, mergeClasses, tokens } from '@fluentui/react-components';
import { ChevronLeft20Regular, ChevronRight20Regular } from '@fluentui/react-icons';
import { useLayoutEffect, useRef, useState, type PointerEvent as RPointerEvent } from 'react';
import type { EmailAddress } from '../api/types';
import { WORK_DAYS, WORK_END_MIN, WORK_START_MIN, addDays, atMinutes, formatLongDate, formatShortDate, formatTime, hourLabel, minutesOfDay, sameDay, startOfDay } from './dates';
import { barsOf, offHours, workPeriods, withoutSelf, type Bar, type SuggestedTime } from './scheduling';
import type { ScheduleInformation, ShowAs } from './types';

/** Width of one hour on the timeline. */
const HOUR_W = 64;
const ROW_H = 36;
const STEP = 15;

const useStyles = makeStyles({
  root: { display: 'flex', flexDirection: 'column', gap: tokens.spacingVerticalS, minHeight: 0, flex: 1 },
  bar: { display: 'flex', alignItems: 'center', gap: tokens.spacingHorizontalS, flexWrap: 'wrap' },
  date: { fontWeight: tokens.fontWeightSemibold, minWidth: '220px' },
  grid: { display: 'flex', border: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}`, borderRadius: tokens.borderRadiusMedium, minHeight: 0, overflow: 'hidden' },
  names: { width: '180px', flexShrink: 0, borderRight: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}` },
  nameHead: { height: '28px', borderBottom: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}` },
  name: { height: `${ROW_H}px`, display: 'flex', alignItems: 'center', gap: tokens.spacingHorizontalS, padding: '0 8px', overflow: 'hidden', whiteSpace: 'nowrap' },
  nameText: { overflow: 'hidden', textOverflow: 'ellipsis', fontSize: tokens.fontSizeBase200 },
  scroll: { flex: 1, overflowX: 'auto', overflowY: 'hidden', position: 'relative' },
  timeline: { position: 'relative', width: `${24 * HOUR_W}px` },
  hours: { height: '28px', position: 'relative', borderBottom: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}` },
  hour: { position: 'absolute', top: '6px', fontSize: tokens.fontSizeBase100, color: tokens.colorNeutralForeground3, paddingLeft: '4px' },
  row: {
    height: `${ROW_H}px`,
    position: 'relative',
    backgroundImage: `repeating-linear-gradient(to right, ${tokens.colorNeutralStroke2} 0 1px, transparent 1px ${HOUR_W / 2}px)`,
  },
  offHours: { position: 'absolute', top: 0, bottom: 0, backgroundColor: tokens.colorNeutralBackground3, pointerEvents: 'none' },
  fb: { position: 'absolute', top: '8px', height: `${ROW_H - 16}px`, borderRadius: '2px', boxSizing: 'border-box', overflow: 'hidden' },
  busy: { backgroundColor: tokens.colorBrandBackground },
  tentative: { backgroundImage: `repeating-linear-gradient(45deg, ${tokens.colorBrandBackground} 0 3px, transparent 3px 7px)`, border: `1px solid ${tokens.colorBrandBackground}` },
  oof: { backgroundColor: tokens.colorPalettePurpleBackground2, border: `1px solid ${tokens.colorPalettePurpleBorderActive}` },
  workingElsewhere: { backgroundImage: `radial-gradient(${tokens.colorPaletteGreenForeground1} 1px, transparent 1.5px)`, backgroundSize: '5px 5px', border: `1px dashed ${tokens.colorPaletteGreenForeground1}` },
  band: {
    position: 'absolute',
    top: 0,
    bottom: 0,
    boxSizing: 'border-box',
    border: `2px solid ${tokens.colorBrandStroke1}`,
    backgroundColor: `color-mix(in srgb, ${tokens.colorBrandBackground2} 55%, transparent)`,
    cursor: 'grab',
    touchAction: 'none',
    zIndex: 1,
    ':focus-visible': { outline: `2px solid ${tokens.colorStrokeFocus2}` },
  },
  conflict: { borderTopColor: tokens.colorPaletteRedBorder2, borderRightColor: tokens.colorPaletteRedBorder2, borderBottomColor: tokens.colorPaletteRedBorder2, borderLeftColor: tokens.colorPaletteRedBorder2 },
  handle: { position: 'absolute', top: 0, bottom: 0, right: '-4px', width: '8px', cursor: 'ew-resize' },
  legend: { display: 'flex', gap: tokens.spacingHorizontalL, alignItems: 'center', flexWrap: 'wrap', color: tokens.colorNeutralForeground3, fontSize: tokens.fontSizeBase200 },
  swatch: { display: 'inline-block', width: '14px', height: '10px', marginRight: '6px', verticalAlign: 'middle', borderRadius: '2px', boxSizing: 'border-box' },
  hint: { display: 'flex', alignItems: 'center', gap: tokens.spacingHorizontalS, flexWrap: 'wrap' },
  noAccess: { fontSize: tokens.fontSizeBase100, color: tokens.colorNeutralForeground3 },
});

const STATUS_TEXT: Partial<Record<ShowAs, string>> = { busy: 'Busy', tentative: 'Tentative', oof: 'Away', workingElsewhere: 'Working elsewhere' };

export interface SchedulingAssistantProps {
  people: EmailAddress[];
  selfAddress: string;
  schedule: ScheduleInformation[] | null;
  interval: number;
  start: Date;
  end: Date;
  allDay: boolean;
  /** The server's suggested times, best first (empty while loading or when there are none). */
  suggestions: SuggestedTime[];
  /** The saved times of the event being edited (null for a new one). */
  original: { start: Date; end: Date; allDay: boolean } | null;
  /** New times (the same length unless resized). */
  onChange: (start: Date, end: Date) => void;
}

export function SchedulingAssistant({ people, selfAddress, schedule, interval, start, end, allDay, suggestions, original, onChange }: SchedulingAssistantProps) {
  const styles = useStyles();
  const scrollRef = useRef<HTMLDivElement>(null);
  const [drag, setDrag] = useState<{ kind: 'move' | 'resize'; x: number; from: number; to: number } | null>(null);
  const day = startOfDay(start);
  const length = Math.max(STEP, Math.round((end.getTime() - start.getTime()) / 60_000));
  const from = allDay ? 0 : minutesOfDay(start);
  const to = allDay ? 24 * 60 : Math.min(24 * 60, from + length);

  useLayoutEffect(() => {
    if (scrollRef.current) scrollRef.current.scrollLeft = Math.max(0, ((Math.min(from, WORK_START_MIN) - 60) / 60) * HOUR_W);
    // Only when the day changes, not on every drag.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [day.getTime()]);

  const info = (address: string) => schedule?.find((s) => s.scheduleId.toLowerCase() === address.toLowerCase());
  // An edited event's own copies (at its saved time) are not conflicts.
  const own = original && sameDay(original.start, day) && !original.allDay ? { from: minutesOfDay(original.start), to: minutesOfDay(original.start) + Math.round((original.end.getTime() - original.start.getTime()) / 60_000) } : null;
  const bars: Bar[][] = people.map((p) => withoutSelf(barsOf(info(p.address), day, interval), own));
  const known = people.map((p, i) => ({ p, bars: bars[i], i: info(p.address) })).filter((x) => x.i && !x.i.error).map((x) => x.bars);
  const conflict = !allDay && known.some((b) => b.some((x) => x.from < to && x.to > from));
  // Each person's working periods of the day; until the server answered, the user's own working hours.
  const ownWork = WORK_DAYS.includes(day.getDay()) ? [{ from: WORK_START_MIN, to: WORK_END_MIN }] : [];
  const off: { from: number; to: number }[][] = people.map((p) => offHours(workPeriods(info(p.address), day) ?? ownWork));
  const shown = suggestions.slice(0, 3);

  const set = (a: number, b: number) => {
    const s = atMinutes(day, a);
    onChange(s, new Date(s.getFullYear(), s.getMonth(), s.getDate(), s.getHours(), s.getMinutes() + (b - a)));
  };

  const down = (p: RPointerEvent<HTMLElement>, kind: 'move' | 'resize') => {
    if (allDay || p.button !== 0) return;
    p.stopPropagation();
    p.currentTarget.setPointerCapture?.(p.pointerId);
    setDrag({ kind, x: p.clientX, from, to });
  };
  const move = (p: RPointerEvent<HTMLElement>) => {
    if (!drag) return;
    const dm = Math.round(((p.clientX - drag.x) / HOUR_W) * 60 / STEP) * STEP;
    if (drag.kind === 'move') {
      const len = drag.to - drag.from;
      const a = Math.max(0, Math.min(24 * 60 - len, drag.from + dm));
      if (a !== from) set(a, a + len);
    } else {
      const b = Math.max(drag.from + STEP, Math.min(24 * 60, drag.to + dm));
      if (b !== to) set(from, b);
    }
  };

  const statusClass = (s: ShowAs) => (s === 'busy' ? styles.busy : s === 'tentative' ? styles.tentative : s === 'oof' ? styles.oof : styles.workingElsewhere);

  return (
    <div className={styles.root}>
      <div className={styles.bar}>
        <Tooltip content="Previous day" relationship="label">
          <Button appearance="subtle" icon={<ChevronLeft20Regular />} onClick={() => onChange(addDays(start, -1), addDays(end, -1))} />
        </Tooltip>
        <Tooltip content="Next day" relationship="label">
          <Button appearance="subtle" icon={<ChevronRight20Regular />} onClick={() => onChange(addDays(start, 1), addDays(end, 1))} />
        </Tooltip>
        <Text className={styles.date} aria-live="polite">
          {formatLongDate(day)}
        </Text>
        <Text>{allDay ? 'All day' : `${formatTime(start)} - ${formatTime(end)}`}</Text>
      </div>
      <div className={styles.grid} role="grid" aria-label="Attendee availability">
        <div className={styles.names}>
          <div className={styles.nameHead} />
          {people.map((p) => {
            const i = info(p.address);
            return (
              <div key={p.address} className={styles.name} role="rowheader" title={p.address}>
                <Avatar name={p.name || p.address} size={24} />
                <span className={styles.nameText}>
                  {p.address.toLowerCase() === selfAddress.toLowerCase() ? `${p.name || p.address} (you)` : p.name || p.address}
                  {i?.error && <span className={styles.noAccess}> (no free/busy information)</span>}
                </span>
              </div>
            );
          })}
        </div>
        <div className={styles.scroll} ref={scrollRef}>
          <div className={styles.timeline} onPointerMove={move} onPointerUp={() => setDrag(null)} onPointerCancel={() => setDrag(null)}>
            <div className={styles.hours} aria-hidden>
              {Array.from({ length: 24 }, (_, h) => (
                <span key={h} className={styles.hour} style={{ left: `${h * HOUR_W}px` }}>
                  {hourLabel(h)}
                </span>
              ))}
            </div>
            {people.map((p, pi) => (
              <div key={p.address} className={styles.row} role="row" aria-label={p.name || p.address}>
                {off[pi].map((o) => (
                  <span key={o.from} className={styles.offHours} data-off="" style={{ left: `${(o.from / 60) * HOUR_W}px`, width: `${((o.to - o.from) / 60) * HOUR_W}px` }} />
                ))}
                {bars[pi].map((b, bi) => (
                  <span
                    key={bi}
                    className={mergeClasses(styles.fb, statusClass(b.status))}
                    style={{ left: `${(b.from / 60) * HOUR_W}px`, width: `${((b.to - b.from) / 60) * HOUR_W}px` }}
                    title={`${STATUS_TEXT[b.status] ?? b.status}${b.subject ? `: ${b.subject}` : ''}`}
                    data-status={b.status}
                  />
                ))}
              </div>
            ))}
            <div
              className={mergeClasses(styles.band, conflict && styles.conflict)}
              style={{ left: `${(from / 60) * HOUR_W}px`, width: `${((to - from) / 60) * HOUR_W}px`, top: '28px', cursor: allDay ? 'default' : drag ? 'grabbing' : 'grab' }}
              role="slider"
              tabIndex={0}
              aria-label="Meeting time"
              aria-valuemin={0}
              aria-valuemax={24 * 60 - length}
              aria-valuenow={from}
              aria-valuetext={allDay ? 'All day' : `${formatTime(start)} to ${formatTime(end)}${conflict ? ', conflicts with an attendee' : ''}`}
              onPointerDown={(p) => down(p, 'move')}
              onKeyDown={(k) => {
                if (allDay) return;
                const d = k.key === 'ArrowLeft' ? -STEP : k.key === 'ArrowRight' ? STEP : 0;
                if (!d) return;
                k.preventDefault();
                const a = Math.max(0, Math.min(24 * 60 - (to - from), from + d));
                set(a, a + (to - from));
              }}
            >
              {!allDay && <span className={styles.handle} onPointerDown={(p) => down(p, 'resize')} aria-hidden />}
            </div>
          </div>
        </div>
      </div>
      <div className={styles.hint} aria-live="polite">
        {allDay ? null : shown.length ? (
          <>
            <Text size={200}>{conflict ? 'This time conflicts with an attendee. Suggested times:' : 'Suggested times:'}</Text>
            {shown.map((m) => {
              const label = `${sameDay(m.start, day) ? '' : `${formatShortDate(m.start)} `}${formatTime(m.start)}`;
              return (
                <Button
                  key={m.start.getTime()}
                  size="small"
                  onClick={() => onChange(m.start, m.end)}
                  aria-label={`Use suggested time ${label}`}
                  title={m.everyoneFree ? 'Everybody is free' : `${m.confidence}% of the time is free for everybody`}
                >
                  {label}
                </Button>
              );
            })}
          </>
        ) : null}
      </div>
      <div className={styles.legend}>
        {(['busy', 'tentative', 'oof', 'workingElsewhere'] as ShowAs[]).map((s) => (
          <span key={s}>
            <span className={mergeClasses(styles.swatch, statusClass(s))} />
            {STATUS_TEXT[s]}
          </span>
        ))}
      </div>
    </div>
  );
}
