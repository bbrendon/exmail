// Home > Undo (365 strings "Undo", "Undo last action", "Couldn't undo."): the last Delete / Move / Archive / Report junk
// (the messages go back to the folder they were in) or Mark as read / unread (the old state comes back). Client-side,
// like 365's: a short stack of what this page did.

import { useCallback, useRef, useState } from 'react';

export interface UndoEntry {
  label: string;
  run: () => Promise<unknown>;
}

const MAX_UNDO = 10;

/** The stack's next state after pushing `e` (newest last, at most MAX_UNDO kept). */
export function pushUndo(stack: readonly UndoEntry[], e: UndoEntry): UndoEntry[] {
  return [...stack, e].slice(-MAX_UNDO);
}

export function useUndo() {
  const [stack, setStack] = useState<UndoEntry[]>([]);
  const busy = useRef(false);
  const push = useCallback((e: UndoEntry) => setStack((s) => pushUndo(s, e)), []);
  /** Runs the newest entry; `done` after it (success or not), `failed` when it threw. */
  const undo = useCallback(
    (done?: () => void, failed?: () => void) => {
      const e = stack[stack.length - 1];
      if (!e || busy.current) return;
      busy.current = true;
      setStack((s) => s.slice(0, -1));
      e.run().then(
        () => done?.(),
        () => {
          failed?.();
          done?.();
        },
      ).finally(() => {
        busy.current = false;
      });
    },
    [stack],
  );
  return { push, undo, label: stack[stack.length - 1]?.label };
}
