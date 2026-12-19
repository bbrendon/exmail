// Message commands 365 has beyond the basics (analysis/95-webmail.md §7.13): Copy to a folder, Rules (move messages from
// the sender, Create rule), Block sender (the junk settings' blocked senders list), Download as EML / headers, Find
// related (search), View message details / source / open in a new window. 365 source: owamail mail runtime locale
// strings "Copy to", "Create rule", "Block sender", "Never block sender", "Download as EML", "Download headers",
// "Find related", "Messages from this sender", "Messages in this conversation", "View message details",
// "View message source", "Open in new window". The calls are exmail's own API (crates/ex-webmail: messages copy, $value,
// the junkEmail settings page, messageRules).

import { Button, Dialog, DialogActions, DialogBody, DialogContent, DialogSurface, DialogTitle, Text, makeStyles, tokens } from '@fluentui/react-components';
import { useCallback, useMemo, useRef, useState, type ReactElement } from 'react';
import { useLocation, useNavigate } from 'react-router-dom';
import type { ApiClient } from '../api/client';
import { useApi } from '../api/context';
import type { Message, MessageSummary } from '../api/types';
import { SettingsApi } from '../settings/api';
import { useSettings } from '../settings/context';
import { FONT_FAMILY } from '../theme';
import type { MessageAutomation } from './automation/MessageAutomation';
import { topicOf } from './conversations';
import { formatFullDate, senderName } from './messageList';
import { printDocument } from './print';
import { folderPathOf } from './search/MailSearchBox';
import { searchToUrl } from './search/kql';

/** What the message menus call for the commands above. All take the message(s) they act on. */
export interface MessageExtras {
  onCopy: (ids: string[], folderId: string) => void;
  /** Block sender (`true`) / Never block sender (`false`). */
  onBlock: (ms: MessageSummary[], block: boolean) => void;
  onDownload: (m: MessageSummary) => void;
  onDownloadHeaders: (m: MessageSummary) => void;
  onFindRelated: (m: MessageSummary, by: 'sender' | 'conversation') => void;
  onViewDetails: (m: MessageSummary) => void;
  onViewSource: (m: MessageSummary) => void;
  onOpenWindow: (m: MessageSummary) => void;
  /** Rules > "Always move messages from <sender>" to a folder. */
  onRuleMove: (m: MessageSummary, folderId: string, folderName: string) => void;
  /** Rules > Create rule (the Rules page of the settings). */
  onCreateRule: () => void;
  /** Sweep, Quick steps, the Flag submenu and Create rule from a message (automation/useAutomation.tsx). */
  automation?: MessageAutomation;
}

const MAX_HEADER_BYTES = 64 * 1024;

/** The header block of a raw message (up to the first empty line), unfolded one header per line. */
export function headerBlock(raw: string): string[] {
  const end = raw.search(/\r?\n\r?\n/);
  const head = (end < 0 ? raw : raw.slice(0, end)).slice(0, MAX_HEADER_BYTES);
  return head.replace(/\r?\n[ \t]+/g, ' ').split(/\r?\n/).filter((l) => l.length > 0);
}

/** The sender's address of a message, lower-cased, or undefined. */
export function senderAddress(m: MessageSummary): string | undefined {
  return m.from?.emailAddress.address?.trim().toLowerCase() || undefined;
}

/** Adds (or removes) an address on the blocked senders list; the list is kept without duplicates. */
export function withBlocked(list: string[], address: string, block: boolean): string[] {
  const a = address.toLowerCase();
  const rest = list.filter((x) => x.toLowerCase() !== a);
  return block ? [...rest, a] : rest;
}

