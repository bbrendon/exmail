// The Month view: whole weeks (5 or 6 rows); each day lists its events (multi-day ones as bars across the week),
// as many as fit, then "+N more" which opens the day. A double click on a day starts a new event there.

import { makeStyles, mergeClasses, tokens } from '@fluentui/react-components';
import { useLayoutEffect, useRef, useState } from 'react';
import { SHOW_WEEK_NUMBERS, weekdayHeads, addDays, formatTime, sameDay, startOfDay, weekNumber } from './dates';
import { isAllDayLike, layoutLanes, monthCellOverflow } from './layout';
import type { ShownEvent } from './types';

const ROW_PX = 20;
const HEAD_PX = 24;

const useStyles = makeStyles({
  root: { flex: 1, display: 'flex', flexDirection: 'row', minHeight: 0 },
  main: { flex: 1, display: 'flex', flexDirection: 'column', minHeight: 0, minWidth: 0 },
  gutter: { width: '28px', flexShrink: 0, display: 'flex', flexDirection: 'column', borderRight: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}` },
  gutterHead: { padding: '6px 0', fontSize: tokens.fontSizeBase200, visibility: 'hidden', borderBottom: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}` },
  gutterWeeks: { flex: 1, display: 'flex', flexDirection: 'column', minHeight: 0 },
  weekNo: { flex: 1, minHeight: 0, boxSizing: 'border-box', paddingTop: '4px', textAlign: 'center', fontSize: tokens.fontSizeBase100, color: tokens.colorNeutralForeground3, borderBottom: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}` },
  dows: { display: 'grid', gridTemplateColumns: 'repeat(7, minmax(0, 1fr))', flexShrink: 0, borderBottom: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}` },
  dow: { padding: '6px 8px', color: tokens.colorNeutralForeground2, fontSize: tokens.fontSizeBase200, minWidth: 0, overflow: 'hidden', whiteSpace: 'nowrap', textOverflow: 'ellipsis' },
  weeks: { flex: 1, display: 'flex', flexDirection: 'column', minHeight: 0 },
  week: { flex: 1, position: 'relative', minHeight: 0, display: 'grid', gridTemplateColumns: 'repeat(7, minmax(0, 1fr))', borderBottom: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}` },
  cell: { borderLeft: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}`, minWidth: 0, overflow: 'hidden', backgroundColor: tokens.colorNeutralBackground1 },
  other: { backgroundColor: tokens.colorNeutralBackground2 },
  date: { height: `${HEAD_PX}px`, padding: '2px 8px', fontSize: tokens.fontSizeBase200, color: tokens.colorNeutralForeground2 },
  today: { color: tokens.colorBrandForeground1, fontWeight: tokens.fontWeightSemibold },
  item: {
    position: 'absolute',
    height: `${ROW_PX - 2}px`,
    lineHeight: `${ROW_PX - 2}px`,
    padding: '0 6px',
    boxSizing: 'border-box',
    fontSize: tokens.fontSizeBase200,
    whiteSpace: 'nowrap',
    overflow: 'hidden',
    textOverflow: 'ellipsis',
    borderRadius: tokens.borderRadiusMedium,
    cursor: 'pointer',
    color: tokens.colorNeutralForeground1,
    ':hover': { backgroundColor: tokens.colorNeutralBackground1Hover },
  },
  bar: { borderLeftWidth: '4px', borderLeftStyle: 'solid' },
  dot: { display: 'inline-block', width: '8px', height: '8px', borderRadius: '50%', marginRight: '6px' },
  more: { position: 'absolute', height: `${ROW_PX - 2}px`, lineHeight: `${ROW_PX - 2}px`, padding: '0 6px', fontSize: tokens.fontSizeBase200, border: 'none', background: 'none', cursor: 'pointer', color: tokens.colorNeutralForeground2, fontFamily: 'inherit', ':hover': { textDecoration: 'underline' } },
});

export interface MonthGridProps {
  days: Date[];
  month: number;
  events: ShownEvent[];
  now: Date;
  onOpen: (e: ShownEvent, el: HTMLElement) => void;
  onCreate: (day: Date) => void;
  onOpenDay: (day: Date) => void;
  /** One of several split-view grids (owa.2421 `isInSplitView`): the column is narrow, so weekday heads are abbreviated. */
  compact?: boolean;
}

const key = (e: ShownEvent) => e.ev.id + '|' + e.ev.calendarId;

