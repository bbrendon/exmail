// The documents of Quick steps, Conditional formatting and Customize actions, and the Sweep rule (analysis/95-webmail.md
// §7.20). The quick steps document is 365's `Mail_QuickSteps` roaming setting (owa.AppBoot quick steps loader): {version,
// quickSteps: [{name, hotkey, actions: [{type, extraInfo}]}]}; the server keeps all of them as account settings
// (crates/ex-webmail/src/viewconfig.rs, sweep.rs).

export type QuickStepActionType =
  | 'moveTo'
  | 'copyTo'
  | 'category'
  | 'flag'
  | 'markComplete'
  | 'clearFlag'
  | 'markRead'
  | 'markUnread'
  | 'delete'
  | 'reply'
  | 'replyAll'
  | 'forward';

export interface QuickStepAction {
  type: QuickStepActionType;
  /** moveTo / copyTo: `{folderId}`; category: `{categoryId}` (the category's name). */
  extraInfo?: { folderId?: string; categoryId?: string };
}

export interface QuickStep {
  id: string;
  name: string;
  /** 1..9: Ctrl+Shift+<n> (365's "Quick step shortcut"). */
  hotkey?: number;
  actions: QuickStepAction[];
}

export interface QuickStepsDoc {
  version: number;
  quickSteps: QuickStep[];
}

/** One conditional formatting rule: colours the rows of the message list that match. */
export interface FormatRule {
  id: string;
  name: string;
  enabled: boolean;
  /** Every given condition must hold (a text is matched case-insensitively as a substring). */
  from?: string;
  subject?: string;
  to?: string;
  unread?: boolean;
  hasAttachments?: boolean;
  importanceHigh?: boolean;
  flagged?: boolean;
  /** A CSS colour (`#rrggbb`) of the text. */
  color: string;
  bold?: boolean;
  italic?: boolean;
}

export interface FormatDoc {
  rules: FormatRule[];
}

export interface CustomizeActionsDoc {
  /** The actions shown beside a row's sender and subject (365: at most four). */
  quickActions: string[];
}

export interface SweepRule {
  id: string;
  sender: string;
  folderId: string;
  folderName?: string;
  action: 'delete' | 'archive' | 'move';
  destinationId?: string | null;
  destinationName?: string;
  mode: 'all' | 'keepLatest' | 'olderThan';
  days: number;
  keep: number;
}

export interface SweepRequest {
  sender: string;
  folderId: string;
  action: 'delete' | 'archive' | 'move';
  destinationId?: string;
  mode: 'all' | 'keepLatest' | 'olderThan';
  days?: number;
  keep?: number;
  always?: boolean;
}