/** The search of Find related. */
export function relatedQuery(m: MessageSummary, by: 'sender' | 'conversation'): string | undefined {
  if (by === 'sender') {
    const a = senderAddress(m);
    return a ? `from:${a}` : undefined;
  }
  const t = topicOf(m.subject).replace(/["\\]/g, ' ').replace(/\s+/g, ' ').trim();
  return t ? `subject:"${t}"` : undefined;
}

async function rawOf(api: ApiClient, id: string): Promise<string> {
  const r = await fetch(api.url(`/me/messages/${encodeURIComponent(id)}/$value`), { credentials: 'same-origin' });
  if (!r.ok) throw new Error('The message could not be read.');
  return r.text();
}

function saveBlob(blob: Blob, name: string) {
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = name;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}

const useStyles = makeStyles({
  status: {
    position: 'fixed',
    left: '50%',
    bottom: '24px',
    transform: 'translateX(-50%)',
    zIndex: 1000,
    padding: '8px 16px',
    borderRadius: tokens.borderRadiusMedium,
    backgroundColor: tokens.colorNeutralBackground1,
    boxShadow: tokens.shadow16,
    border: `1px solid ${tokens.colorNeutralStroke2}`,
  },
  surface: { maxWidth: '760px', width: '90vw' },
  pre: { margin: 0, maxHeight: '60vh', overflow: 'auto', whiteSpace: 'pre-wrap', overflowWrap: 'anywhere', fontFamily: tokens.fontFamilyMonospace, fontSize: tokens.fontSizeBase200 },
  dl: { display: 'grid', gridTemplateColumns: 'max-content 1fr', columnGap: '16px', rowGap: '4px', margin: 0, maxHeight: '60vh', overflow: 'auto' },
  dt: { fontWeight: tokens.fontWeightSemibold },
  dd: { margin: 0, overflowWrap: 'anywhere' },
});

type Viewer = { kind: 'details'; m: MessageSummary; lines?: string[]; error?: string } | { kind: 'source'; m: MessageSummary; raw?: string; error?: string };

/** The commands and the dialogs they open (`ui`, rendered once by the mail view). */
export function useMessageExtras(opts: { refresh: () => void; onCopied?: () => void }): { extras: MessageExtras; ui: ReactElement } {
  const api = useApi();
  const settings = useSettings();
  const navigate = useNavigate();
  const location = useLocation();
  const styles = useStyles();
  const [viewer, setViewer] = useState<Viewer | null>(null);
  const [notice, setNotice] = useState<string>();
  const timer = useRef<number>();
  const tell = useCallback((text: string) => {
    setNotice(text);
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => setNotice(undefined), 4000);
  }, []);
  const { refresh, onCopied } = opts;

  const extras = useMemo<MessageExtras>(
    () => ({
      onCopy: (ids, folderId) => {
        void Promise.all(ids.map((id) => api.request(`/me/messages/${encodeURIComponent(id)}/copy`, { method: 'POST', body: { destinationId: folderId } }))).then(
          () => {
            tell(ids.length === 1 ? 'Message copied' : `${ids.length} messages copied`);
            onCopied?.();
          },
          () => tell("Couldn't copy to the folder"),
        );
      },
      onBlock: (ms, block) => {
        const addresses = [...new Set(ms.map(senderAddress).filter((a): a is string => !!a))];
        if (addresses.length === 0) return;
        const s = new SettingsApi(api);
        void s
          .page('junkEmail')
          .then((j) => s.updatePage('junkEmail', { blockedSendersAndDomains: addresses.reduce((l, a) => withBlocked(l, a, block), j.blockedSendersAndDomains) }))
          .then(
            () => tell(block ? 'Sender blocked' : 'Sender unblocked'),
            () => tell(block ? "Couldn't block sender" : "Couldn't unblock sender"),
          );
      },
      onDownload: (m) => {
        void fetch(api.url(`/me/messages/${encodeURIComponent(m.id)}/$value`), { credentials: 'same-origin' })
          .then((r) => (r.ok ? r.blob() : Promise.reject(new Error('download'))))
          .then(
            (b) => saveBlob(b, `${(m.subject || 'message').replace(/[\\/:*?"<>|\u0000-\u001f]/g, '').trim().slice(0, 80) || 'message'}.eml`),
            () => tell("The file couldn't be downloaded"),
          );
      },
      onDownloadHeaders: (m) => {
        void rawOf(api, m.id).then(
          (raw) => saveBlob(new Blob([headerBlock(raw).join('\r\n') + '\r\n'], { type: 'text/plain' }), 'headers.txt'),
          () => tell("The file couldn't be downloaded"),
        );
      },
      onFindRelated: (m, by) => {
        const q = relatedQuery(m, by);
        if (q) navigate({ pathname: folderPathOf(location.pathname), search: searchToUrl({ query: q, scope: 'all' }) });
      },
      onViewDetails: (m) => {
        setViewer({ kind: 'details', m });
        void rawOf(api, m.id).then(
          (raw) => setViewer((v) => (v?.kind === 'details' && v.m.id === m.id ? { ...v, lines: headerBlock(raw) } : v)),
          () => setViewer((v) => (v?.kind === 'details' && v.m.id === m.id ? { ...v, error: "Couldn't load message details. Try opening the email." } : v)),
        );
      },
      onViewSource: (m) => {
        setViewer({ kind: 'source', m });
        void rawOf(api, m.id).then(
          (raw) => setViewer((v) => (v?.kind === 'source' && v.m.id === m.id ? { ...v, raw: raw.slice(0, 1024 * 1024) } : v)),
          () => setViewer((v) => (v?.kind === 'source' && v.m.id === m.id ? { ...v, error: 'The message could not be read.' } : v)),
        );
      },
      onOpenWindow: (m) => {
        // A read-only copy of the message in its own window (the print layout; no script runs in it).
        void api.message(m.id).then((full: Message) => {
          const url = URL.createObjectURL(new Blob([printDocument(full, FONT_FAMILY)], { type: 'text/html' }));
          window.open(url, '_blank', 'noopener,width=900,height=700');
          setTimeout(() => URL.revokeObjectURL(url), 60_000);
        }, () => tell("The message couldn't be opened"));
      },
      onRuleMove: (m, folderId, folderName) => {
        const a = senderAddress(m);
        if (!a) return;
        void new SettingsApi(api)
          .createRule({ displayName: `Move messages from ${a}`, conditions: { fromAddresses: [{ emailAddress: { name: m.from?.emailAddress.name || a, address: a } }] }, exceptions: {}, actions: { moveToFolder: folderId } })
          .then(
            () => {
              tell(`Rule created: messages from ${a} go to ${folderName}`);
              refresh();
            },
            () => tell("Couldn't create rule"),
          );
      },
      onCreateRule: () => settings?.open('mail/rules'),
    }),
    [api, tell, navigate, location.pathname, settings, refresh, onCopied],
  );

  const v = viewer;
  const ui = (
    <>
      {notice && (
        <div className={styles.status} role="status" data-testid="message-notice">
          <Text>{notice}</Text>
        </div>
      )}
      <Dialog open={!!v} onOpenChange={(_, d) => !d.open && setViewer(null)}>
        <DialogSurface className={styles.surface} data-testid={v?.kind === 'source' ? 'message-source' : 'message-details'}>
          <DialogBody>
            <DialogTitle>{v?.kind === 'source' ? 'Message source' : 'Message details'}</DialogTitle>
            <DialogContent>
              {v?.error ? (
                <Text>{v.error}</Text>
              ) : v?.kind === 'source' ? (
                <pre className={styles.pre}>{v.raw ?? 'Loading...'}</pre>
              ) : v ? (
                <dl className={styles.dl}>
                  <dt className={styles.dt}>Subject</dt>
                  <dd className={styles.dd}>{v.m.subject}</dd>
                  <dt className={styles.dt}>From</dt>
                  <dd className={styles.dd}>{v.m.from ? `${senderName(v.m)} <${v.m.from.emailAddress.address}>` : ''}</dd>
                  <dt className={styles.dt}>Received</dt>
                  <dd className={styles.dd}>{formatFullDate(new Date(v.m.receivedDateTime))}</dd>
                  {(v.lines ?? []).map((l, i) => {
                    const c = l.indexOf(':');
                    return c < 0 ? null : (
                      <div key={i} style={{ display: 'contents' }}>
                        <dt className={styles.dt}>{l.slice(0, c)}</dt>
                        <dd className={styles.dd}>{l.slice(c + 1).trim()}</dd>
                      </div>
                    );
                  })}
                </dl>
              ) : null}
            </DialogContent>
            <DialogActions>
              {v?.kind === 'source' && v.raw !== undefined && (
                <Button appearance="secondary" onClick={() => extras.onDownload(v.m)}>
                  Download
                </Button>
              )}
              <Button appearance="primary" onClick={() => setViewer(null)}>
                Close
              </Button>
            </DialogActions>
          </DialogBody>
        </DialogSurface>
      </Dialog>
    </>
  );
  return { extras, ui };
}
