// Keyboard shortcuts of Mail (Outlook on the web's "Outlook" scheme, Settings > General > Accessibility). One table
// serves the handler (mailShortcut) and the lists of the Help dialog ("?") and the settings page, so that they cannot
// disagree. Letter keys are matched by `key` with no Ctrl / Alt; the others by their chord.

export type MailAction =
  | 'new'
  | 'reply'
  | 'replyAll'
  | 'forward'
  | 'archive'
  | 'delete'
  | 'read'
  | 'unread'
  | 'flag'
  | 'complete'
  | 'pin'
  | 'ignore'
  | 'undo'
  | 'help';

export interface KeyLike {
  key: string;
  shiftKey: boolean;
  altKey: boolean;
  ctrlKey: boolean;
  metaKey: boolean;
}

/** The action of a key press in the mail view, or null. Alt chords belong to the shell and the browser. */
export function mailShortcut(e: KeyLike): MailAction | null {
  if (e.altKey) return null;
  const ctrl = e.ctrlKey || e.metaKey;
  const shift = e.shiftKey;
  const k = e.key.length === 1 ? e.key.toLowerCase() : e.key;
  // Outlook's answers also take Ctrl (Ctrl+R, Ctrl+Shift+R, Ctrl+Shift+F).
  if (k === 'r') return shift ? 'replyAll' : 'reply';
  if (k === 'f' && shift) return 'forward';
  if (!ctrl) {
    if (k === '?') return 'help';
    if (k === 'n' && !shift) return 'new';
    if (k === 'e' && !shift) return 'archive';
    if (k === 'Delete' && !shift) return 'delete';
    if (k === 'Insert') return shift ? 'complete' : 'flag';
    return null;
  }
  // 365's shortcut table: "Undo last action", Ctrl+Z.
  if (!shift && k === 'z') return 'undo';
  if (!shift && k === 'q') return 'read';
  if (!shift && k === 'u') return 'unread';
  if (!shift && k === 'Delete') return 'ignore';
  if (shift && k === 'y') return 'pin';
  return null;
}

export interface ShortcutGroup {
  title: string;
  rows: [what: string, keys: string][];
}

/** What the Help dialog and the settings page list. */
export const SHORTCUT_GROUPS: ShortcutGroup[] = [
  {
    title: 'Mail',
    rows: [
      ['New message', 'N'],
      ['Reply', 'R, Ctrl+R'],
      ['Reply all', 'Shift+R, Ctrl+Shift+R'],
      ['Forward', 'Shift+F, Ctrl+Shift+F'],
      ['Delete', 'Delete'],
      ['Archive', 'E'],
      ['Mark as read', 'Ctrl+Q'],
      ['Mark as unread', 'Ctrl+U'],
      ['Flag / Unflag', 'Insert'],
      ['Mark complete', 'Shift+Insert'],
      ['Pin / Unpin', 'Ctrl+Shift+Y'],
      ['Ignore conversation', 'Ctrl+Delete'],
      ['Undo the last action', 'Ctrl+Z'],
      ['Run a quick step', 'Ctrl+Shift+1 to 9'],
      ['Show the keyboard shortcuts', '?'],
    ],
  },
  {
    title: 'Message list',
    rows: [
      ['Previous / next message', 'Up / Down'],
      ['First / last message', 'Home / End'],
      ['Select all', 'Ctrl+A'],
      ['Select or clear the message', 'Ctrl+Space'],
      ['Clear the selection', 'Esc'],
    ],
  },
  {
    title: 'Writing a message',
    rows: [
      ['Send', 'Ctrl+Enter'],
      ['Save draft', 'Ctrl+S'],
      ['Discard', 'Esc'],
    ],
  },
  { title: 'Everywhere', rows: [['Go to Mail / Calendar', 'Ctrl+Alt+1 / Ctrl+Alt+2']] },
];
