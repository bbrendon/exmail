// Quick steps (365: "With quick steps, you can take multiple actions on a message in a single click", locale `AvdhUc`):
// the actions of a step run in order on the chosen messages. Stored as 365's `Mail_QuickSteps` document (types.ts).

import type { MessageSummary } from '../../api/types';
import { flagDates, flagPatch } from './flagDates';
import type { QuickStep, QuickStepAction, QuickStepActionType } from './types';

/** What a step's actions call: the same functions the ribbon's commands use. */
export interface QuickStepHost {
  update: (ids: string[], patch: Record<string, unknown>) => void;
  move: (ids: string[], folderId: string) => void;
  copy: (ids: string[], folderId: string) => void;
  remove: (ids: string[]) => void;
  categorize: (ids: string[], name: string) => void;
  answer: (m: MessageSummary, kind: 'reply' | 'replyAll' | 'forward') => void;
}

/** The action types in the order of the editor's list, with their 365 labels (locale: "Move to folder" `IfwvH`,
 *  "Copy to" `nOrHCc`, "Categorize message" `M656pb`, "Flag message" `GL5hTe`, "Clear flags on message" `eh2vve`,
 *  "Mark as read", "Mark as unread", "Reply", "Reply all", "Forward"). */
export const ACTION_TYPES: { type: QuickStepActionType; label: string; needs?: 'folder' | 'category' }[] = [
  { type: 'moveTo', label: 'Move to', needs: 'folder' },
  { type: 'copyTo', label: 'Copy to', needs: 'folder' },
  { type: 'category', label: 'Categorize message', needs: 'category' },
  { type: 'flag', label: 'Flag message' },
  { type: 'markComplete', label: 'Mark complete' },
  { type: 'clearFlag', label: 'Clear flags on message' },
  { type: 'markRead', label: 'Mark as read' },
  { type: 'markUnread', label: 'Mark as unread' },
  { type: 'delete', label: 'Delete message' },
  { type: 'reply', label: 'Reply' },
  { type: 'replyAll', label: 'Reply all' },
  { type: 'forward', label: 'Forward' },
];

export function actionLabel(a: QuickStepAction, folderName: (id: string) => string): string {
  const base = ACTION_TYPES.find((t) => t.type === a.type)?.label ?? a.type;
  if (a.type === 'moveTo' || a.type === 'copyTo') return `${base} ${folderName(a.extraInfo?.folderId ?? '')}`.trim();
  if (a.type === 'category') return `${base}: ${a.extraInfo?.categoryId ?? ''}`;
  return base;
}

/** An action is complete when its value is there (a folder, a category). */
export function actionComplete(a: QuickStepAction): boolean {
  if (a.type === 'moveTo' || a.type === 'copyTo') return !!a.extraInfo?.folderId;
  if (a.type === 'category') return !!a.extraInfo?.categoryId;
  return true;
}

export function stepComplete(s: QuickStep): boolean {
  return s.name.trim() !== '' && s.actions.length > 0 && s.actions.every(actionComplete);
}

/** Runs the step on the messages. The answers (reply, reply all, forward) open one compose form, so they run on the
 *  first message and last; the rest of the actions apply to all the messages. */
export function runQuickStep(step: QuickStep, ms: MessageSummary[], host: QuickStepHost, now = new Date()): void {
  if (ms.length === 0) return;
  const ids = ms.map((m) => m.id);
  const answers: ('reply' | 'replyAll' | 'forward')[] = [];
  // A delete or move ends what the other actions can reach: they run first, the move or delete last.
  let leave: (() => void) | undefined;
  for (const a of step.actions) {
    switch (a.type) {
      case 'markRead':
        host.update(ids, { isRead: true });
        break;
      case 'markUnread':
        host.update(ids, { isRead: false });
        break;
      case 'flag':
        host.update(ids, { flag: flagPatch(flagDates('today', now)) });
        break;
      case 'markComplete':
        host.update(ids, { flag: { flagStatus: 'complete' } });
        break;
      case 'clearFlag':
        host.update(ids, { flag: { flagStatus: 'notFlagged' } });
        break;
      case 'category':
        if (a.extraInfo?.categoryId) host.categorize(ids, a.extraInfo.categoryId);
        break;
      case 'copyTo':
        if (a.extraInfo?.folderId) host.copy(ids, a.extraInfo.folderId);
        break;
      case 'moveTo': {
        const f = a.extraInfo?.folderId;
        if (f) leave = () => host.move(ids, f);
        break;
      }
      case 'delete':
        leave = () => host.remove(ids);
        break;
      case 'reply':
      case 'replyAll':
      case 'forward':
        answers.push(a.type);
    }
  }
  leave?.();
  if (answers[0] && ms[0]) host.answer(ms[0], answers[0]);
}

/** The step whose shortcut is Ctrl+Shift+<digit>. */
export function stepForHotkey(steps: QuickStep[], digit: number): QuickStep | undefined {
  return steps.find((s) => s.hotkey === digit);
}

