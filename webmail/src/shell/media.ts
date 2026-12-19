// Breakpoints of the layout. Outlook's thresholds were not captured (analysis/95-webmail.md §3 has 1465, 1024 and
// 600 only); ours: below 860px the folder pane collapses and the list and the reading pane share one column.

import { useEffect, useState } from 'react';

export const NARROW_MAX = 859;
export const NARROW_QUERY = `(max-width: ${NARROW_MAX}px)`;
/** For makeStyles: `[NARROW]: { ... }`. */
export const NARROW = `@media ${NARROW_QUERY}`;

export function useMediaQuery(query: string): boolean {
  const [matches, setMatches] = useState(() => globalThis.matchMedia?.(query).matches ?? false);
  useEffect(() => {
    const mq = globalThis.matchMedia?.(query);
    if (!mq) return;
    const on = () => setMatches(mq.matches);
    on();
    mq.addEventListener('change', on);
    return () => mq.removeEventListener('change', on);
  }, [query]);
  return matches;
}

export const useNarrow = () => useMediaQuery(NARROW_QUERY);
