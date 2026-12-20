// The compose form, inline in the reading pane or alone in a pop-out window (analysis/95-webmail.md §2.7): Send,
// Discard and Pop Out above To / Cc / Bcc, the subject, the attachments and the rich-text body. The draft lives on
// the server (crates/ex-webmail/src/compose.rs): a new mail's draft is created at the first change, then saved a few
// seconds after each change ("Draft saved at ..."); every write goes through one queue (autosave.ts). The ribbon's
// Message / Insert / Format text tabs drive the form through the `ComposeController` it publishes.

import {
  Button,
  Checkbox,
  Text,
  Dialog,
  DialogActions,
  DialogBody,
  DialogContent,
  DialogSurface,
  DialogTitle,
  Field,
  Input,
  Menu,
  MenuItem,
  MenuItemRadio,
  MenuList,
  MenuPopover,
  MenuTrigger,
  MessageBar,
  MessageBarBody,
  ProgressBar,
  Select,
  SplitButton,
  type MenuButtonProps,
  Spinner,
  Tooltip,
  makeStyles,
  mergeClasses,
  tokens,
} from '@fluentui/react-components';
import { CalendarClock20Regular, LockClosed20Regular, Attach20Regular, Delete20Regular, Dismiss16Regular, Important16Filled, ArrowDown20Regular, Send20Regular, WindowNew20Regular } from '@fluentui/react-icons';
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { currentMailbox } from '../../mailbox';
import { printMessage } from '../print';
import { FONT_FAMILY } from '../../theme';
import { useSettings } from '../../settings/context';
import { localPrefs, saveLocalPrefs, useLocalPrefs } from '../../settings/local';
import { autoFormatAtSpace } from './autoformat';
import { answerBody, newMessageBody, useComposePrefs } from '../../settings/compose';
import { ApiError } from '../../api/client';
import { useApi } from '../../api/context';
import type { EmailAddress, Message, Sensitivity } from '../../api/types';
import type { ThemeName } from '../../theme';
import { formatSize } from '../messageList';
import { ComposeApi, encodedSize, type SendAsAddress, fileToBase64, tooLargeText, MAX_MESSAGE_BYTES, type DraftFields, type Importance } from './api';
import { Autosaver, savedText, type SaveStatus } from './autosave';
import {
  BODY_FONT,
  commandStates,
  dataUri,
  escapeHtml,
  isBodyEmpty,
  linkHtml,
  newBodyHtml,
  newContentId,
  normalizeUrl,
  runCommand,
  applyCharFormat,
  charFormatOf,
  blockStyleOf,
  directionOf,
  selectedBlocks,
  setBlockStyle,
  setDirection,
  setLineSpacing,
  setParagraphSpace,
  spacingOf,
  textToEditorHtml,
  type BlockStyle,
  type Spacing,
  setColor,
  setFontName,
  setFontSize,
  withSignature,
  type CharFormat,
  type EditorCommand,
} from './editor';
import { A11Y_PASS, checkAccessibility, type A11yIssue } from './accessibility';
import { changeCase, caseStart, type CaseKind } from './textcase';
import { fromRecipients, parseRecipients, toRecipients } from './recipients';
import { RecipientWell } from './RecipientWell';
import { EmojiDialog, PasteOptionsButton, TableDialog } from './InsertDialogs';
import { defaultPasteMode } from './composeDefaults';
import { pasteHtml, pointOf, restoreSnapshot, type PasteMode, type PasteSnapshot } from './paste';
import { cellOf, tableHtml, tableOp, type TableOp } from './tables';

/** What the ribbon's compose tabs act on. */
export interface ComposeController {
  exec: (cmd: EditorCommand) => void;
  color: (which: 'font' | 'highlight', color: string) => void;
  fontSize: (pt: number) => void;
  fontName: (name: string) => void;
  /** Paste from the clipboard: with its formatting (cleaned) or as plain text. */
  paste: (as: 'formatted' | 'text') => void;
  /** Format painter: copies the formatting at the selection, then applies it to the next selection. */
  formatPainter: boolean;
  /** Click toggles; a double-click (`sticky`) keeps it on for several selections until Esc (Outlook's format painter). */
  toggleFormatPainter: (sticky?: boolean) => void;
  formatPainterSticky: boolean;
  /** The stored signature's HTML (empty: none set), the Signature button's menu inserts it. */
  signature: string;
  insertSignature: () => void;
  /** Opens Settings > Account > Signatures (not in a pop-out window). */
  editSignatures?: () => void;
  /** The From field (365's "Show From"). */
  showFrom: boolean;
  setShowFrom: (on: boolean) => void;
  insertLink: () => void;
  attachFile: () => void;
  insertPicture: () => void;
  /** Insert > Table (the size picker) and Emoji (the picker). */
  insertTable: () => void;
  insertEmoji: () => void;
  /** The cursor is in a table: Table options act on it. */
  inTable: boolean;
  tableOp: (op: TableOp) => void;
  importance: Importance;
  setImportance: (i: Importance) => void;
  /** Send options (the Options tab): sensitivity, the receipts the sender asks for and the scheduled send time. */
  sensitivity: Sensitivity;
  setSensitivity: (s: Sensitivity) => void;
  deliveryReceipt: boolean;
  setDeliveryReceipt: (on: boolean) => void;
  readReceipt: boolean;
  setReadReceipt: (on: boolean) => void;
  scheduledAt: Date | null;
  /** Opens the "Schedule send" dialog. */
  schedule: () => void;
  cancelSchedule: () => void;
  /** Toggle states at the selection (bold, bullets, ...). */
  states: Partial<Record<EditorCommand, boolean>>;
  /** The body has (had) the focus: 365 enables the formatting commands only then. False too in plain text. */
  bodyActive: boolean;
  /** The message is composed as plain text. */
  plain: boolean;
  setPlain: (on: boolean) => void;
  /** Change case (365's menu), on the selection or the word at the cursor. */
  changeCase: (kind: CaseKind) => void;
  /** Styles (Normal, Heading 1-3), Quote, Spacing and text direction act on the paragraphs of the selection. */
  block: BlockStyle;
  setBlock: (s: BlockStyle) => void;
  toggleQuote: () => void;
  spacing: Spacing;
  setLineSpacing: (l: Spacing['line']) => void;
  setParagraphSpace: (where: 'before' | 'after', on: boolean) => void;
  direction: 'ltr' | 'rtl';
  setDirection: (d: 'ltr' | 'rtl') => void;
  /** Options tab: Save draft, Print draft, Download (the draft as .eml), Check accessibility, More options. */
  saveDraft: () => void;
  printDraft: () => void;
  downloadDraft: () => void;
  checkAccessibility: () => void;
  moreOptions: () => void;
  /** Opens "Auto format options" (lists and replacements as you type). */
  autoFormatOptions: () => void;
}

export type CloseReason = 'sent' | 'discarded' | 'poppedOut' | 'closed';

export interface ComposeProps {
  /** The draft to edit; none for a new mail (created at the first change). */
  draftId?: string;
  /** The draft as the server just answered it (a reply's createReply), so it is not fetched again. */
  initial?: Message;
  /** Where the cursor starts. */
  focus?: 'to' | 'body';
  popout?: boolean;
  theme: ThemeName;
  onClose: (why: CloseReason, draftId?: string) => void;
  onController?: (c: ComposeController | null) => void;
  /** The draft's id once it exists (a new mail's, after its first save). */
  onDraftId?: (id: string) => void;
  /** The subject as typed (the draft's tab shows it). */
  onSubject?: (subject: string) => void;
}

interface Upload {
  key: string;
  name: string;
  size: number;
  progress: number;
  /** Set once uploaded. */
  id?: string;
  error?: string;
}

