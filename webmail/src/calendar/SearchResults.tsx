// The results of the title-bar search in Calendar: the matching events (occurrences) of the chosen period, by
// day. A click opens the event's peek; "Show in calendar" goes to its day.

import { Button, Select, Spinner, Text, makeStyles, tokens } from '@fluentui/react-components';
import { Dismiss20Regular } from '@fluentui/react-icons';
import { formatEventTime, formatLongDate, sameDay } from './dates';
import type { ShownEvent } from './types';

export type SearchPeriod = 'upcoming' | 'past';

const useStyles = makeStyles({
  root: { flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column' },
  head: { display: 'flex', alignItems: 'center', gap: tokens.spacingHorizontalM, padding: '4px 16px 8px', flexWrap: 'wrap' },
  title: { fontWeight: tokens.fontWeightSemibold, flex: 1, minWidth: '200px' },
  list: { flex: 1, overflowY: 'auto', listStyle: 'none', margin: 0, padding: '0 8px 16px' },
  day: { padding: '12px 8px 4px', color: tokens.colorNeutralForeground3, fontSize: tokens.fontSizeBase200, fontWeight: tokens.fontWeightSemibold },
  row: {
    display: 'flex',
    alignItems: 'center',
    gap: tokens.spacingHorizontalM,
    padding: '8px',
    borderRadius: tokens.borderRadiusMedium,
    cursor: 'pointer',
    ':hover': { backgroundColor: tokens.colorNeutralBackground1Hover },
  },
  stripe: { width: '4px', alignSelf: 'stretch', borderRadius: '2px', flexShrink: 0 },
  lines: { flex: 1, minWidth: 0, display: 'flex', flexDirection: 'column' },
  sub: { color: tokens.colorNeutralForeground3 },
  empty: { padding: '24px 16px', color: tokens.colorNeutralForeground3 },
});

export interface SearchResultsProps {
  query: string;
  period: SearchPeriod;
  onPeriod: (p: SearchPeriod) => void;
  results: ShownEvent[] | null;
  onOpen: (e: ShownEvent, el: HTMLElement) => void;
  onShow: (day: Date) => void;
  onClose: () => void;
}

export function SearchResults({ query, period, onPeriod, results, onOpen, onShow, onClose }: SearchResultsProps) {
  const styles = useStyles();
  const rows: ({ day: Date } | { e: ShownEvent })[] = [];
  for (const e of results ?? []) {
    const last = rows[rows.length - 1];
    const prev = last && 'e' in last ? last.e.start : null;
    if (!prev || !sameDay(prev, e.start)) rows.push({ day: e.start });
    rows.push({ e });
  }
  return (
    <section className={styles.root} aria-label="Search results">
      <div className={styles.head}>
        <Text className={styles.title} as="h2" aria-live="polite">
          {results === null ? `Searching for "${query}"...` : `${results.length} result${results.length === 1 ? '' : 's'} for "${query}"`}
        </Text>
        <Select aria-label="Search period" value={period} onChange={(_, d) => onPeriod(d.value as SearchPeriod)}>
          <option value="upcoming">Next 12 months</option>
          <option value="past">Past 12 months</option>
        </Select>
        <Button appearance="subtle" icon={<Dismiss20Regular />} onClick={onClose}>
          Exit search
        </Button>
      </div>
      {results === null ? (
        <Spinner size="small" />
      ) : results.length === 0 ? (
        <Text className={styles.empty}>No events match.</Text>
      ) : (
        <ul className={styles.list} role="list">
          {rows.map((r, i) =>
            'day' in r ? (
              <li key={`d${i}`} className={styles.day}>
                {formatLongDate(r.day)}
              </li>
            ) : (
              <li
                key={`${r.e.ev.id}:${i}`}
                className={styles.row}
                role="button"
                tabIndex={0}
                aria-label={`${r.e.ev.subject || '(No title)'}, ${formatEventTime(r.e.start, r.e.end, r.e.ev.isAllDay)}`}
                onClick={(c) => onOpen(r.e, c.currentTarget)}
                onKeyDown={(k) => k.key === 'Enter' && onOpen(r.e, k.currentTarget)}
              >
                <span className={styles.stripe} style={{ backgroundColor: r.e.color }} />
                <span className={styles.lines}>
                  <Text weight="semibold" truncate wrap={false}>
                    {r.e.ev.subject || '(No title)'}
                  </Text>
                  <Text size={200} className={styles.sub}>
                    {formatEventTime(r.e.start, r.e.end, r.e.ev.isAllDay)}
                    {r.e.ev.location?.displayName ? ` · ${r.e.ev.location.displayName}` : ''}
                  </Text>
                </span>
                <Button
                  size="small"
                  appearance="subtle"
                  onClick={(c) => {
                    c.stopPropagation();
                    onShow(r.e.start);
                  }}
                >
                  Show in calendar
                </Button>
              </li>
            ),
          )}
        </ul>
      )}
    </section>
  );
}
