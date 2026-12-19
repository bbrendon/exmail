// The time grid of the Day, Work week and Week views: a header row of days, the all-day row (all-day events and
// events of 24 hours or more, in lanes), then 24 hours of 48px with half-hour lines, working hours on the lighter
// background, overlapping events side by side (layout.ts) and the current-time line.
//
// Pointer: drag on empty time to pick a range for a new event (a double click: half an hour); drag an event to move it (to another day
// too) or its bottom edge to change its end, in 15-minute steps; a click without a drag opens the event's peek.

import { makeStyles, mergeClasses, tokens } from '@fluentui/react-components';
import { ArrowRepeatAll16Regular } from '@fluentui/react-icons';
import { useLayoutEffect, useRef, useState, type CSSProperties, type PointerEvent as RPointerEvent } from 'react';
import { TIME_SCALE, WEEKDAYS, WORK_DAYS, WORK_END_MIN, WORK_START_MIN, addDays, atMinutes, formatTime, hourLabel, minutesOfDay, sameDay, startOfDay } from './dates';
import { clipToDay, isAllDayLike, layoutDay, layoutLanes, pxToMinutes } from './layout';
import type { ShownEvent } from './types';

export const HOUR_PX = 48;
const STEP = 15;
const LANE_PX = 24;
/** Pointer travel that turns a press into a drag. */
const DRAG_PX = 4;

const useStyles = makeStyles({
  root: { flex: 1, display: 'flex', flexDirection: 'column', minHeight: 0, minWidth: 0 },
  header: { display: 'flex', flexShrink: 0, borderBottom: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}` },
  gutter: { width: '56px', flexShrink: 0 },
  dayHead: { flex: 1, minWidth: 0, padding: '6px 8px', display: 'flex', alignItems: 'baseline', gap: '6px', color: tokens.colorNeutralForeground2 },
  dayNum: { fontSize: tokens.fontSizeBase500, fontWeight: tokens.fontWeightSemibold, color: tokens.colorNeutralForeground1 },
  todayNum: { color: tokens.colorBrandForeground1 },
  allDay: { display: 'flex', flexShrink: 0, borderBottom: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}`, position: 'relative' },
  allDayCols: { flex: 1, position: 'relative', display: 'flex' },
  allDayCol: { flex: 1, borderLeft: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}` },
  scroll: { flex: 1, overflowY: 'auto', overflowX: 'hidden', position: 'relative' },
  body: { display: 'flex', position: 'relative', height: `${24 * HOUR_PX}px` },
  hours: { width: '56px', flexShrink: 0, position: 'relative' },
  hour: { position: 'absolute', right: '8px', fontSize: tokens.fontSizeBase100, color: tokens.colorNeutralForeground3, transform: 'translateY(-50%)' },
  col: {
    flex: 1,
    minWidth: 0,
    position: 'relative',
    borderLeft: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}`,
    backgroundImage: `repeating-linear-gradient(to bottom, ${tokens.colorNeutralStroke2} 0 1px, transparent 1px var(--wm-cal-slot, ${HOUR_PX / 2}px))`,
    backgroundColor: tokens.colorNeutralBackground2,
    touchAction: 'none',
  },
  // The same half-hour lines over the lighter fill (its top is on a whole hour, so the lines line up).
  work: {
    position: 'absolute',
    left: 0,
    right: 0,
    backgroundColor: tokens.colorNeutralBackground1,
    backgroundImage: `repeating-linear-gradient(to bottom, ${tokens.colorNeutralStroke2} 0 1px, transparent 1px var(--wm-cal-slot, ${HOUR_PX / 2}px))`,
    pointerEvents: 'none',
  },
  event: {
    position: 'absolute',
    boxSizing: 'border-box',
    overflow: 'hidden',
    padding: '2px 6px',
    borderRadius: tokens.borderRadiusMedium,
    borderLeftWidth: '4px',
    borderLeftStyle: 'solid',
    fontSize: tokens.fontSizeBase200,
    lineHeight: tokens.lineHeightBase200,
    color: tokens.colorNeutralForeground1,
    cursor: 'pointer',
    userSelect: 'none',
    touchAction: 'none',
    ':focus-visible': { outline: `2px solid ${tokens.colorStrokeFocus2}` },
  },
  tentative: { backgroundImage: `repeating-linear-gradient(45deg, transparent 0 4px, ${tokens.colorNeutralBackground1} 4px 6px)` },
  cancelled: { textDecoration: 'line-through' },
  subject: { fontWeight: tokens.fontWeightSemibold, whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis' },
  meta: { whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis' },
  resize: { position: 'absolute', left: 0, right: 0, bottom: 0, height: '6px', cursor: 'ns-resize' },
  pick: { position: 'absolute', left: '2px', right: '2px', backgroundColor: tokens.colorBrandBackground2, border: `1px solid ${tokens.colorBrandStroke1}`, borderRadius: tokens.borderRadiusMedium, pointerEvents: 'none' },
  now: { position: 'absolute', left: 0, right: 0, height: '2px', backgroundColor: tokens.colorPaletteRedBorder2, pointerEvents: 'none', zIndex: 2 },
  bar: {
    position: 'absolute',
    height: `${LANE_PX - 2}px`,
    boxSizing: 'border-box',
    padding: '0 6px',
    borderRadius: tokens.borderRadiusMedium,
    fontSize: tokens.fontSizeBase200,
    lineHeight: `${LANE_PX - 2}px`,
    whiteSpace: 'nowrap',
    overflow: 'hidden',
    textOverflow: 'ellipsis',
    cursor: 'pointer',
    color: tokens.colorNeutralForeground1,
    borderLeftWidth: '4px',
    borderLeftStyle: 'solid',
  },
});

