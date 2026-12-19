// Multi-select of the message list (analysis/95-webmail.md §2.4: the avatar turns into a round check on hover; the
// header's "Select all messages"; Ctrl+click and Shift+click as in Outlook). Pure logic, unit-tested in
// selection.test.ts. `checked` holds the ticked messages; with none ticked the selection is the open message.

export interface Selection {
  /** Ticked messages (checkbox mode while not empty). */
  checked: ReadonlySet<string>;
  /** Where a Shift+click range starts. */
  anchor?: string;
}

export interface ClickResult extends Selection {
  /** The message to open in the reading pane (undefined: none, e.g. several are selected). */
  open: string | undefined;
}

export const EMPTY: Selection = { checked: new Set() };

/** The messages an action applies to: the ticked ones, else the open one. */
export function selectedIds(sel: Selection, openId: string | undefined): string[] {
  if (sel.checked.size > 0) return [...sel.checked];
  return openId ? [openId] : [];
}

/** A plain click: only this message, opened. */
export function plainClick(id: string): ClickResult {
  return { checked: new Set(), anchor: id, open: id };
}

/** Ctrl+click or a click on the round check: the message toggles in or out of the selection (which starts from the
 * open message when nothing is ticked yet). One ticked message is shown in the reading pane. */
export function toggleClick(sel: Selection, openId: string | undefined, id: string): ClickResult {
  const next = new Set(sel.checked.size > 0 ? sel.checked : openId ? [openId] : []);
  if (!next.delete(id)) next.add(id);
  return { checked: next, anchor: id, open: next.size === 1 ? [...next][0] : undefined };
}

/** Shift+click: the messages from the anchor (else the open one, else the first) to this one, in list order. With
 * Ctrl as well the range is added to what is ticked. */
export function rangeClick(sel: Selection, openId: string | undefined, order: readonly string[], id: string, add = false): ClickResult {
  const from = sel.anchor ?? openId ?? order[0];
  let a = order.indexOf(from ?? id);
  const b = order.indexOf(id);
  if (b < 0) return { ...sel, open: openId };
  if (a < 0) a = b;
  const range = order.slice(Math.min(a, b), Math.max(a, b) + 1);
  const next = new Set(add ? [...sel.checked, ...range] : range);
  return { checked: next, anchor: from ?? id, open: next.size === 1 ? id : undefined };
}

/** "Select all messages": every listed message, or none when all are ticked already. */
export function selectAll(sel: Selection, order: readonly string[]): Selection {
  const all = order.length > 0 && order.every((id) => sel.checked.has(id));
  return { checked: all ? new Set() : new Set(order), anchor: sel.anchor };
}

/** The selection without messages that left the list (deleted, moved, another folder). Same object when unchanged. */
export function prune(sel: Selection, order: readonly string[]): Selection {
  if (sel.checked.size === 0) return sel;
  const present = new Set(order);
  const kept = [...sel.checked].filter((id) => present.has(id));
  if (kept.length === sel.checked.size) return sel;
  return { checked: new Set(kept), anchor: sel.anchor && present.has(sel.anchor) ? sel.anchor : undefined };
}

/** The select-all checkbox: all, some (mixed) or none of the listed messages ticked. */
export function selectAllState(sel: Selection, order: readonly string[]): boolean | 'mixed' {
  if (sel.checked.size === 0 || order.length === 0) return false;
  const n = order.filter((id) => sel.checked.has(id)).length;
  return n === order.length ? true : n > 0 ? 'mixed' : false;
}

/** What a drag carries: the selection when the dragged message is part of it, else that message alone. */
export function dragIds(sel: Selection, openId: string | undefined, id: string): string[] {
  const s = selectedIds(sel, openId);
  return s.includes(id) ? s : [id];
}

/** Runs `task` for every id with at most `limit` running at once; resolves with the ids whose task failed. */
export async function forEachLimited(ids: readonly string[], limit: number, task: (id: string) => Promise<unknown>): Promise<string[]> {
  const failed: string[] = [];
  let next = 0;
  const worker = async () => {
    while (next < ids.length) {
      const id = ids[next++];
      try {
        await task(id);
      } catch {
        failed.push(id);
      }
    }
  };
  await Promise.all(Array.from({ length: Math.max(1, Math.min(limit, ids.length)) }, worker));
  return failed;
}