const useStyles = makeStyles({
  root: {
    flex: 1,
    minWidth: 0,
    minHeight: 0,
    display: 'flex',
    flexDirection: 'column',
    backgroundColor: tokens.colorNeutralBackground1,
    borderRadius: `${tokens.borderRadiusXLarge} ${tokens.borderRadiusXLarge} 0 0`,
    overflow: 'hidden',
  },
  scroll: { flex: 1, minHeight: 0, display: 'flex', flexDirection: 'column', overflowY: 'auto', padding: '10px 28px 0 28px' },
  // Wraps rather than clips: at a narrow reading pane Discard and Pop Out stay reachable.
  head: { display: 'flex', alignItems: 'center', flexWrap: 'wrap', gap: tokens.spacingHorizontalS, minHeight: '32px', marginBottom: '14px' },
  sendSplit: { height: '32px' },
  fromRow: { display: 'flex', alignItems: 'center', gap: tokens.spacingHorizontalS, minHeight: '32px', borderBottom: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}` },
  fromLabel: { width: '40px', color: tokens.colorNeutralForeground3, fontSize: tokens.fontSizeBase300 },
  fromSelect: { flex: 1, minWidth: 0 },
  sendPrimary: { minWidth: '79px', height: '32px', padding: '5px 12px', fontWeight: tokens.fontWeightSemibold },
  spacer: { flex: 1 },
  status: { color: tokens.colorNeutralForeground3, fontSize: tokens.fontSizeBase200, whiteSpace: 'nowrap', minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis' },
  icon: { minWidth: '32px', width: '32px', height: '32px', flexShrink: 0 },
  ccToggle: { minWidth: 'auto', padding: '0 6px', height: '28px', fontWeight: tokens.fontWeightRegular },
  subjectRow: { display: 'flex', alignItems: 'center', gap: tokens.spacingHorizontalS, borderBottom: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}` },
  subject: {
    flex: 1,
    minWidth: 0,
    height: '31px',
    border: 'none',
    outline: 'none',
    background: 'transparent',
    padding: '0 6px',
    color: tokens.colorNeutralForeground1,
    fontFamily: tokens.fontFamilyBase,
    fontSize: tokens.fontSizeBase300,
    lineHeight: tokens.lineHeightBase300,
    '::placeholder': { color: tokens.colorNeutralForeground4 },
  },
  high: { color: tokens.colorPaletteRedForeground1 },
  low: { color: tokens.colorBrandForeground1 },
  notice: { marginTop: tokens.spacingVerticalS },
  attachments: { display: 'flex', flexWrap: 'wrap', gap: tokens.spacingHorizontalS, paddingTop: tokens.spacingVerticalS },
  chip: {
    display: 'grid',
    gridTemplateColumns: '20px minmax(0, 1fr) 24px',
    columnGap: tokens.spacingHorizontalS,
    alignItems: 'center',
    width: '260px',
    height: '44px',
    boxSizing: 'border-box',
    padding: '0 4px 0 10px',
    border: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}`,
    borderRadius: '5px',
    backgroundColor: tokens.colorNeutralBackground1,
  },
  chipIcon: { color: tokens.colorBrandForeground1 },
  chipText: { display: 'flex', flexDirection: 'column', minWidth: 0 },
  chipName: { overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', fontSize: '13px', color: tokens.colorNeutralForeground1 },
  chipSize: { fontSize: '10px', fontWeight: tokens.fontWeightSemibold, color: tokens.colorNeutralForeground3 },
  chipError: { color: tokens.colorPaletteRedForeground1 },
  editor: {
    flex: 1,
    minHeight: '160px',
    padding: '14px 2px 24px 2px',
    outline: 'none',
    color: tokens.colorNeutralForeground2,
    fontFamily: BODY_FONT,
    fontSize: '16px',
    lineHeight: 'normal',
    overflowWrap: 'anywhere',
    // Quoted HTML is the filtered original: its inline styles cannot reach outside the editor.
    contain: 'layout paint',
    '& img': { maxWidth: '100%', height: 'auto' },
    '& a': { color: tokens.colorBrandForegroundLink },
  },
  // Dark theme: black text of the quoted original (Outlook's quote header is #000000) shows in the theme's colour,
  // as Outlook's dark mode does; the stored HTML keeps it.
  editorPlain: { whiteSpace: 'pre-wrap', fontFamily: 'Consolas, "Courier New", monospace', fontSize: '14px' },
  editorDark: {
    '& font[color="#000000"]': { color: 'inherit' },
    '& [style*="color: rgb(0, 0, 0)"], & [style*="color:#000000"], & [style*="color: #000000"], & [style*="color:black"]': { color: 'inherit !important' },
  },
  center: { flex: 1, display: 'flex', alignItems: 'center', justifyContent: 'center' },
  hidden: { display: 'none' },
  issues: { margin: 0, paddingLeft: '20px', display: 'flex', flexDirection: 'column', rowGap: tokens.spacingVerticalS },
  presets: { display: 'flex', flexDirection: 'column', marginBottom: tokens.spacingVerticalM },
  preset: { justifyContent: 'space-between', width: '100%' },
});

/** Saves still running for drafts whose form was closed (by draft id): opening the draft again waits for them, so it
 * shows what was written last. */
const closing = new Map<string, Promise<unknown>>();

/** A `datetime-local` input's value for a date (local time). */
function localInput(d: Date): string {
  const p = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}T${p(d.getHours())}:${p(d.getMinutes())}`;
}

/** Outlook's suggested times for Schedule send: tomorrow morning (8:00) and afternoon (13:00), Monday morning. */
export function schedulePresets(now: Date): { label: string; at: Date }[] {
  const at = (days: number, hour: number) => {
    const d = new Date(now);
    d.setDate(d.getDate() + days);
    d.setHours(hour, 0, 0, 0);
    return d;
  };
  const untilMonday = ((8 - now.getDay()) % 7) || 7;
  return [
    { label: 'Tomorrow morning', at: at(1, 8) },
    { label: 'Tomorrow afternoon', at: at(1, 13) },
    { label: 'Monday morning', at: at(untilMonday, 8) },
  ];
}

/** The fields that changed since the last save. */
type DirtyField = 'subject' | 'body' | 'recipients' | 'importance' | 'options' | 'from';

function textToHtml(text: string): string {
  return `<div style="font-family: ${BODY_FONT}; font-size: 12pt;">${escapeHtml(text).replace(/\r?\n/g, '<br>')}</div>`;
}

