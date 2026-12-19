// The calendar's left pane (analysis/95-webmail.md §2.10): the mini month (a grid of 28px day cells, today on the
// brand tint, the days of the current view selected) and "My calendars" with a colour checkbox per calendar.

import { Button, Checkbox, Menu, MenuItem, MenuList, MenuPopover, MenuTrigger, Text, Tooltip, makeStyles, mergeClasses, tokens } from '@fluentui/react-components';
import { ChevronDown12Regular, ChevronRight12Regular, ArrowUp16Regular, ArrowDown16Regular, Add20Regular, MoreHorizontal20Regular } from '@fluentui/react-icons';
import { useState } from 'react';
import { SHOW_WEEK_NUMBERS, weekdayHeads, addMonths, monthName, sameDay, startOfMonth, viewDays, weekNumber, type CalendarViewKind } from './dates';
import type { Calendar, SharedCalendar } from './types';

const useStyles = makeStyles({
  root: { width: '234px', flexShrink: 0, overflowY: 'auto', padding: '12px 0 0 0', display: 'flex', flexDirection: 'column' },
  month: { padding: '0 14px 0 24px' },
  head: { display: 'flex', alignItems: 'center', justifyContent: 'space-between', height: '32px' },
  title: { fontWeight: tokens.fontWeightSemibold, fontSize: tokens.fontSizeBase300 },
  grid: { borderCollapse: 'collapse', tableLayout: 'fixed', width: '196px' },
  dow: { width: '28px', height: '24px', fontSize: tokens.fontSizeBase200, color: tokens.colorNeutralForeground3, fontWeight: tokens.fontWeightRegular },
  cell: { width: '28px', height: '28px', padding: '2px' },
  day: {
    width: '24px',
    height: '24px',
    border: 'none',
    borderRadius: tokens.borderRadiusMedium,
    background: 'transparent',
    color: tokens.colorNeutralForeground1,
    fontSize: tokens.fontSizeBase200,
    fontFamily: 'inherit',
    cursor: 'pointer',
    padding: 0,
    ':hover': { backgroundColor: tokens.colorNeutralBackground1Hover },
  },
  other: { color: tokens.colorNeutralForeground4 },
  inView: { backgroundColor: tokens.colorNeutralBackground1Selected },
  today: { backgroundColor: tokens.colorBrandBackground2Hover, fontWeight: tokens.fontWeightSemibold, color: tokens.colorBrandForeground1 },
  weekNo: { color: tokens.colorNeutralForeground3, fontSize: tokens.fontSizeBase100, fontWeight: tokens.fontWeightRegular, textAlign: 'center', width: '24px' },
  section: { marginTop: '16px', display: 'flex', flexDirection: 'column' },
  sectionHead: { display: 'flex', alignItems: 'center', gap: tokens.spacingHorizontalXS, padding: '0 8px 0 12px', height: '36px' },
  row: { height: '36px', padding: '0 8px 0 40px', borderRadius: '2px', display: 'flex', alignItems: 'center', justifyContent: 'space-between' },
  add: { margin: '12px 12px 0 24px', justifyContent: 'flex-start' },
  showAll: { margin: '4px 12px 8px 24px', justifyContent: 'flex-start' },
});

export interface CalendarNavProps {
  kind: CalendarViewKind;
  anchor: Date;
  today: Date;
  onPick: (d: Date) => void;
  calendars: Calendar[];
  colors: Map<string, string>;
  hidden: Set<string>;
  onToggleCalendar: (id: string, shown: boolean) => void;
  /** Other people's calendars (Add calendar > From directory). */
  shared?: SharedCalendar[];
  onAddFromDirectory?: () => void;
  onCreateCalendar?: () => void;
  onShowAll?: () => void;
  onShare?: (id: string) => void;
  onRename?: (id: string) => void;
  onDelete?: (id: string) => void;
  onRemoveShared?: (address: string) => void;
}

