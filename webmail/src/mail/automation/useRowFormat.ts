// The message list's conditional formatting: one shared, lazily loaded copy of the rules for all the rows
// (`useRowFormat(message)` is the one call MessageList.tsx makes), refreshed when Settings saves them.

import { useEffect, useSyncExternalStore } from 'react';
import { useApi } from '../../api/context';
import type { MessageSummary } from '../../api/types';
import { AutomationApi } from './api';
import { rowFormat, type RowStyle } from './rowFormat';
import type { FormatRule } from './types';

let rules: FormatRule[] = [];
let loadedFor: unknown;
const listeners = new Set<() => void>();
const EVENT = 'wm:automation-saved';

function publish(next: FormatRule[]) {
  rules = next;
  for (const l of listeners) l();
}

function subscribe(l: () => void) {
  listeners.add(l);
  return () => void listeners.delete(l);
}

let style: HTMLStyleElement | undefined;
/** The row's text takes the rule's colour (the unread subject and the preview have their own colours). */
function ensureStyle() {
  if (style || typeof document === 'undefined') return;
  style = document.createElement('style');
  style.textContent = '.wm-row[data-wm-fmt] span { color: inherit !important; }';
  document.head.appendChild(style);
}

/** The style conditional formatting gives the row, or undefined. */
export function useRowFormat(m: MessageSummary): (RowStyle & { '--wm-fmt': string }) | undefined {
  const client = useApi();
  const all = useSyncExternalStore(subscribe, () => rules);
  useEffect(() => {
    if (loadedFor === client) return;
    loadedFor = client;
    const load = () => new AutomationApi(client).formatting().then((d) => publish(d.rules), () => undefined);
    void load();
    window.addEventListener(EVENT, load);
  }, [client]);
  const f = rowFormat(m, all);
  if (f) ensureStyle();
  return f ? { ...f, '--wm-fmt': f.color } : undefined;
}