export function Compose({ draftId, initial, focus, popout, theme, onClose, onController, onDraftId, onSubject }: ComposeProps) {
  const styles = useStyles();
  const client = useApi();
  const api = useMemo(() => new ComposeApi(client), [client]);

  const [loaded, setLoaded] = useState<Message | null | 'new'>(initial ?? (draftId ? null : 'new'));
  const localAuto = useLocalPrefs();
  const [loadError, setLoadError] = useState<string>();
  const [to, setTo] = useState<EmailAddress[]>([]);
  const [cc, setCc] = useState<EmailAddress[]>([]);
  const [bcc, setBcc] = useState<EmailAddress[]>([]);
  const [texts, setTexts] = useState({ to: '', cc: '', bcc: '' });
  const [showCc, setShowCc] = useState(false);
  // Settings > Mail > Compose > Message format: "Always show Bcc" / "Always show From" (365 `gKDiPe`, `QwFQd`).
  const [showBcc, setShowBcc] = useState(() => localPrefs().alwaysShowBcc);
  // The From field: shown on request ("Show From") or when the draft is from another address; `fromAddr` is the chosen one.
  const [showFrom, setShowFromState] = useState(() => localPrefs().alwaysShowFrom);
  const [fromAddr, setFromAddr] = useState('');
  const [sendAs, setSendAs] = useState<SendAsAddress[]>([]);
  const [painter, setPainter] = useState<CharFormat | null>(null);
  const [painterSticky, setPainterSticky] = useState(false);
  const [inTable, setInTable] = useState(false);
  // The floating paste-options button after a paste (365's "Paste options"), and what it re-renders.
  const [pasteBtn, setPasteBtn] = useState<{ x: number; y: number; mode: PasteMode } | null>(null);
  const pasted = useRef<PasteSnapshot | null>(null);
  /** The message is written as plain text (Settings > Mail > Compose > Message format): saved with a text body. */
  const pasting = useRef(false);
  const [subject, setSubject] = useState('');
  const [importance, setImportanceState] = useState<Importance>('normal');
  const [sensitivity, setSensitivityState] = useState<Sensitivity>('normal');
  const [deliveryReceipt, setDeliveryReceiptState] = useState(false);
  const [readReceipt, setReadReceiptState] = useState(false);
  const [scheduledAt, setScheduledAt] = useState<Date | null>(null);
  const [schedule, setSchedule] = useState({ when: '', error: '' });
  const [uploads, setUploads] = useState<Upload[]>([]);
  const [status, setStatus] = useState<SaveStatus>({ kind: 'idle' });
  const [notice, setNotice] = useState<string>();
  const [bodyEmpty, setBodyEmpty] = useState(true);
  const [dialog, setDialog] = useState<null | 'discard' | 'subject' | 'link' | 'schedule' | 'table' | 'emoji' | 'plain' | 'a11y' | 'options' | 'autoformat'>(null);
  const [link, setLink] = useState({ text: '', url: '', error: '' });
  const [sending, setSending] = useState(false);
  const [states, setStates] = useState<Partial<Record<EditorCommand, boolean>>>({});
  const [plain, setPlainState] = useState(false);
  const plainRef = useRef(false);
  plainRef.current = plain;
  const [bodyActive, setBodyActive] = useState(false);
  const [para, setPara] = useState<{ block: BlockStyle; spacing: Spacing; dir: 'ltr' | 'rtl' }>({ block: 'normal', spacing: { line: 'single', before: false, after: false }, dir: 'ltr' });
  const [issues, setIssues] = useState<A11yIssue[]>([]);

  const root = useRef<HTMLDivElement>(null);
  const editor = useRef<HTMLDivElement>(null);
  const fileInput = useRef<HTMLInputElement>(null);
  const pictureInput = useRef<HTMLInputElement>(null);
  const range = useRef<Range | null>(null);
  const idRef = useRef<string | undefined>(draftId ?? initial?.id);
  const done = useRef(false);

  // The latest field values for the save callback (it runs later, from the queue).
  const fields = useRef({ to, cc, bcc, subject, importance, sensitivity, deliveryReceipt, readReceipt, scheduledAt, fromAddr });
  fields.current = { to, cc, bcc, subject, importance, sensitivity, deliveryReceipt, readReceipt, scheduledAt, fromAddr };
  const defaultFromRef = useRef('');
  const sendAsRef = useRef<SendAsAddress[]>([]);
  sendAsRef.current = sendAs;
  const dirty = useRef(new Set<DirtyField>());
  // The body as last edited (the editor element is gone when the form closes and its last save runs).
  const html = useRef('');

  const onDraftIdRef = useRef(onDraftId);
  onDraftIdRef.current = onDraftId;
  const onSubjectRef = useRef(onSubject);
  onSubjectRef.current = onSubject;

  const saver = useMemo(
    () =>
      new Autosaver({
        delay: 2000,
        onStatus: setStatus,
        save: async () => {
          const f = fields.current;
          const changed = new Set(dirty.current);
          dirty.current.clear();
          const body: DraftFields = {};
          const all = idRef.current === undefined;
          if (all || changed.has('subject')) body.subject = f.subject;
          if (all || changed.has('recipients')) {
            body.toRecipients = toRecipients(f.to);
            body.ccRecipients = toRecipients(f.cc);
            body.bccRecipients = toRecipients(f.bcc);
          }
          if (all || changed.has('importance')) body.importance = f.importance;
          if (changed.has('from') && f.fromAddr) body.from = { emailAddress: { address: f.fromAddr, name: sendAsRef.current.find((a) => a.mail === f.fromAddr)?.displayName ?? '' } };
          // Only what is not the default goes into a new draft; later saves send what changed.
          if (changed.has('options') || (all && (f.sensitivity !== 'normal' || f.deliveryReceipt || f.readReceipt || f.scheduledAt))) {
            body.sensitivity = f.sensitivity;
            body.isDeliveryReceiptRequested = f.deliveryReceipt;
            body.isReadReceiptRequested = f.readReceipt;
            body.deferredSendTime = f.scheduledAt ? f.scheduledAt.toISOString() : null;
          }
          // The body only when it was edited: the stored HTML (with Outlook's quote block) is kept as written.
          if (editor.current) html.current = plainRef.current ? editor.current.innerText : editor.current.innerHTML;
          if (all || changed.has('body')) body.body = { contentType: plainRef.current ? 'text' : 'html', content: html.current };
          try {
            if (idRef.current === undefined) {
              const m = await api.create(body);
              idRef.current = m.id;
              onDraftIdRef.current?.(m.id);
            } else if (Object.keys(body).length) {
              await api.update(idRef.current, body);
            }
          } catch (e) {
            changed.forEach((c) => dirty.current.add(c));
            throw e;
          }
        },
      }),
    [api],
  );

  const change = useCallback(
    (what: DirtyField) => {
      dirty.current.add(what);
      saver.changed();
    },
    [saver],
  );

  // Load an existing draft.
  useEffect(() => {
    if (loaded !== null || !draftId) return;
    let live = true;
    (closing.get(draftId) ?? Promise.resolve())
      .catch(() => undefined)
      .then(() => api.get(draftId))
      .then(
      (m) => live && setLoaded(m),
      (e: unknown) => live && setLoadError(e instanceof Error ? e.message : 'The draft could not be opened.'),
    );
    return () => {
      live = false;
    };
  }, [api, draftId, loaded]);

  // Fill the form once the draft is known; the editor's HTML is set once and never re-rendered from state.
  // The signature and default font of Settings (Account > Signatures, Mail > Compose and reply) (settings/compose.ts) come first.
  const composePrefs = useComposePrefs();
  const filled = useRef(false);
  useLayoutEffect(() => {
    if (filled.current || loaded === null || composePrefs === undefined || !editor.current) return;
    filled.current = true;
    if (loaded === 'new') {
      // Settings > Mail > Compose > Message format: a new message starts as plain text (the same mode as the ribbon's
      // Switch to plain text, saved as a text body).
      if (composePrefs?.font.format === 'plainText') {
        plainRef.current = true;
        setPlainState(true);
        editor.current.innerHTML = textToEditorHtml('');
      } else {
        editor.current.innerHTML = newMessageBody(newBodyHtml(), composePrefs);
      }
    } else {
      setTo(fromRecipients(loaded.toRecipients));
      setCc(fromRecipients(loaded.ccRecipients));
      setBcc(fromRecipients(loaded.bccRecipients));
      setShowCc(loaded.ccRecipients.length > 0);
      setShowBcc(loaded.bccRecipients.length > 0 || localPrefs().alwaysShowBcc);
      setSubject(loaded.subject);
      if (loaded.from?.emailAddress.address) setFromAddr(loaded.from.emailAddress.address);
      onSubjectRef.current?.(loaded.subject);
      setImportanceState(loaded.importance ?? 'normal');
      setSensitivityState(loaded.sensitivity ?? 'normal');
      setDeliveryReceiptState(loaded.isDeliveryReceiptRequested === true);
      setReadReceiptState(loaded.isReadReceiptRequested === true);
      setScheduledAt(loaded.deferredSendTime ? new Date(loaded.deferredSendTime) : null);
      setUploads(loaded.attachments.map((a) => ({ key: a.id, id: a.id, name: a.name, size: a.size, progress: 1 })));
      // A draft written as plain text stays plain text (the message format of the draft); an answer is built as HTML.
      const asPlain = loaded.body.contentType === 'text' && !initial;
      const html = loaded.body.contentType === 'html' ? loaded.body.content : textToHtml(loaded.body.content);
      // A fresh reply or forward (`initial`, from createReply...) gets the signature, saved with the draft.
      const signed = initial ? answerBody(html, composePrefs) : null;
      if (asPlain) {
        plainRef.current = true;
        setPlainState(true);
        editor.current.innerHTML = textToEditorHtml(loaded.body.content);
      } else {
        editor.current.innerHTML = signed ?? (isBodyEmpty(html) ? newBodyHtml() : html);
      }
      if (signed) change('body');
    }
    html.current = plainRef.current ? editor.current.innerText : editor.current.innerHTML;
    setBodyEmpty(isBodyEmpty(html.current));
    const target = focus ?? (loaded !== 'new' && loaded.toRecipients.length > 0 ? 'body' : 'to');
    if (target === 'body') {
      editor.current.focus();
      const r = document.createRange();
      r.setStart(editor.current.firstElementChild ?? editor.current, 0);
      r.collapse(true);
      const sel = window.getSelection();
      sel?.removeAllRanges();
      sel?.addRange(r);
      range.current = r;
    } else {
      root.current?.querySelector<HTMLInputElement>('input[aria-label="To"]')?.focus();
    }
  }, [loaded, focus, composePrefs, initial, change]);

  // Leaving (another message, another folder, the window closes): write what is not saved.
  useEffect(
    () => () => {
      if (done.current) return;
      const p = saver.flush().catch(() => undefined);
      const id = idRef.current;
      if (id === undefined) return;
      const tracked = p.finally(() => closing.get(id) === tracked && closing.delete(id));
      closing.set(id, tracked);
    },
    [saver],
  );
  useEffect(() => {
    const before = (e: BeforeUnloadEvent) => {
      if (!done.current && saver.dirty) {
        void saver.flush().catch(() => undefined);
        e.preventDefault();
      }
    };
    window.addEventListener('beforeunload', before);
    return () => window.removeEventListener('beforeunload', before);
  }, [saver]);

  // The editor's selection, kept while the ribbon's menus and dialogs have the focus.
  useEffect(() => {
    const on = () => {
      const sel = window.getSelection();
      const ed = editor.current;
      if (!sel || !ed || sel.rangeCount === 0) return;
      const r = sel.getRangeAt(0);
      if (!ed.contains(r.commonAncestorContainer)) return;
      range.current = r.cloneRange();
      setStates(commandStates(document));
      setInTable(cellOf(r.commonAncestorContainer, ed) !== null);
      const blocks = selectedBlocks(ed, r);
      let value = '';
      try {
        value = document.queryCommandValue('formatBlock');
      } catch {
        value = '';
      }
      const next = { block: blockStyleOf(value), spacing: spacingOf(blocks), dir: directionOf(blocks) };
      setPara((p) => (p.block === next.block && p.dir === next.dir && p.spacing.line === next.spacing.line && p.spacing.before === next.spacing.before && p.spacing.after === next.spacing.after ? p : next));
    };
    document.addEventListener('selectionchange', on);
    return () => document.removeEventListener('selectionchange', on);
  }, []);

  const restore = useCallback(() => {
    const ed = editor.current;
    if (!ed) return;
    ed.focus();
    const sel = window.getSelection();
    if (range.current && sel) {
      sel.removeAllRanges();
      sel.addRange(range.current);
    }
  }, []);

  const edited = useCallback(() => {
    if (editor.current) {
      html.current = plainRef.current ? editor.current.innerText : editor.current.innerHTML;
      setBodyEmpty(isBodyEmpty(html.current));
    }
    change('body');
  }, [change]);

  const insertHtml = useCallback(
    (html: string) => {
      restore();
      document.execCommand('insertHTML', false, html);
      edited();
    },
    [restore, edited],
  );

  /** The draft's id, creating the draft first when it is a new mail. */
  const ensureId = useCallback(async (): Promise<string> => {
    if (idRef.current === undefined) {
      dirty.current.add('body');
      saver.changed();
    }
    await saver.flush();
    if (idRef.current === undefined) throw new Error('The draft could not be saved.');
    return idRef.current;
  }, [saver]);

  const upload = useCallback(
    async (file: File, inline: boolean) => {
      if (encodedSize(file.size) > MAX_MESSAGE_BYTES) {
        setNotice(tooLargeText(file.name));
        return;
      }
      const key = `u${Date.now()}${Math.random()}`;
      if (!inline) setUploads((u) => [...u, { key, name: file.name, size: file.size, progress: 0 }]);
      const progress = (p: Partial<Upload>) => setUploads((u) => u.map((x) => (x.key === key ? { ...x, ...p } : x)));
      try {
        const [id, base64] = await Promise.all([ensureId(), fileToBase64(file)]);
        const contentId = inline ? newContentId() : undefined;
        const a = await saver.run(() =>
          api.addAttachment(id, { name: file.name, contentType: file.type, base64, isInline: inline, contentId }, (f) => !inline && progress({ progress: f })),
        );
        if (inline) insertHtml(`<img src="${dataUri(a.contentType, base64)}" alt="${escapeHtml(file.name)}">`);
        else progress({ id: a.id, progress: 1, size: a.size });
      } catch (e) {
        const message = e instanceof ApiError && e.status === 413 ? tooLargeText(file.name) : e instanceof Error ? e.message : 'The file could not be attached.';
        if (inline) setNotice(message);
        else {
          setUploads((u) => u.filter((x) => x.key !== key));
          setNotice(message);
        }
      }
    },
    [api, ensureId, insertHtml, saver],
  );

  const removeAttachment = useCallback(
    (u: Upload) => {
      setUploads((list) => list.filter((x) => x.key !== u.key));
      const id = idRef.current;
      if (u.id && id) {
        saver.run(() => api.removeAttachment(id, u.id as string)).catch((e: unknown) => setNotice(e instanceof Error ? e.message : 'The attachment could not be removed.'));
      }
    },
    [api, saver],
  );

  const setImportance = useCallback(
    (i: Importance) => {
      setImportanceState(i);
      fields.current = { ...fields.current, importance: i };
      change('importance');
    },
    [change],
  );

  const setOption = useCallback(
    (patch: Partial<{ sensitivity: Sensitivity; deliveryReceipt: boolean; readReceipt: boolean; scheduledAt: Date | null }>) => {
      if (patch.sensitivity !== undefined) setSensitivityState(patch.sensitivity);
      if (patch.deliveryReceipt !== undefined) setDeliveryReceiptState(patch.deliveryReceipt);
      if (patch.readReceipt !== undefined) setReadReceiptState(patch.readReceipt);
      if (patch.scheduledAt !== undefined) setScheduledAt(patch.scheduledAt);
      fields.current = { ...fields.current, ...patch };
      change('options');
    },
    [change],
  );

  const openSchedule = useCallback(() => {
    const base = scheduledAt ?? new Date(Date.now() + 60 * 60 * 1000);
    setSchedule({ when: localInput(base), error: '' });
    setDialog('schedule');
  }, [scheduledAt]);

  const applySchedule = (at: Date) => {
    if (Number.isNaN(at.getTime()) || at.getTime() <= Date.now()) {
      setSchedule((x) => ({ ...x, error: 'Choose a time in the future.' }));
      return;
    }
    setDialog(null);
    setOption({ scheduledAt: at });
    // Outlook queues the message with the time chosen: the send checks (recipients, subject) run now.
    send();
  };

  const openLink = useCallback(() => {
    const text = range.current && !range.current.collapsed ? range.current.toString() : '';
    setLink({ text, url: '', error: '' });
    setDialog('link');
  }, []);

  const applyLink = () => {
    const url = normalizeUrl(link.url);
    if (!url) {
      setLink((l) => ({ ...l, error: 'Enter a web address, for example https://www.contoso.com.' }));
      return;
    }
    setDialog(null);
    const r = range.current;
    if (r && !r.collapsed && (link.text === '' || link.text === r.toString())) {
      restore();
      document.execCommand('createLink', false, url);
      edited();
    } else {
      insertHtml(linkHtml(url, link.text));
    }
  };

  const setShowFrom = useCallback((on: boolean) => {
    setShowFromState(on);
  }, []);
  // The From list is read when the form opens; a draft from another address than its mailbox's own shows the field.
  useEffect(() => {
    if (sendAs.length) return;
    let live = true;
    api.sendAs().then(
      (l) => live && setSendAs(l),
      () => undefined,
    );
    return () => {
      live = false;
    };
  }, [sendAs.length, api]);
  const defaultFrom = currentMailbox.address ?? sendAs[0]?.mail ?? '';
  defaultFromRef.current = defaultFrom;
  useEffect(() => {
    if (fromAddr && defaultFrom && fromAddr.toLowerCase() !== defaultFrom.toLowerCase()) setShowFromState(true);
  }, [fromAddr, defaultFrom]);
  const chooseFrom = (addr: string) => {
    setFromAddr(addr);
    fields.current = { ...fields.current, fromAddr: addr };
    change('from');
  };

  const signatureHtml = composePrefs?.signature.html ?? '';
  const settings = useSettings();
  const insertSignature = useCallback(() => {
    const ed = editor.current;
    if (!ed || !signatureHtml.trim()) return;
    ed.innerHTML = withSignature(ed.innerHTML, signatureHtml);
    edited();
  }, [signatureHtml, edited]);

  /** Inserts clipboard content at the selection (cleaned) and offers the paste options. */
  const applyPaste = useCallback(
    (clipHtml: string, clipText: string, mode: PasteMode, again?: PasteSnapshot) => {
      const sel = window.getSelection();
      const ed = editor.current;
      if (!sel || !ed || sel.rangeCount === 0) return;
      const r0 = sel.getRangeAt(0);
      const start = pointOf(ed, r0.startContainer, r0.startOffset);
      const end = pointOf(ed, r0.endContainer, r0.endOffset);
      if (!start || !end) return;
      pasted.current = again ?? { before: ed.innerHTML, start, end, html: clipHtml, text: clipText };
      pasting.current = true;
      document.execCommand('insertHTML', false, pasteHtml(mode, clipHtml, clipText));
      pasting.current = false;
      const box = sel.rangeCount ? sel.getRangeAt(0).getBoundingClientRect() : null;
      const edBox = ed.getBoundingClientRect();
      setPasteBtn({ x: Math.min(Math.max(box?.right || edBox.left, 8), window.innerWidth - 48), y: Math.min((box?.bottom || edBox.top) + 4, window.innerHeight - 40), mode });
      edited();
    },
    [edited],
  );
  const choosePaste = (mode: PasteMode) => {
    const p = pasted.current;
    const ed = editor.current;
    const sel = window.getSelection();
    if (!p || !ed || !sel || !restoreSnapshot(ed, p, sel)) {
      setPasteBtn(null);
      setNotice('Paste options are no longer available. Paste again to change formatting.');
      return;
    }
    applyPaste(p.html, p.text, mode, p);
  };

  const paste = useCallback(
    async (as: 'formatted' | 'text') => {
      try {
        if (as === 'formatted' && navigator.clipboard.read) {
          for (const item of await navigator.clipboard.read()) {
            if (item.types.includes('text/html')) {
              const text = item.types.includes('text/plain') ? await (await item.getType('text/plain')).text() : '';
              applyPaste(await (await item.getType('text/html')).text(), text, 'source');
              return;
            }
          }
        }
        applyPaste('', await navigator.clipboard.readText(), as === 'text' ? 'text' : 'source');
      } catch {
        setNotice('The browser did not allow reading the clipboard. Press Ctrl+V to paste.');
      }
    },
    [applyPaste],
  );

  const toggleFormatPainter = useCallback(
    (sticky?: boolean) => {
      if (painter && !sticky) {
        setPainter(null);
        setPainterSticky(false);
        return;
      }
      const at = range.current?.startContainer;
      const el = at && (at.nodeType === 1 ? (at as Element) : at.parentElement);
      if (el && editor.current?.contains(el)) {
        setPainter(charFormatOf(getComputedStyle(el)));
        setPainterSticky(!!sticky);
      }
    },
    [painter],
  );
  const applyPainter = () => {
    const sel = window.getSelection();
    if (!painter || !sel || sel.isCollapsed || !editor.current?.contains(sel.anchorNode)) return;
    const now = { bold: document.queryCommandState('bold'), italic: document.queryCommandState('italic'), underline: document.queryCommandState('underline') };
    applyCharFormat(document, editor.current, painter, now);
    if (!painterSticky) setPainter(null);
    edited();
  };


  // ---- Format text: Change case, Styles, Quote, Spacing, text direction (365's ribbon of the same names).
  const changeCaseOp = useCallback(
    (kind: CaseKind) => {
      restore();
      const ed = editor.current;
      const sel = window.getSelection();
      if (!ed || !sel || sel.rangeCount === 0) return;
      // No selection: the word at the cursor (as Word does).
      const mod = (sel as Selection & { modify?: (a: string, d: string, g: string) => void }).modify;
      if (sel.isCollapsed && mod) {
        mod.call(sel, 'move', 'backward', 'word');
        mod.call(sel, 'extend', 'forward', 'word');
      }
      if (sel.isCollapsed) return;
      const outer = sel.getRangeAt(0).cloneRange();
      const offsetOf = (node: Node, off: number) => {
        const r = document.createRange();
        r.setStart(ed, 0);
        r.setEnd(node, off);
        return r.toString().length;
      };
      const startAt = offsetOf(outer.startContainer, outer.startOffset);
      const endAt = offsetOf(outer.endContainer, outer.endOffset);
      const walker = document.createTreeWalker(ed, NodeFilter.SHOW_TEXT);
      const pieces: { range: Range; text: string }[] = [];
      let state = caseStart();
      for (let n = walker.nextNode() as Text | null; n; n = walker.nextNode() as Text | null) {
        if (!outer.intersectsNode(n)) continue;
        const from = n === outer.startContainer ? outer.startOffset : 0;
        const to = n === outer.endContainer ? outer.endOffset : n.data.length;
        if (to <= from) continue;
        const old = n.data.slice(from, to);
        const r = changeCase(old, kind, state);
        state = r.state;
        if (r.text === old) continue;
        const range = document.createRange();
        range.setStart(n, from);
        range.setEnd(n, to);
        pieces.push({ range, text: r.text });
      }
      // The pieces are replaced as typing would (undo works), last first so the offsets before stay right.
      for (const piece of pieces.reverse()) {
        sel.removeAllRanges();
        sel.addRange(piece.range);
        document.execCommand('insertText', false, piece.text);
      }
      // The replaced nodes took the selection's ends with them: select the same characters again (the text length is
      // the same).
      const back = document.createRange();
      const at = (offset: number, to: 'start' | 'end') => {
        const w = document.createTreeWalker(ed, NodeFilter.SHOW_TEXT);
        let left = offset;
        for (let n = w.nextNode() as Text | null; n; n = w.nextNode() as Text | null) {
          if (left <= n.data.length) return to === 'start' ? back.setStart(n, left) : back.setEnd(n, left);
          left -= n.data.length;
        }
      };
      at(startAt, 'start');
      at(endAt, 'end');
      sel.removeAllRanges();
      sel.addRange(back);
      range.current = back.cloneRange();
      edited();
    },
    [restore, edited],
  );

  /** The paragraphs of the selection (a body line outside any block is put in a div first). */
  const blocksNow = useCallback((): HTMLElement[] => {
    restore();
    const ed = editor.current;
    const sel = window.getSelection();
    if (!ed || !sel || sel.rangeCount === 0) return [];
    let b = selectedBlocks(ed, sel.getRangeAt(0));
    if (!b.length) {
      document.execCommand('formatBlock', false, 'div');
      b = selectedBlocks(ed, sel.getRangeAt(0));
    }
    return b;
  }, [restore]);
  const setBlock = useCallback(
    (style: BlockStyle) => {
      restore();
      setBlockStyle(document, style);
      edited();
    },
    [restore, edited],
  );
  const toggleQuote = useCallback(() => {
    restore();
    if (para.block === 'quote') document.execCommand('outdent');
    else setBlockStyle(document, 'quote');
    edited();
  }, [restore, edited, para.block]);
  const paragraphs = useCallback(
    (f: (blocks: HTMLElement[]) => void) => {
      const b = blocksNow();
      if (!b.length) return;
      f(b);
      edited();
      const ed = editor.current;
      const sel = window.getSelection();
      if (ed && sel?.rangeCount) {
        const blocks = selectedBlocks(ed, sel.getRangeAt(0));
        setPara((p) => ({ ...p, spacing: spacingOf(blocks), dir: directionOf(blocks) }));
      }
    },
    [blocksNow, edited],
  );

  // ---- Options: plain text, Save draft, Print draft, Download, Check accessibility.
  const setPlain = useCallback(
    (on: boolean) => {
      const ed = editor.current;
      if (!ed || on === plainRef.current) return;
      if (on) {
        const text = ed.innerText.replace(/\u00a0/g, ' ').replace(/\n{3,}/g, '\n\n').replace(/\n+$/, '');
        ed.innerHTML = textToEditorHtml(text);
      } else {
        ed.innerHTML = textToHtml(ed.innerText.replace(/\u00a0/g, ' ').replace(/\n+$/, ''));
      }
      plainRef.current = on;
      setPlainState(on);
      range.current = null;
      edited();
    },
    [edited],
  );
  const switchFormat = useCallback(() => {
    const ed = editor.current;
    if (!ed) return;
    // Switching to plain text drops the formatting: ask first when there is some.
    if (!plainRef.current && ed.querySelector('img,table,a,b,i,u,s,strong,em,sub,sup,font,ul,ol,blockquote,h1,h2,h3,span[style]')) setDialog('plain');
    else setPlain(!plainRef.current);
  }, [setPlain]);

  const saveDraft = useCallback(() => {
    dirty.current.add('body');
    saver.changed();
    void saver.flush().catch(() => undefined);
  }, [saver]);

  const printDraft = useCallback(() => {
    const f = fields.current;
    const addr = f.fromAddr || defaultFromRef.current;
    const person = (r: EmailAddress) => ({ emailAddress: r });
    const content = plainRef.current ? (editor.current?.innerText ?? '') : (editor.current?.innerHTML ?? html.current);
    const m = {
      id: '',
      subject: f.subject,
      from: addr ? { emailAddress: { name: sendAsRef.current.find((a) => a.mail === addr)?.displayName ?? '', address: addr } } : undefined,
      toRecipients: f.to.map(person),
      ccRecipients: f.cc.map(person),
      bccRecipients: [],
      sentDateTime: new Date().toISOString(),
      receivedDateTime: new Date().toISOString(),
      body: { contentType: plainRef.current ? 'text' : 'html', content },
      attachments: [],
    } as unknown as Message;
    void printMessage(m, FONT_FAMILY);
  }, []);

  const downloadDraft = useCallback(() => {
    void (async () => {
      try {
        const id = await ensureId();
        const r = await fetch(client.url(`/me/messages/${encodeURIComponent(id)}/$value`), { credentials: 'same-origin' });
        if (!r.ok) throw new Error('download');
        const url = URL.createObjectURL(await r.blob());
        const a = document.createElement('a');
        a.href = url;
        a.download = `${(fields.current.subject || 'message').replace(/[\\/:*?"<>|\u0000-\u001f]/g, '').trim().slice(0, 80) || 'message'}.eml`;
        document.body.appendChild(a);
        a.click();
        a.remove();
        setTimeout(() => URL.revokeObjectURL(url), 10_000);
      } catch {
        setNotice("The file couldn't be downloaded");
      }
    })();
  }, [client, ensureId]);

  const runAccessibility = useCallback(() => {
    if (!editor.current) return;
    setIssues(checkAccessibility(editor.current, theme === 'dark' ? '#292929' : '#ffffff'));
    setDialog('a11y');
  }, [theme]);
  const showIssue = (el: Element) => {
    setDialog(null);
    window.setTimeout(() => {
      const ed = editor.current;
      if (!ed || !ed.contains(el)) return;
      ed.focus();
      const r = document.createRange();
      r.selectNode(el);
      const sel = window.getSelection();
      sel?.removeAllRanges();
      sel?.addRange(r);
      el.scrollIntoView({ block: 'center' });
    }, 0);
  };

  // The ribbon's handle.
  useEffect(() => {
    if (!onController) return;
    onController({
      exec: (cmd) => {
        restore();
        runCommand(document, cmd);
        setStates(commandStates(document));
        edited();
      },
      color: (which, c) => {
        restore();
        setColor(document, which, c);
        edited();
      },
      fontSize: (pt) => {
        restore();
        setFontSize(document, editor.current, pt);
        edited();
      },
      fontName: (name) => {
        restore();
        setFontName(document, name);
        edited();
      },
      paste: (as) => {
        restore();
        void paste(as);
      },
      formatPainter: painter !== null,
      toggleFormatPainter,
      formatPainterSticky: painterSticky,
      signature: signatureHtml,
      insertSignature,
      editSignatures: settings ? () => settings.open('account/signatures') : undefined,
      showFrom,
      setShowFrom,
      insertLink: openLink,
      attachFile: () => fileInput.current?.click(),
      insertPicture: () => pictureInput.current?.click(),
      insertTable: () => setDialog('table'),
      insertEmoji: () => setDialog('emoji'),
      inTable,
      tableOp: (op) => {
        restore();
        const cell = cellOf(window.getSelection()?.anchorNode ?? null, editor.current);
        if (cell && tableOp(cell, op)) edited();
      },
      importance,
      setImportance,
      sensitivity,
      setSensitivity: (v) => setOption({ sensitivity: v }),
      deliveryReceipt,
      setDeliveryReceipt: (on) => setOption({ deliveryReceipt: on }),
      readReceipt,
      setReadReceipt: (on) => setOption({ readReceipt: on }),
      scheduledAt,
      schedule: openSchedule,
      cancelSchedule: () => setOption({ scheduledAt: null }),
      states,
      bodyActive: bodyActive && !plain,
      plain,
      setPlain: (on) => (on ? switchFormat() : setPlain(false)),
      changeCase: changeCaseOp,
      block: para.block,
      setBlock,
      toggleQuote,
      spacing: para.spacing,
      setLineSpacing: (l) => paragraphs((b) => setLineSpacing(b, l)),
      setParagraphSpace: (where, on) => paragraphs((b) => setParagraphSpace(b, where, on)),
      direction: para.dir,
      setDirection: (d) => paragraphs((b) => setDirection(b, d)),
      saveDraft,
      printDraft,
      downloadDraft,
      checkAccessibility: runAccessibility,
      moreOptions: () => setDialog('options'),
      autoFormatOptions: () => setDialog('autoformat'),
    });
  }, [bodyActive, plain, switchFormat, setPlain, changeCaseOp, para, setBlock, toggleQuote, paragraphs, saveDraft, printDraft, downloadDraft, runAccessibility, onController, restore, edited, openLink, importance, setImportance, sensitivity, deliveryReceipt, readReceipt, scheduledAt, setOption, openSchedule, states, paste, painter, painterSticky, inTable, toggleFormatPainter, signatureHtml, insertSignature, settings, showFrom, setShowFrom]);
  useEffect(() => () => onController?.(null), [onController]);

  const finish = useCallback(
    (why: CloseReason) => {
      done.current = true;
      saver.close();
      onClose(why, idRef.current);
    },
    [onClose, saver],
  );

  const transmit = useCallback(async () => {
    setSending(true);
    setNotice(undefined);
    try {
      const id = await ensureId();
      await saver.run(() => api.send(id));
      finish('sent');
    } catch (e) {
      setSending(false);
      setNotice(e instanceof Error ? e.message : 'The message could not be sent.');
    }
  }, [api, ensureId, finish, saver]);

  // Undo send (Settings > Mail > Compose, 365 `kne2Ke`): the draft is saved and the request waits N seconds in this page. Closing the page
  // or the form in the meantime sends nothing: the message stays a draft.
  const [undoLeft, setUndoLeft] = useState(0);
  useEffect(() => {
    if (undoLeft <= 0) return;
    const t = setTimeout(() => {
      setUndoLeft(0);
      if (undoLeft === 1) void transmit();
      else setUndoLeft(undoLeft - 1);
    }, 1000);
    return () => clearTimeout(t);
  }, [undoLeft, transmit]);
  const undoSend = () => {
    setUndoLeft(0);
    setSending(false);
  };

  const doSend = useCallback(async () => {
    const delay = localPrefs().undoSendSeconds;
    if (delay <= 0) return transmit();
    setSending(true);
    setNotice(undefined);
    try {
      await ensureId();
      await saver.flush();
      setUndoLeft(delay);
    } catch (e) {
      setSending(false);
      setNotice(e instanceof Error ? e.message : 'The message could not be sent.');
    }
  }, [ensureId, saver, transmit]);

  /** Send: typed addresses become recipients, then the checks Outlook makes. */
  const send = useCallback(() => {
    if (sending) return;
    const lists = { to: [...fields.current.to], cc: [...fields.current.cc], bcc: [...fields.current.bcc] };
    let bad = false;
    for (const k of ['to', 'cc', 'bcc'] as const) {
      const { valid, invalid } = parseRecipients(texts[k], localPrefs().commaSeparators);
      for (const v of valid) if (!lists[k].some((x) => x.address.toLowerCase() === v.address.toLowerCase())) lists[k].push(v);
      if (invalid.length) bad = true;
    }
    if (texts.to || texts.cc || texts.bcc) {
      setTo(lists.to);
      setCc(lists.cc);
      setBcc(lists.bcc);
      fields.current = { ...fields.current, ...lists };
      setTexts({ to: '', cc: '', bcc: '' });
      change('recipients');
    }
    if (bad) {
      setNotice("One or more recipients aren't valid email addresses. Check the To, Cc and Bcc lines.");
      return;
    }
    if (lists.to.length + lists.cc.length + lists.bcc.length === 0) {
      setNotice('This message must have at least one recipient.');
      return;
    }
    if (uploads.some((u) => !u.id)) {
      setNotice('Waiting to attach files and send.');
      return;
    }
    if (!fields.current.subject.trim()) {
      setDialog('subject');
      return;
    }
    void doSend();
  }, [sending, texts, change, uploads, doSend]);

  const discard = useCallback(async () => {
    setDialog(null);
    done.current = true;
    saver.close();
    {
      try {
        // After any write in flight (a new mail's draft may be being created).
        await saver.run(async () => {
          if (idRef.current) await api.discard(idRef.current);
        });
      } catch (e) {
        done.current = false;
        setNotice(e instanceof Error ? e.message : "Your changes couldn't be discarded. Try again.");
        return;
      }
    }
    finish('discarded');
  }, [api, finish, saver]);

  const popOut = useCallback(async () => {
    try {
      const id = await ensureId();
      done.current = true;
      window.open(`${currentMailbox.base}/deeplink/compose/${encodeURIComponent(id)}`, `compose-${id}`, 'popup,width=1031,height=786');
      finish('poppedOut');
    } catch (e) {
      setNotice(e instanceof Error ? e.message : 'The draft could not be saved.');
    }
  }, [ensureId, finish]);

  /** "Auto format options": the space just typed turns a list marker, ordinal, fraction or `--` before the caret into its formatted form. */
  const autoFormatAtCaret = (): boolean => {
    const sel = window.getSelection();
    const ed = editor.current;
    if (!sel || !ed || !sel.isCollapsed || sel.rangeCount === 0) return false;
    const r = sel.getRangeAt(0);
    const node = r.startContainer;
    if (node.nodeType !== Node.TEXT_NODE || !ed.contains(node)) return false;
    const block = node.parentElement;
    const lineStart = !node.previousSibling && !!block && (block === ed || block.tagName === 'DIV' || block.tagName === 'P');
    const res = autoFormatAtSpace((node as Text).data.slice(0, r.startOffset), lineStart, localPrefs());
    if (!res) return false;
    const sr = document.createRange();
    sr.setStart(node, r.startOffset - res.remove);
    sr.setEnd(node, r.startOffset);
    sel.removeAllRanges();
    sel.addRange(sr);
    if (res.kind === 'list') {
      document.execCommand('delete');
      document.execCommand(res.list === 'bullets' ? 'insertUnorderedList' : 'insertOrderedList');
    } else {
      document.execCommand('insertHTML', false, res.html);
    }
    return true;
  };

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    // Keys from portals (menus, dialogs) bubble here through React too: only the form's own.
    if (!root.current?.contains(e.target as Node) || dialog) return;
    const ctrl = e.ctrlKey || e.metaKey;
    if (ctrl && e.key === 'Enter') {
      e.preventDefault();
      send();
    } else if (ctrl && (e.key === 's' || e.key === 'S')) {
      e.preventDefault();
      dirty.current.add('body');
      saver.changed();
      void saver.flush().catch(() => undefined);
    } else if (ctrl && (e.key === 'k' || e.key === 'K') && editor.current?.contains(e.target as Node)) {
      e.preventDefault();
      openLink();
    } else if (e.key === 'Escape' && !e.defaultPrevented) {
      e.preventDefault();
      setDialog('discard');
    }
    e.stopPropagation();
  };

  const isNewAndEmpty = loaded === 'new' && idRef.current === undefined && !to.length && !cc.length && !bcc.length && !subject && bodyEmpty && uploads.length === 0 && !texts.to && !texts.cc && !texts.bcc;

  if (loadError) {
    return (
      <main className={styles.root} aria-label="Reading Pane">
        <div className={styles.center}>
          <MessageBar intent="error">
            <MessageBarBody>{loadError}</MessageBarBody>
          </MessageBar>
        </div>
      </main>
    );
  }

  const ccToggles = (
    <>
      {!showFrom && (
        <Button appearance="transparent" className={styles.ccToggle} aria-label="Show From" onClick={() => setShowFrom(true)}>
          From
        </Button>
      )}
      {!showCc && (
        <Button appearance="transparent" className={styles.ccToggle} aria-label="Show Cc" onClick={() => setShowCc(true)}>
          Cc
        </Button>
      )}
      {!showBcc && (
        <Button appearance="transparent" className={styles.ccToggle} aria-label="Show Bcc" onClick={() => setShowBcc(true)}>
          Bcc
        </Button>
      )}
    </>
  );

  return (
    <main
      className={styles.root}
      aria-label="Reading Pane"
      ref={root}
      onKeyDown={onKeyDown}
      onFocus={(e) => {
        // 365 enables the formatting commands once the body has had the focus, until another field takes it.
        const t = e.target as HTMLElement;
        if (editor.current?.contains(t)) setBodyActive(true);
        else if (/^(INPUT|SELECT|TEXTAREA)$/.test(t.tagName) && !t.closest('[role="dialog"]') && root.current?.contains(t)) setBodyActive(false);
      }}
      data-testid="compose"
    >
      {loaded === null && (
        <div className={styles.center}>
          <Spinner size="small" />
        </div>
      )}
      <div className={mergeClasses(styles.scroll, loaded === null && styles.hidden)}>
        <div className={styles.head}>
          <Menu positioning="below-start">
            <MenuTrigger disableButtonEnhancement>
              {(triggerProps: MenuButtonProps) => (
                <SplitButton
                  appearance="primary"
                  className={styles.sendSplit}
                  icon={<Send20Regular />}
                  disabled={isNewAndEmpty || sending}
                  menuButton={{ ...triggerProps, 'aria-label': 'More send options' }}
                  primaryActionButton={{ onClick: send, className: styles.sendPrimary }}
                >
                  Send
                </SplitButton>
              )}
            </MenuTrigger>
            <MenuPopover>
              <MenuList>
                <MenuItem icon={<CalendarClock20Regular />} onClick={openSchedule}>
                  Schedule send
                </MenuItem>
              </MenuList>
            </MenuPopover>
          </Menu>
          <Menu positioning="below-start" hasCheckmarks checkedValues={{ sensitivity: [sensitivity] }} onCheckedValueChange={(_, d) => setOption({ sensitivity: d.checkedItems[0] as Sensitivity })}>
            <MenuTrigger disableButtonEnhancement>
              <Tooltip content="Set your sensitivity" relationship="label">
                <Button appearance="subtle" className={styles.icon} icon={<LockClosed20Regular />} aria-label="Set your sensitivity" />
              </Tooltip>
            </MenuTrigger>
            <MenuPopover>
              <MenuList>
                {(['normal', 'personal', 'private', 'confidential'] as const).map((v) => (
                  <MenuItemRadio key={v} name="sensitivity" value={v}>
                    {v[0].toUpperCase() + v.slice(1)}
                  </MenuItemRadio>
                ))}
              </MenuList>
            </MenuPopover>
          </Menu>
          <span className={styles.spacer} />
          {status.kind === 'saved' && <span className={styles.status} role="status">{savedText(status.at)}</span>}
          {status.kind === 'saving' && <span className={styles.status}>Saving...</span>}
          {status.kind === 'error' && <span className={styles.status}>Error saving the email message</span>}
          <Tooltip content="Discard" relationship="label">
            <Button appearance="subtle" className={styles.icon} icon={<Delete20Regular />} id="discardCompose" onClick={() => setDialog('discard')} />
          </Tooltip>
          {!popout && (
            <Tooltip content="Pop Out" relationship="label">
              <Button appearance="subtle" className={styles.icon} icon={<WindowNew20Regular />} id="popoutCompose" onClick={() => void popOut()} />
            </Tooltip>
          )}
        </div>
        {showFrom && (
          <div className={styles.fromRow}>
            <label className={styles.fromLabel} htmlFor="compose-from">
              From
            </label>
            <Select id="compose-from" className={styles.fromSelect} appearance="underline" value={fromAddr || defaultFrom} onChange={(_, d) => chooseFrom(d.value)} aria-label="From">
              {[...((fromAddr || defaultFrom) && !sendAs.some((a) => a.mail.toLowerCase() === (fromAddr || defaultFrom).toLowerCase()) ? [{ displayName: '', mail: fromAddr || defaultFrom, kind: 'own' as const }] : []), ...sendAs].map((a) => (
                <option key={a.mail} value={a.mail}>
                  {a.displayName ? `${a.displayName} <${a.mail}>` : a.mail}
                </option>
              ))}
            </Select>
          </div>
        )}
        <RecipientWell
          label="To"
          value={to}
          onChange={(v) => {
            setTo(v);
            fields.current = { ...fields.current, to: v };
            change('recipients');
          }}
          text={texts.to}
          onText={(t) => setTexts((x) => ({ ...x, to: t }))}
          extra={ccToggles}
        />
        {showCc && (
          <RecipientWell
            label="Cc"
            value={cc}
            onChange={(v) => {
              setCc(v);
              fields.current = { ...fields.current, cc: v };
              change('recipients');
            }}
            text={texts.cc}
            onText={(t) => setTexts((x) => ({ ...x, cc: t }))}
          />
        )}
        {showBcc && (
          <RecipientWell
            label="Bcc"
            value={bcc}
            onChange={(v) => {
              setBcc(v);
              fields.current = { ...fields.current, bcc: v };
              change('recipients');
            }}
            text={texts.bcc}
            onText={(t) => setTexts((x) => ({ ...x, bcc: t }))}
          />
        )}
        <div className={styles.subjectRow}>
          <input
            className={styles.subject}
            aria-label="Subject"
            placeholder="Add a subject"
            maxLength={255}
            value={subject}
            onChange={(e) => {
              const v = e.target.value.replace(/[\r\n]/g, ' ');
              setSubject(v);
              onSubject?.(v);
              fields.current = { ...fields.current, subject: v };
              change('subject');
            }}
          />
          {importance === 'high' && <Important16Filled className={styles.high} role="img" aria-label="High importance" aria-hidden={false} />}
          {importance === 'low' && <ArrowDown20Regular className={styles.low} role="img" aria-label="Low importance" aria-hidden={false} />}
        </div>
        {(scheduledAt || sensitivity !== 'normal' || deliveryReceipt || readReceipt) && (
          <MessageBar intent="info" className={styles.notice} data-testid="send-options">
            <MessageBarBody>
              {[
                scheduledAt ? `Scheduled to send ${scheduledAt.toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' })}` : '',
                sensitivity !== 'normal' ? `Sensitivity: ${sensitivity[0].toUpperCase()}${sensitivity.slice(1)}` : '',
                deliveryReceipt ? 'Delivery receipt requested' : '',
                readReceipt ? 'Read receipt requested' : '',
              ]
                .filter(Boolean)
                .join('. ')}
            </MessageBarBody>
            {scheduledAt && <Button appearance="transparent" size="small" onClick={() => setOption({ scheduledAt: null })}>Cancel schedule</Button>}
          </MessageBar>
        )}
        {undoLeft > 0 && (
          <MessageBar intent="info" className={styles.notice} role="status" data-testid="undo-send">
            <MessageBarBody>{`Sending in ${undoLeft} seconds...`}</MessageBarBody>
            <Button appearance="transparent" size="small" onClick={undoSend}>
              Undo
            </Button>
          </MessageBar>
        )}
        {notice && (
          <MessageBar intent="error" className={styles.notice} role="alert" id="notificationBarText">
            <MessageBarBody>{notice}</MessageBarBody>
            <Button appearance="transparent" size="small" icon={<Dismiss16Regular />} aria-label="Dismiss" onClick={() => setNotice(undefined)} />
          </MessageBar>
        )}
        {uploads.length > 0 && (
          <div className={styles.attachments} role="list" aria-label="Attachments">
            {uploads.map((u) => (
              <div key={u.key} role="listitem" className={styles.chip} title={u.name} data-uploading={u.id ? undefined : 'true'}>
                <Attach20Regular className={styles.chipIcon} aria-hidden />
                <span className={styles.chipText}>
                  <span className={styles.chipName}>{u.name}</span>
                  {u.id ? (
                    <span className={styles.chipSize}>{formatSize(u.size)}</span>
                  ) : (
                    <ProgressBar value={u.progress} max={1} thickness="medium" aria-label={`Uploading ${u.name}`} />
                  )}
                </span>
                <Button appearance="subtle" size="small" icon={<Dismiss16Regular />} aria-label={`Remove ${u.name}`} onClick={() => removeAttachment(u)} />
              </div>
            ))}
          </div>
        )}
        <div
          ref={editor}
          className={mergeClasses(styles.editor, theme === 'dark' && styles.editorDark, plain && styles.editorPlain)}
          contentEditable
          suppressContentEditableWarning
          role="textbox"
          aria-multiline="true"
          aria-label="Message body"
          spellCheck
          onInput={() => {
            // Any edit but the paste itself ends the paste options (they would undo it).
            if (!pasting.current) setPasteBtn(null);
            edited();
          }}
          onMouseUp={applyPainter}
          onKeyDown={(e) => {
            if (e.key === ' ' && !e.ctrlKey && !e.metaKey && !e.altKey && !e.nativeEvent.isComposing && !plainRef.current && autoFormatAtCaret()) e.preventDefault();
            if (e.key === 'Escape' && painter) {
              // Esc ends a sticky format painter.
              e.preventDefault();
              setPainter(null);
              setPainterSticky(false);
            }
            if (!e.ctrlKey && !e.metaKey && !['Shift', 'Control', 'Alt', 'Meta'].includes(e.key)) setPasteBtn(null);
          }}
          onPaste={(e) => {
            // Pasted files (pictures) go in as inline pictures; HTML and text are cleaned and offer "Paste options".
            const files = Array.from(e.clipboardData.files).filter((f) => f.type.startsWith('image/'));
            if (plainRef.current) {
              // Plain text has no pictures or formatting: the text only (a picture goes in as an attachment).
              e.preventDefault();
              files.forEach((f) => void upload(f, false));
              const t = e.clipboardData.getData('text/plain');
              if (t) applyPaste('', t, 'text');
              return;
            }
            if (files.length) {
              e.preventDefault();
              files.forEach((f) => void upload(f, true));
              return;
            }
            const clipHtml = e.clipboardData.getData('text/html');
            const clipText = e.clipboardData.getData('text/plain');
            if (!clipHtml && !clipText) return;
            e.preventDefault();
            applyPaste(clipHtml, clipText, defaultPasteMode(clipHtml, clipText));
          }}
        />
      </div>
      <input
        ref={fileInput}
        type="file"
        multiple
        hidden
        aria-label="Attach file"
        data-testid="attach-input"
        onChange={(e) => {
          Array.from(e.target.files ?? []).forEach((f) => void upload(f, false));
          e.target.value = '';
        }}
      />
      <input
        ref={pictureInput}
        type="file"
        accept="image/png,image/jpeg,image/gif,image/bmp,image/webp"
        multiple
        hidden
        aria-label="Insert pictures"
        data-testid="picture-input"
        onChange={(e) => {
          Array.from(e.target.files ?? []).forEach((f) => void upload(f, true));
          e.target.value = '';
        }}
      />
      <Dialog open={dialog === 'discard'} onOpenChange={(_, d) => !d.open && setDialog(null)}>
        <DialogSurface>
          <DialogBody>
            <DialogTitle>Discard message</DialogTitle>
            <DialogContent>Are you sure you want to discard this draft?</DialogContent>
            <DialogActions>
              <Button appearance="primary" onClick={() => void discard()}>
                Discard
              </Button>
              <Button appearance="secondary" onClick={() => setDialog(null)}>
                Cancel
              </Button>
            </DialogActions>
          </DialogBody>
        </DialogSurface>
      </Dialog>
      <Dialog open={dialog === 'subject'} onOpenChange={(_, d) => !d.open && setDialog(null)}>
        <DialogSurface>
          <DialogBody>
            <DialogTitle>Missing subject</DialogTitle>
            <DialogContent>Do you want to send this message without a subject?</DialogContent>
            <DialogActions>
              <Button
                appearance="primary"
                onClick={() => {
                  setDialog(null);
                  void doSend();
                }}
              >
                Send anyway
              </Button>
              <Button appearance="secondary" onClick={() => setDialog(null)}>
                Cancel
              </Button>
            </DialogActions>
          </DialogBody>
        </DialogSurface>
      </Dialog>
      <Dialog open={dialog === 'schedule'} onOpenChange={(_, d) => !d.open && setDialog(null)}>
        <DialogSurface>
          <form
            onSubmit={(e) => {
              e.preventDefault();
              applySchedule(new Date(schedule.when));
            }}
          >
            <DialogBody>
              <DialogTitle>Schedule send</DialogTitle>
              <DialogContent>
                <div className={styles.presets}>
                  {schedulePresets(new Date()).map((p) => (
                    <Button key={p.label} appearance="subtle" className={styles.preset} onClick={() => applySchedule(p.at)}>
                      <span>{p.label}</span>
                      <span className={styles.status}>{p.at.toLocaleString([], { weekday: 'short', hour: 'numeric', minute: '2-digit' })}</span>
                    </Button>
                  ))}
                </div>
                <Field label="Custom time" validationMessage={schedule.error || undefined}>
                  <Input type="datetime-local" value={schedule.when} onChange={(_, d) => setSchedule({ when: d.value, error: '' })} />
                </Field>
              </DialogContent>
              <DialogActions>
                <Button appearance="primary" type="submit">
                  Send
                </Button>
                <Button appearance="secondary" onClick={() => setDialog(null)}>
                  Cancel
                </Button>
              </DialogActions>
            </DialogBody>
          </form>
        </DialogSurface>
      </Dialog>
      <Dialog open={dialog === 'plain'} onOpenChange={(_, d) => !d.open && setDialog(null)}>
        <DialogSurface>
          <DialogBody>
            <DialogTitle>Switch to plain text</DialogTitle>
            <DialogContent>Switching to plain text removes the formatting, pictures and tables from the message. Do you want to continue?</DialogContent>
            <DialogActions>
              <Button
                appearance="primary"
                onClick={() => {
                  setDialog(null);
                  setPlain(true);
                }}
              >
                Continue
              </Button>
              <Button appearance="secondary" onClick={() => setDialog(null)}>
                Cancel
              </Button>
            </DialogActions>
          </DialogBody>
        </DialogSurface>
      </Dialog>
      <Dialog open={dialog === 'a11y'} onOpenChange={(_, d) => !d.open && setDialog(null)}>
        <DialogSurface>
          <DialogBody>
            <DialogTitle>Accessibility checker</DialogTitle>
            <DialogContent>
              {issues.length === 0 ? (
                <p role="status">{A11Y_PASS}</p>
              ) : (
                <>
                  <p>Fix the issues listed below, then check for accessibility issues again.</p>
                  <ul aria-label="Accessibility issues" className={styles.issues}>
                    {issues.map((i, n) => (
                      <li key={n}>
                        <strong>{i.title}</strong>
                        <div>{i.detail}</div>
                        <Button appearance="subtle" size="small" onClick={() => showIssue(i.el)}>
                          Show in message
                        </Button>
                      </li>
                    ))}
                  </ul>
                </>
              )}
            </DialogContent>
            <DialogActions>
              <Button appearance="primary" onClick={() => setDialog(null)}>
                Close
              </Button>
            </DialogActions>
          </DialogBody>
        </DialogSurface>
      </Dialog>
      <Dialog open={dialog === 'autoformat'} onOpenChange={(_, d) => !d.open && setDialog(null)}>
        <DialogSurface>
          <DialogBody>
            <DialogTitle>Auto format options</DialogTitle>
            <DialogContent>
              <div role="group" aria-label="Apply as you type">
                <Text weight="semibold" block>Apply as you type</Text>
                <Checkbox label="Automatically create bulleted list." checked={localAuto.autoBullets} onChange={(_, d) => saveLocalPrefs({ autoBullets: d.checked === true })} />
                <Checkbox label="Automatically create numbered list." checked={localAuto.autoNumbers} onChange={(_, d) => saveLocalPrefs({ autoNumbers: d.checked === true })} />
              </div>
              <div role="group" aria-label="Replace as you type" style={{ marginTop: 12 }}>
                <Text weight="semibold" block>Replace as you type</Text>
                <Checkbox label="Replace ordinal (1st) with superscript." checked={localAuto.autoOrdinals} onChange={(_, d) => saveLocalPrefs({ autoOrdinals: d.checked === true })} />
                <Checkbox label="Replace hyphens (--) with dash (&mdash;)." checked={localAuto.autoHyphens} onChange={(_, d) => saveLocalPrefs({ autoHyphens: d.checked === true })} />
                <Checkbox label="Replace fractions (1/2) with fraction characters (&frac12;)." checked={localAuto.autoFractions} onChange={(_, d) => saveLocalPrefs({ autoFractions: d.checked === true })} />
              </div>
            </DialogContent>
            <DialogActions>
              <Button appearance="primary" onClick={() => setDialog(null)}>
                Close
              </Button>
            </DialogActions>
          </DialogBody>
        </DialogSurface>
      </Dialog>
      <Dialog open={dialog === 'options'} onOpenChange={(_, d) => !d.open && setDialog(null)}>
        <DialogSurface>
          <DialogBody>
            <DialogTitle>Message options</DialogTitle>
            <DialogContent>
              <Field label="Importance">
                <Select aria-label="Importance" value={importance} onChange={(_, d) => setImportance(d.value as Importance)}>
                  <option value="low">Low</option>
                  <option value="normal">Normal</option>
                  <option value="high">High</option>
                </Select>
              </Field>
              <Field label="Sensitivity">
                <Select aria-label="Sensitivity" value={sensitivity} onChange={(_, d) => setOption({ sensitivity: d.value as Sensitivity })}>
                  {(['normal', 'personal', 'private', 'confidential'] as const).map((v) => (
                    <option key={v} value={v}>
                      {v[0].toUpperCase() + v.slice(1)}
                    </option>
                  ))}
                </Select>
              </Field>
              <Checkbox label="Request a delivery receipt" checked={deliveryReceipt} onChange={(_, d) => setOption({ deliveryReceipt: d.checked === true })} />
              <Checkbox label="Request a read receipt" checked={readReceipt} onChange={(_, d) => setOption({ readReceipt: d.checked === true })} />
              <Checkbox label="Show From" checked={showFrom} onChange={(_, d) => setShowFrom(d.checked === true)} />
            </DialogContent>
            <DialogActions>
              <Button appearance="primary" onClick={() => setDialog(null)}>
                Close
              </Button>
            </DialogActions>
          </DialogBody>
        </DialogSurface>
      </Dialog>
      {pasteBtn && <PasteOptionsButton x={pasteBtn.x} y={pasteBtn.y} current={pasteBtn.mode} onChoose={choosePaste} />}
      <TableDialog
        open={dialog === 'table'}
        onClose={() => setDialog(null)}
        onInsert={(r, c) => {
          setDialog(null);
          insertHtml(tableHtml(r, c));
        }}
      />
      <EmojiDialog
        open={dialog === 'emoji'}
        onClose={() => setDialog(null)}
        onPick={(emoji) => {
          setDialog(null);
          insertHtml(emoji);
        }}
      />
      <Dialog open={dialog === 'link'} onOpenChange={(_, d) => !d.open && setDialog(null)}>
        <DialogSurface>
          <form
            onSubmit={(e) => {
              e.preventDefault();
              applyLink();
            }}
          >
            <DialogBody>
              <DialogTitle>Insert link</DialogTitle>
              <DialogContent>
                <Field label="Display as">
                  <Input value={link.text} onChange={(_, d) => setLink((l) => ({ ...l, text: d.value }))} />
                </Field>
                <Field label="Web address (URL)" validationMessage={link.error || undefined}>
                  <Input autoFocus value={link.url} onChange={(_, d) => setLink((l) => ({ ...l, url: d.value, error: '' }))} />
                </Field>
              </DialogContent>
              <DialogActions>
                <Button appearance="primary" type="submit">
                  OK
                </Button>
                <Button appearance="secondary" onClick={() => setDialog(null)}>
                  Cancel
                </Button>
              </DialogActions>
            </DialogBody>
          </form>
        </DialogSurface>
      </Dialog>
    </main>
  );
}
