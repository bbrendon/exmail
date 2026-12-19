// What the message menus (ribbon, row menu, reading pane card) call for Sweep, Quick steps, the Flag submenu and the
// rule prefill (analysis/95-webmail.md §7.20). Made by `useAutomation` and carried in `MessageExtras.automation`.

import type { MessageSummary } from '../../api/types';
import type { FlagWhen } from './flagDates';
import type { QuickStep } from './types';

export interface MessageAutomation {
  quickSteps: QuickStep[];
  runQuickStep: (step: QuickStep, ms: MessageSummary[]) => void;
  manageQuickSteps: () => void;
  newQuickStep: () => void;
  /** Sweep: the dialog for the sender of the message. */
  sweep: (m: MessageSummary) => void;
  /** Flag > Today / Tomorrow / This week / Next week / No date. */
  flagWhen: (ms: MessageSummary[], when: FlagWhen) => void;
  /** Flag > Add reminder: the reminder date and time dialog. */
  addReminder: (ms: MessageSummary[]) => void;
  /** Rules > Create rule: 365's small "Create a rule" dialog (always move messages from the sender to a folder). */
  createRuleDialog: (m: MessageSummary) => void;
  /** Flag > Custom. */
  flagCustom: (ms: MessageSummary[]) => void;
  /** Set quick actions: Settings > Mail > Customize actions. */
  setQuickActions: () => void;
  /** Create rule: the rule editor prefilled from the message. */
  createRuleFrom: (m: MessageSummary) => void;
}
