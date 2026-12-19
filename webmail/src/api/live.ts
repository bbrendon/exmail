import { createContext, useContext, useEffect, useRef } from 'react';
import type { LiveEvents, LiveListener } from './events';

export const LiveContext = createContext<LiveEvents | null>(null);

/** Calls `listener` for every live mailbox event while the component is mounted (the latest listener is used). */
export function useLiveEvents(listener: LiveListener): void {
  const live = useContext(LiveContext);
  const ref = useRef(listener);
  ref.current = listener;
  useEffect(() => live?.subscribe((e) => ref.current(e)), [live]);
}

/** Like useLiveEvents, but calls `fn` at most once per `ms` for a burst of events. */
export function useDebouncedLiveEvents(fn: (folderIds: Set<string> | 'all') => void, ms = 250): void {
  const pending = useRef<Set<string> | 'all' | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const ref = useRef(fn);
  ref.current = fn;
  useEffect(
    () => () => {
      if (timer.current) clearTimeout(timer.current);
    },
    [],
  );
  useLiveEvents((e) => {
    if (e.type === 'signedOut') return;
    const all = e.type === 'resync' || e.hierarchy;
    if (all || pending.current === 'all') pending.current = 'all';
    else {
      const s: Set<string> = pending.current ?? new Set<string>();
      e.folderIds.forEach((id) => s.add(id));
      pending.current = s;
    }
    if (timer.current) return;
    timer.current = setTimeout(() => {
      timer.current = null;
      const p = pending.current;
      pending.current = null;
      if (p) ref.current(p);
    }, ms);
  });
}