export interface TimeGridProps {
  days: Date[];
  events: ShownEvent[];
  now: Date;
  onOpen: (e: ShownEvent, el: HTMLElement) => void;
  onCreate: (start: Date, end: Date, allDay: boolean) => void;
  onMove: (e: ShownEvent, start: Date, end: Date) => void;
}

type Drag =
  | { kind: 'pick'; day: number; from: number; to: number; x: number; y: number; moved: boolean }
  | { kind: 'move' | 'resize'; e: ShownEvent; x: number; y: number; dayShift: number; minShift: number; moved: boolean };

/** A light fill of the event colour (the block) on the grid. */
function tint(color: string): string {
  return `color-mix(in srgb, ${color} 30%, ${tokens.colorNeutralBackground1})`;
}

export function TimeGrid({ days, events, now, onOpen, onCreate, onMove }: TimeGridProps) {
  const styles = useStyles();
  const scrollRef = useRef<HTMLDivElement>(null);
  const colsRef = useRef<HTMLDivElement>(null);
  const [drag, setDrag] = useState<Drag | null>(null);
  const dragRef = useRef<Drag | null>(null);
  dragRef.current = drag;
  // The click that ends a drag must not open the peek.
  const justDragged = useRef(false);

  // Open at the start of the working day.
  useLayoutEffect(() => {
    if (scrollRef.current) scrollRef.current.scrollTop = (WORK_START_MIN / 60) * HOUR_PX - 8;
  }, []);

  const allDay = events.filter((e) => isAllDayLike(e.start, e.end, e.ev.isAllDay));
  const timed = events.filter((e) => !isAllDayLike(e.start, e.end, e.ev.isAllDay));
  const lanes = layoutLanes(
    allDay.map((e) => ({ id: e.ev.id + '|' + e.ev.calendarId, start: e.start, end: e.end, allDay: e.ev.isAllDay })),
    days,
  );
  const laneCount = lanes.reduce((m, l) => Math.max(m, l.lane + 1), 0);
  const byKey = new Map(allDay.map((e) => [e.ev.id + '|' + e.ev.calendarId, e]));

  const colWidth = () => (colsRef.current ? colsRef.current.getBoundingClientRect().width / days.length : 1);
  const minutesAt = (clientY: number, col: HTMLElement) => pxToMinutes(clientY - col.getBoundingClientRect().top, HOUR_PX, STEP);

  // A layout effect: attached before the browser can deliver the pointerup of a quick press.
  useLayoutEffect(() => {
    if (!drag) return;
    const move = (p: PointerEvent) => {
      const d = dragRef.current;
      if (!d) return;
      const moved = d.moved || Math.abs(p.clientX - d.x) > DRAG_PX || Math.abs(p.clientY - d.y) > DRAG_PX;
      if (d.kind === 'pick') {
        const col = colsRef.current?.children[d.day] as HTMLElement | undefined;
        if (!col) return;
        setDrag({ ...d, to: minutesAt(p.clientY, col), moved });
      } else {
        const dy = p.clientY - d.y;
        const minShift = Math.round(((dy / HOUR_PX) * 60) / STEP) * STEP;
        const dayShift = d.kind === 'move' ? Math.round((p.clientX - d.x) / colWidth()) : 0;
        setDrag({ ...d, minShift, dayShift, moved });
      }
    };
    const up = () => {
      const d = dragRef.current;
      setDrag(null);
      if (!d) return;
      if (d.kind === 'pick') {
        // A plain click (which may only dismiss a peek) creates nothing; a double click does (onDoubleClick).
        if (!d.moved) return;
        const a = Math.min(d.from, d.to);
        let b = Math.max(d.from, d.to);
        if (b - a < 30) b = a + 30;
        const day = days[d.day];
        onCreate(atMinutes(day, a), atMinutes(day, Math.min(b, 24 * 60)), false);
        return;
      }
      // A press without a drag is a click: the block's onClick opens the peek.
      if (!d.moved) return;
      justDragged.current = true;
      setTimeout(() => (justDragged.current = false), 0);
      const r = shifted(d);
      if (r.start.getTime() !== d.e.start.getTime() || r.end.getTime() !== d.e.end.getTime()) onMove(d.e, r.start, r.end);
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
    window.addEventListener('pointercancel', up);
    return () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
      window.removeEventListener('pointercancel', up);
    };
    // Only (re)attach when a drag starts or ends.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [drag === null]);

  const startPick = (p: RPointerEvent<HTMLDivElement>, day: number) => {
    if (p.button !== 0 || p.target !== p.currentTarget) return;
    const m = minutesAt(p.clientY, p.currentTarget);
    const from = Math.floor(m / TIME_SCALE) * TIME_SCALE;
    setDrag({ kind: 'pick', day, from, to: from + TIME_SCALE, x: p.clientX, y: p.clientY, moved: false });
  };

  const startEvent = (p: RPointerEvent<HTMLElement>, e: ShownEvent, kind: 'move' | 'resize') => {
    if (p.button !== 0) return;
    p.stopPropagation();
    setDrag({ kind, e, x: p.clientX, y: p.clientY, dayShift: 0, minShift: 0, moved: false });
  };

  const isToday = (d: Date) => sameDay(d, now);
  const nowTop = (minutesOfDay(now) / 60) * HOUR_PX;

  return (
    <div className={styles.root}>
      <div className={styles.header}>
        <div className={styles.gutter} />
        {days.map((d) => (
          <div key={d.toDateString()} className={styles.dayHead} aria-label={d.toDateString()}>
            <span className={mergeClasses(styles.dayNum, isToday(d) && styles.todayNum)}>{d.getDate()}</span>
            <span>{WEEKDAYS[d.getDay()]}</span>
          </div>
        ))}
      </div>
      <div className={styles.allDay} style={{ height: `${Math.max(1, laneCount) * LANE_PX + 4}px` }}>
        <div className={styles.gutter} />
        <div className={styles.allDayCols}>
          {days.map((d, i) => (
            <div
              key={d.toDateString()}
              className={styles.allDayCol}
              onDoubleClick={() => onCreate(startOfDay(days[i]), addDays(startOfDay(days[i]), 1), true)}
            />
          ))}
          {lanes.map((l) => {
            const e = byKey.get(l.id) as ShownEvent;
            return (
              <div
                key={l.id}
                role="button"
                tabIndex={0}
                data-event-key={l.id}
                className={mergeClasses(styles.bar, e.ev.isCancelled && styles.cancelled)}
                style={{
                  left: `calc(${(l.first / days.length) * 100}% + 2px)`,
                  width: `calc(${((l.last - l.first + 1) / days.length) * 100}% - 4px)`,
                  top: `${l.lane * LANE_PX + 2}px`,
                  backgroundColor: tint(e.color),
                  borderLeftColor: e.color,
                }}
                aria-label={`${e.ev.subject || '(No title)'}, all day`}
                onClick={(p) => onOpen(e, p.currentTarget)}
                onKeyDown={(k) => (k.key === 'Enter' || k.key === ' ') && onOpen(e, k.currentTarget)}
              >
                {e.ev.subject || '(No title)'}
              </div>
            );
          })}
        </div>
      </div>
      <div className={styles.scroll} ref={scrollRef}>
        <div className={styles.body} style={{ '--wm-cal-slot': `${(HOUR_PX * TIME_SCALE) / 60}px` } as CSSProperties}>
          <div className={styles.hours} aria-hidden>
            {Array.from({ length: 23 }, (_, i) => i + 1).map((h) => (
              <span key={h} className={styles.hour} style={{ top: `${h * HOUR_PX}px` }}>
                {hourLabel(h)}
              </span>
            ))}
          </div>
          <div style={{ flex: 1, display: 'flex', minWidth: 0 }} ref={colsRef}>
            {days.map((day, di) => {
              const mine = timed
                .map((e) => ({ e, c: clipToDay(e.start, e.end, day) }))
                .filter((x): x is { e: ShownEvent; c: { from: number; to: number } } => x.c !== null);
              const placed = new Map(
                layoutDay(mine.map((x) => ({ id: x.e.ev.id + '|' + x.e.ev.calendarId, start: atMinutes(day, x.c.from), end: atMinutes(day, x.c.to) }))).map((p) => [p.id, p]),
              );
              const working = WORK_DAYS.includes(day.getDay());
              return (
                <div
                  key={day.toDateString()}
                  className={styles.col}
                  onPointerDown={(p) => startPick(p, di)}
                  onDoubleClick={(c) => {
                    if (c.target !== c.currentTarget) return;
                    const from = Math.floor(minutesAt(c.clientY, c.currentTarget) / TIME_SCALE) * TIME_SCALE;
                    onCreate(atMinutes(day, from), atMinutes(day, Math.min(from + TIME_SCALE, 24 * 60)), false);
                  }}
                  data-day={day.toDateString()}
                >
                  {working && <div className={styles.work} style={{ top: `${(WORK_START_MIN / 60) * HOUR_PX}px`, height: `${((WORK_END_MIN - WORK_START_MIN) / 60) * HOUR_PX}px` }} />}
                  {mine.map(({ e, c }) => {
                    const key = e.ev.id + '|' + e.ev.calendarId;
                    const pl = placed.get(key);
                    if (!pl) return null;
                    const dragging = drag && drag.kind !== 'pick' && drag.moved && drag.e === e;
                    const top = (c.from / 60) * HOUR_PX;
                    const height = Math.max(((c.to - c.from) / 60) * HOUR_PX, 18);
                    return (
                      <div
                        key={key}
                        role="button"
                        tabIndex={0}
                        data-event-key={key}
                        className={mergeClasses(styles.event, e.ev.showAs === 'tentative' && styles.tentative, e.ev.isCancelled && styles.cancelled)}
                        style={{
                          top: `${top}px`,
                          height: `${height - 2}px`,
                          left: `calc(${(pl.col / pl.cols) * 100}% + 1px)`,
                          width: `calc(${(pl.span / pl.cols) * 100}% - 4px)`,
                          backgroundColor: tint(e.color),
                          borderLeftColor: e.color,
                          opacity: dragging ? 0.4 : 1,
                        }}
                        aria-label={`${e.ev.subject || '(No title)'}, ${formatTime(e.start)} to ${formatTime(e.end)}${e.ev.location?.displayName ? `, ${e.ev.location.displayName}` : ''}`}
                        onPointerDown={(p) => startEvent(p, e, 'move')}
                        onClick={(c) => !justDragged.current && onOpen(e, c.currentTarget)}
                        onKeyDown={(k) => (k.key === 'Enter' || k.key === ' ') && onOpen(e, k.currentTarget)}
                      >
                        <div className={styles.subject}>
                          {e.ev.recurrence || e.ev.seriesMasterId ? <ArrowRepeatAll16Regular style={{ verticalAlign: 'middle', marginRight: 2 }} /> : null}
                          {e.ev.subject || '(No title)'}
                        </div>
                        {height > 36 && e.ev.location?.displayName && <div className={styles.meta}>{e.ev.location.displayName}</div>}
                        <div className={styles.resize} onPointerDown={(p) => startEvent(p, e, 'resize')} />
                      </div>
                    );
                  })}
                  {drag && drag.kind !== 'pick' && drag.moved && (() => {
                    const r = shifted(drag);
                    const c = clipToDay(r.start, r.end, day);
                    if (!c) return null;
                    return <div className={styles.pick} style={{ top: `${(c.from / 60) * HOUR_PX}px`, height: `${Math.max(((c.to - c.from) / 60) * HOUR_PX, 18)}px` }} />;
                  })()}
                  {drag && drag.kind === 'pick' && drag.day === di && (() => {
                    const a = Math.min(drag.from, drag.to);
                    const b = Math.max(drag.from, drag.to, a + 30);
                    return <div className={styles.pick} style={{ top: `${(a / 60) * HOUR_PX}px`, height: `${((b - a) / 60) * HOUR_PX}px` }} />;
                  })()}
                  {isToday(day) && <div className={styles.now} style={{ top: `${nowTop}px` }} />}
                </div>
              );
            })}
          </div>
        </div>
      </div>
    </div>
  );
}

/** The times an event gets from the drag so far (component-wise, so DST-safe). */
function shifted(d: Extract<Drag, { kind: 'move' | 'resize' }>): { start: Date; end: Date } {
  const { start, end } = d.e;
  const shift = (t: Date, days: number, mins: number) => new Date(t.getFullYear(), t.getMonth(), t.getDate() + days, t.getHours(), t.getMinutes() + mins);
  if (d.kind === 'resize') {
    const e = shift(end, 0, d.minShift);
    return { start, end: e.getTime() - start.getTime() < STEP * 60_000 ? shift(start, 0, STEP) : e };
  }
  return { start: shift(start, d.dayShift, d.minShift), end: shift(end, d.dayShift, d.minShift) };
}