export function MonthGrid({ days, month, events, now, onOpen, onCreate, onOpenDay, compact }: MonthGridProps) {
  const styles = useStyles();
  const weeksRef = useRef<HTMLDivElement>(null);
  const [rowsFit, setRowsFit] = useState(3);
  const weeks = Array.from({ length: days.length / 7 }, (_, w) => days.slice(w * 7, w * 7 + 7));

  useLayoutEffect(() => {
    const el = weeksRef.current;
    if (!el) return;
    const measure = () => setRowsFit(Math.max(0, Math.floor((el.clientHeight / weeks.length - HEAD_PX - 2) / ROW_PX)));
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, [weeks.length]);

  const byKey = new Map(events.map((e) => [key(e), e]));
  return (
    <div className={styles.root}>
      {SHOW_WEEK_NUMBERS && (
        // 365's month view: the number of each week in a narrow column left of the weeks ("week number {0}").
        <div className={styles.gutter}>
          <div className={styles.gutterHead}>&nbsp;</div>
          <div className={styles.gutterWeeks}>
            {weeks.map((week) => (
              <div key={week[0].toDateString()} className={styles.weekNo} aria-label={`week number ${weekNumber(week)}`}>
                {weekNumber(week)}
              </div>
            ))}
          </div>
        </div>
      )}
      <div className={styles.main}>
      <div className={styles.dows}>
        {weekdayHeads().map((w) => (
          <div key={w} className={styles.dow} title={w}>
            {compact ? w.slice(0, 3) : w}
          </div>
        ))}
      </div>
      <div className={styles.weeks} ref={weeksRef}>
        {weeks.map((week) => {
          const weekStart = startOfDay(week[0]);
          const weekEnd = addDays(weekStart, 7);
          const inWeek = events.filter((e) => e.start < weekEnd && (e.end > weekStart || (e.end.getTime() === e.start.getTime() && e.start >= weekStart)));
          // Multi-day events first (as bars), then the day's own events by start.
          const sorted = [...inWeek].sort((a, b) => {
            const la = isAllDayLike(a.start, a.end, a.ev.isAllDay) ? 0 : 1;
            const lb = isAllDayLike(b.start, b.end, b.ev.isAllDay) ? 0 : 1;
            return la - lb || a.start.getTime() - b.start.getTime();
          });
          const lanes = layoutLanes(
            sorted.map((e) => ({ id: key(e), start: e.start, end: e.end, allDay: e.ev.isAllDay || isAllDayLike(e.start, e.end, false) })),
            week,
          );
          // Per day: how many lanes are used, to place "+N more".
          const perDay = week.map((_, i) => lanes.filter((l) => l.first <= i && l.last >= i));
          return (
            <div key={week[0].toDateString()} className={styles.week}>
              {week.map((d, i) => (
                <div
                  key={d.toDateString()}
                  className={mergeClasses(styles.cell, d.getMonth() !== month && styles.other)}
                  onDoubleClick={() => onCreate(d)}
                  aria-label={d.toDateString()}
                >
                  <div className={mergeClasses(styles.date, sameDay(d, now) && styles.today)}>
                    {d.getDate() === 1 ? `${d.toLocaleString('en-US', { month: 'short' })} ${d.getDate()}` : d.getDate()}
                  </div>
                  {(() => {
                    const lanesHere = perDay[i].reduce((m, l) => Math.max(m, l.lane + 1), 0);
                    const { more } = monthCellOverflow(lanesHere, rowsFit);
                    if (!more) return null;
                    const hidden = perDay[i].filter((l) => l.lane >= Math.max(0, rowsFit - 1)).length;
                    return (
                      <button
                        type="button"
                        className={styles.more}
                        style={{ top: `${HEAD_PX + Math.max(0, rowsFit - 1) * ROW_PX}px`, left: `calc(${(i / 7) * 100}% + 2px)` }}
                        onClick={() => onOpenDay(d)}
                      >
                        +{hidden} more
                      </button>
                    );
                  })()}
                </div>
              ))}
              {lanes.map((l) => {
                const e = byKey.get(l.id) as ShownEvent;
                const multi = l.last > l.first || isAllDayLike(e.start, e.end, e.ev.isAllDay);
                const lanesFirstDay = perDay[l.first].reduce((m, x) => Math.max(m, x.lane + 1), 0);
                const limit = lanesFirstDay > rowsFit ? rowsFit - 1 : rowsFit;
                if (l.lane >= limit) return null;
                return (
                  <div
                    key={l.id}
                    role="button"
                    tabIndex={0}
                    data-event-key={l.id}
                    className={mergeClasses(styles.item, multi && styles.bar)}
                    style={{
                      top: `${HEAD_PX + l.lane * ROW_PX}px`,
                      left: `calc(${(l.first / 7) * 100}% + 3px)`,
                      width: `calc(${((l.last - l.first + 1) / 7) * 100}% - 6px)`,
                      ...(multi ? { backgroundColor: `color-mix(in srgb, ${e.color} 30%, ${tokens.colorNeutralBackground1})`, borderLeftColor: e.color } : {}),
                      textDecoration: e.ev.isCancelled ? 'line-through' : undefined,
                    }}
                    onClick={(p) => onOpen(e, p.currentTarget)}
                    onKeyDown={(k) => (k.key === 'Enter' || k.key === ' ') && onOpen(e, k.currentTarget)}
                  >
                    {!multi && <span className={styles.dot} style={{ backgroundColor: e.color }} />}
                    {!multi && `${formatTime(e.start)} `}
                    {e.ev.subject || '(No title)'}
                  </div>
                );
              })}
            </div>
          );
        })}
      </div>
      </div>
    </div>
  );
}