export function CalendarNav({ kind, anchor, today, onPick, calendars, colors, hidden, onToggleCalendar, shared = [], onAddFromDirectory, onCreateCalendar, onShowAll, onShare, onRename, onDelete, onRemoveShared }: CalendarNavProps) {
  const styles = useStyles();
  const [shown, setShown] = useState(() => startOfMonth(anchor));
  const [open, setOpen] = useState(true);
  const [otherOpen, setOtherOpen] = useState(true);
  const boxColor = (c?: string) => ({ ['--colorCompoundBrandBackground' as string]: c, ['--colorCompoundBrandBackgroundHover' as string]: c, ['--colorCompoundBrandBackgroundPressed' as string]: c, ['--colorCompoundBrandStroke' as string]: c, ['--colorCompoundBrandStrokeHover' as string]: c });
  // Follow the main view when it leaves the month on display.
  const [lastAnchor, setLastAnchor] = useState(anchor);
  if (anchor !== lastAnchor) {
    setLastAnchor(anchor);
    if (anchor.getMonth() !== shown.getMonth() || anchor.getFullYear() !== shown.getFullYear()) setShown(startOfMonth(anchor));
  }
  const days = viewDays('month', shown);
  // Always 6 rows, so the pane below does not jump.
  while (days.length < 42) days.push(new Date(days[days.length - 1].getFullYear(), days[days.length - 1].getMonth(), days[days.length - 1].getDate() + 1));
  const selected = kind === 'month' ? [] : viewDays(kind, anchor);
  const weeks = Array.from({ length: 6 }, (_, w) => days.slice(w * 7, w * 7 + 7));
  return (
    <nav className={styles.root} aria-label="date selection">
      <div className={styles.month}>
        <div className={styles.head}>
          <Text className={styles.title} aria-live="polite">
            {monthName(shown.getMonth())} {shown.getFullYear()}
          </Text>
          <span>
            <Tooltip content="Go to previous month" relationship="label">
              <Button appearance="subtle" size="small" icon={<ArrowUp16Regular />} onClick={() => setShown(addMonths(shown, -1))} />
            </Tooltip>
            <Tooltip content="Go to next month" relationship="label">
              <Button appearance="subtle" size="small" icon={<ArrowDown16Regular />} onClick={() => setShown(addMonths(shown, 1))} />
            </Tooltip>
          </span>
        </div>
        <table className={styles.grid} role="grid" aria-label="Date selector">
          <thead>
            <tr>
              {SHOW_WEEK_NUMBERS && <th className={styles.weekNo} scope="col" aria-label="week number" />}
              {weekdayHeads().map((w) => (
                <th key={w} className={styles.dow} scope="col" abbr={w}>
                  {w[0]}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {weeks.map((week) => (
              <tr key={week[0].toDateString()}>
                {SHOW_WEEK_NUMBERS && (
                  <th className={styles.weekNo} scope="row" aria-label={`week number ${weekNumber(week)}`}>
                    {weekNumber(week)}
                  </th>
                )}
                {week.map((d) => {
                  const isSel = selected.some((s) => sameDay(s, d));
                  return (
                    <td key={d.toDateString()} className={styles.cell} role="gridcell" aria-selected={isSel}>
                      <button
                        type="button"
                        className={mergeClasses(
                          styles.day,
                          d.getMonth() !== shown.getMonth() && styles.other,
                          isSel && styles.inView,
                          sameDay(d, today) && styles.today,
                        )}
                        aria-label={d.toDateString()}
                        aria-current={sameDay(d, today) ? 'date' : undefined}
                        onClick={() => onPick(d)}
                      >
                        {d.getDate()}
                      </button>
                    </td>
                  );
                })}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <Menu>
        <MenuTrigger disableButtonEnhancement>
          <Button className={styles.add} appearance="subtle" icon={<Add20Regular />}>
            Add calendar
          </Button>
        </MenuTrigger>
        <MenuPopover>
          <MenuList>
            <MenuItem onClick={onAddFromDirectory}>Add from directory</MenuItem>
            <MenuItem onClick={onCreateCalendar}>Create blank calendar</MenuItem>
          </MenuList>
        </MenuPopover>
      </Menu>
      <div className={styles.section}>
        <div className={styles.sectionHead}>
          <Button appearance="subtle" size="small" icon={open ? <ChevronDown12Regular /> : <ChevronRight12Regular />} aria-expanded={open} onClick={() => setOpen(!open)}>
            My calendars
          </Button>
        </div>
        {open &&
          calendars.map((c) => (
            <div key={c.id} className={styles.row}>
              <Checkbox checked={!hidden.has(c.id)} onChange={(_, d) => onToggleCalendar(c.id, !!d.checked)} label={c.name} style={boxColor(colors.get(c.id))} />
              <Menu>
                <MenuTrigger disableButtonEnhancement>
                  <Tooltip content="More options" relationship="label">
                    <Button appearance="subtle" size="small" icon={<MoreHorizontal20Regular />} aria-label={`More options for ${c.name}`} />
                  </Tooltip>
                </MenuTrigger>
                <MenuPopover>
                  <MenuList>
                    <MenuItem onClick={() => onShare?.(c.id)}>Sharing and permissions</MenuItem>
                    {!c.isDefaultCalendar && <MenuItem onClick={() => onRename?.(c.id)}>Rename</MenuItem>}
                    {!c.isDefaultCalendar && <MenuItem onClick={() => onDelete?.(c.id)}>Delete calendar</MenuItem>}
                  </MenuList>
                </MenuPopover>
              </Menu>
            </div>
          ))}
      </div>
      {shared.length > 0 && (
        <div className={styles.section}>
          <div className={styles.sectionHead}>
            <Button appearance="subtle" size="small" icon={otherOpen ? <ChevronDown12Regular /> : <ChevronRight12Regular />} aria-expanded={otherOpen} onClick={() => setOtherOpen(!otherOpen)}>
              Other calendars
            </Button>
          </div>
          {otherOpen &&
            shared.map((c) => {
              const id = `shared:${c.id}`;
              return (
                <div key={id} className={styles.row}>
                  <Checkbox checked={!hidden.has(id)} onChange={(_, d) => onToggleCalendar(id, !!d.checked)} label={c.name} style={boxColor(colors.get(id))} />
                  <Menu>
                    <MenuTrigger disableButtonEnhancement>
                      <Tooltip content="More options" relationship="label">
                        <Button appearance="subtle" size="small" icon={<MoreHorizontal20Regular />} aria-label={`More options for ${c.name}`} />
                      </Tooltip>
                    </MenuTrigger>
                    <MenuPopover>
                      <MenuList>
                        <MenuItem onClick={() => onRemoveShared?.(c.id)}>Remove</MenuItem>
                      </MenuList>
                    </MenuPopover>
                  </Menu>
                </div>
              );
            })}
        </div>
      )}
      <Button className={styles.showAll} appearance="transparent" size="small" onClick={onShowAll} disabled={hidden.size === 0}>
        Show all
      </Button>
    </nav>
  );
}
