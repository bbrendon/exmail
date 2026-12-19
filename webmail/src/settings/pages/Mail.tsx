// Settings > Mail: Compose and reply, Rules, Junk email, Message handling; and Account > Automatic replies. (Message list,
// Reading pane, Folder pane and Forwarding are in MailExtra.tsx.)

import {
  Button,
  Checkbox,
  Dialog,
  DialogActions,
  DialogBody,
  DialogContent,
  DialogSurface,
  DialogTitle,
  Dropdown,
  Field,
  Input,
  Option,
  Radio,
  RadioGroup,
  Switch,
  Text,
  makeStyles,
  tokens,
} from '@fluentui/react-components';
import { Add20Regular, Delete20Regular, Dismiss16Regular, Edit20Regular } from '@fluentui/react-icons';
import { useCallback, useEffect, useMemo, useState } from 'react';
import { ApiError } from '../../api/client';
import { useApi } from '../../api/context';
import type { MailFolder } from '../../api/types';
import type { AutomaticRepliesSetting, MessageRule, RulePredicates, SettingsApi } from '../api';
import { takeRulePrefill } from '../rulePrefill';
import { HTML_SIZE_PT, invalidateComposePrefs } from '../compose';
import { ACTIONS, CONDITIONS, fromRows, rowComplete, toRows, type Row, type RowKind, type RuleRows } from '../format';
import { invalidateMailViewPrefs } from '../../mail/viewPrefs';
import { Hint, Page, RichText, SectionHeading, errorText, usePageState } from '../parts';

const useStyles = makeStyles({
  field: { maxWidth: '420px', marginBottom: '12px' },
  row: { display: 'flex', gap: '8px', alignItems: 'flex-end', flexWrap: 'wrap', marginBottom: '12px' },
  list: { listStyle: 'none', padding: 0, margin: '8px 0', maxWidth: '560px' },
  item: {
    display: 'flex',
    alignItems: 'center',
    gap: '8px',
    padding: '6px 8px',
    borderBottom: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}`,
  },
  grow: { flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis' },
  muted: { color: tokens.colorNeutralForeground3 },
  ruleRow: { display: 'flex', gap: '8px', alignItems: 'center', marginBottom: '8px', flexWrap: 'wrap' },
  ruleValue: { flex: 1, minWidth: '200px' },
  sample: { padding: '8px', border: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}`, borderRadius: tokens.borderRadiusMedium, maxWidth: '420px', marginTop: '8px' },
  dates: { display: 'flex', gap: '12px', flexWrap: 'wrap', marginLeft: '28px', marginBottom: '12px' },
});

// ------------------------------------------------------------------------------------------- Compose and reply

const FONTS = ['Aptos', 'Arial', 'Calibri', 'Cambria', 'Courier New', 'Georgia', 'Segoe UI', 'Tahoma', 'Times New Roman', 'Trebuchet MS', 'Verdana'];

export function ComposePage({ api }: { api: SettingsApi }) {
  const styles = useStyles();
  const state = usePageState(
    // The signature is edited in Account > Signatures (pages/Signatures.tsx), as in Outlook on the web.
    () => api.page('compose'),
    async (v) => {
      const font = await api.updatePage('compose', { fontName: v.fontName, fontSize: v.fontSize, fontColor: v.fontColor });
      invalidateComposePrefs();
      return font;
    },
  );
  const v = state.value;
  const fonts = v && !FONTS.includes(v.fontName) ? [v.fontName, ...FONTS] : FONTS;
  return (
    <Page title="Compose and reply" state={state}>
      {v && (
        <>
          <SectionHeading>Message format</SectionHeading>
          <Hint>Choose the default font of the messages you write.</Hint>
          <div className={styles.row}>
            <Field label="Font">
              <Dropdown value={v.fontName} selectedOptions={[v.fontName]} onOptionSelect={(_, d) => d.optionValue && state.set({ fontName: d.optionValue })} style={{ minWidth: 180 }}>
                {fonts.map((f) => (
                  <Option key={f} value={f}>
                    {f}
                  </Option>
                ))}
              </Dropdown>
            </Field>
            <Field label="Size">
              <Dropdown
                value={`${HTML_SIZE_PT[v.fontSize - 1] ?? v.fontSize} pt`}
                selectedOptions={[String(v.fontSize)]}
                onOptionSelect={(_, d) => d.optionValue && state.set({ fontSize: Number(d.optionValue) })}
                style={{ minWidth: 100 }}
              >
                {HTML_SIZE_PT.map((p, i) => (
                  <Option key={p} value={String(i + 1)}>{`${p} pt`}</Option>
                ))}
              </Dropdown>
            </Field>
            <Field label="Color">
              <input type="color" aria-label="Font color" value={/^#[0-9a-f]{6}$/i.test(v.fontColor) ? v.fontColor.toLowerCase() : '#000000'} onChange={(e) => state.set({ fontColor: e.target.value.toUpperCase() })} style={{ width: 48, height: 32 }} />
            </Field>
          </div>
          <div className={styles.sample} style={{ fontFamily: v.fontName, fontSize: `${HTML_SIZE_PT[v.fontSize - 1] ?? 12}pt`, color: v.fontColor }}>
            This is what your message will look like.
          </div>
        </>
      )}
    </Page>
  );
}

// ------------------------------------------------------------------------------------------- Automatic replies

/** `2026-12-13T09:00:00.0000000` as the value of a datetime-local input. */
function localInput(dt: string): string {
  return dt.slice(0, 16);
}

export function AutomaticRepliesPage({ api }: { api: SettingsApi }) {
  const styles = useStyles();
  const state = usePageState<AutomaticRepliesSetting>(
    async () => (await api.mailboxSettings()).automaticRepliesSetting,
    async (v) => (await api.updateMailboxSettings({ automaticRepliesSetting: v })).automaticRepliesSetting,
  );
  const v = state.value;
  const zone = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
  const on = v ? v.status !== 'disabled' : false;
  return (
    <Page title="Automatic replies" state={state}>
      {v && (
        <>
          <Switch label="Turn on automatic replies" checked={on} onChange={(_, d) => state.set({ status: d.checked ? 'alwaysEnabled' : 'disabled' })} />
          <div>
            <Checkbox label="Send replies only during a time period" disabled={!on} checked={v.status === 'scheduled'} onChange={(_, d) => state.set({ status: d.checked ? 'scheduled' : 'alwaysEnabled' })} />
          </div>
          {v.status === 'scheduled' && (
            <div className={styles.dates}>
              <Field label="Start time">
                <Input type="datetime-local" value={localInput(v.scheduledStartDateTime.dateTime)} onChange={(_, d) => state.set({ scheduledStartDateTime: { dateTime: `${d.value}:00`, timeZone: zone } })} />
              </Field>
              <Field label="End time">
                <Input type="datetime-local" value={localInput(v.scheduledEndDateTime.dateTime)} onChange={(_, d) => state.set({ scheduledEndDateTime: { dateTime: `${d.value}:00`, timeZone: zone } })} />
              </Field>
            </div>
          )}
          <SectionHeading>Send automatic replies inside your organization</SectionHeading>
          <RichText label="Automatic reply inside your organization" value={v.internalReplyMessage} resetKey={state.version} disabled={!on} onChange={(html) => state.set({ internalReplyMessage: html })} />
          <div style={{ marginTop: 12 }}>
            <Checkbox
              label="Send replies outside your organization"
              disabled={!on}
              checked={v.externalAudience !== 'none'}
              onChange={(_, d) => state.set({ externalAudience: d.checked ? 'all' : 'none' })}
            />
          </div>
          {v.externalAudience !== 'none' && (
            <>
              <div style={{ marginLeft: 28, marginBottom: 8 }}>
                <Checkbox
                  label="Send replies only to contacts"
                  disabled={!on}
                  checked={v.externalAudience === 'contactsOnly'}
                  onChange={(_, d) => state.set({ externalAudience: d.checked ? 'contactsOnly' : 'all' })}
                />
              </div>
              <RichText label="Automatic reply outside your organization" value={v.externalReplyMessage} resetKey={state.version} disabled={!on} onChange={(html) => state.set({ externalReplyMessage: html })} />
            </>
          )}
        </>
      )}
    </Page>
  );
}

// ------------------------------------------------------------------------------------------- Rules

function describe(rule: MessageRule, folders: MailFolder[]): string {
  const rows = toRows(rule.conditions, rule.actions);
  const part = (r: Row, kinds: RowKind[]) => {
    const k = kinds.find((x) => x.key === r.key);
    if (!k) return r.key;
    if (k.kind === 'flag') return k.label;
    return `${k.label} ${k.kind === 'folder' ? (folders.find((f) => f.id === r.text)?.displayName ?? '') : r.text}`.trim();
  };
  const c = rows.conditions.map((r) => part(r, CONDITIONS)).join(', ');
  const a = rows.actions.map((r) => part(r, ACTIONS)).join(', ');
  return [c && `If ${c}`, a && `then ${a}`].filter(Boolean).join(' ');
}

function useFolders(): MailFolder[] {
  const client = useApi();
  const [folders, setFolders] = useState<MailFolder[]>([]);
  useEffect(() => {
    let live = true;
    client.mailFolders().then((r) => live && setFolders(r.filter((f) => !f.isHidden)), () => undefined);
    return () => {
      live = false;
    };
  }, [client]);
  return folders;
}

/** Errors answered with 409: the mailbox holds an Outlook rules blob; saving replaces Outlook's client-only rules. */
function isBlobConflict(e: unknown): boolean {
  return e instanceof ApiError && e.status === 409;
}

export function RulesPage({ api }: { api: SettingsApi }) {
  const styles = useStyles();
  const [rules, setRules] = useState<MessageRule[]>();
  const [error, setError] = useState<string>();
  // "Create rule" of a message opens the editor with the sender and subject filled in (rulePrefill.ts).
  const [prefill] = useState(takeRulePrefill);
  const [editing, setEditing] = useState<MessageRule | 'new' | null>(prefill ? 'new' : null);
  const [confirm, setConfirm] = useState<{ run: (removeBlob: boolean) => Promise<void> } | null>(null);
  const folders = useFolders();
  const reload = useCallback(() => {
    api.rules().then(setRules, (e: unknown) => setError(errorText(e)));
  }, [api]);
  useEffect(reload, [reload]);

  const attempt = useCallback(
    async (run: (removeBlob: boolean) => Promise<void>) => {
      setError(undefined);
      try {
        await run(false);
        reload();
      } catch (e) {
        if (isBlobConflict(e)) setConfirm({ run });
        else setError(errorText(e));
        reload();
      }
    },
    [reload],
  );

  return (
    <Page title="Rules">
      <Hint>Create rules that tell Outlook how to handle incoming email messages. Rules run in the order shown.</Hint>
      {error && <Text style={{ color: tokens.colorPaletteRedForeground1, display: 'block', marginBottom: 8 }}>{error}</Text>}
      <Button icon={<Add20Regular />} onClick={() => setEditing('new')}>
        Add new rule
      </Button>
      {rules && rules.length === 0 && (
        <div style={{ marginTop: 12 }}>
          <Hint>You don't have any rules yet.</Hint>
        </div>
      )}
      <ul className={styles.list} aria-label="Rules">
        {rules?.map((r) => (
          <li key={r.id} className={styles.item}>
            <Switch
              aria-label={`Turn ${r.displayName} on or off`}
              checked={r.isEnabled}
              onChange={(_, d) => {
                // Shown at once; the reload after the save (or a failure) shows what is stored.
                setRules((list) => list?.map((x) => (x.id === r.id ? { ...x, isEnabled: d.checked } : x)));
                void attempt((b) => api.updateRule(r.id, { isEnabled: d.checked }, b).then(() => undefined));
              }}
            />
            <span className={styles.grow}>
              <Text weight="semibold" block>
                {r.displayName}
              </Text>
              <Text size={200} className={styles.muted} block truncate wrap={false}>
                {r.isReadOnly ? 'This rule was created in another version of Outlook and can only be turned on or off here.' : describe(r, folders)}
              </Text>
            </span>
            {!r.isReadOnly && <Button appearance="subtle" icon={<Edit20Regular />} aria-label={`Edit ${r.displayName}`} onClick={() => setEditing(r)} />}
            <Button appearance="subtle" icon={<Delete20Regular />} aria-label={`Delete ${r.displayName}`} onClick={() => void attempt((b) => api.deleteRule(r.id, b))} />
          </li>
        ))}
      </ul>
      {editing && (
        <RuleEditor
          rule={editing === 'new' ? null : editing}
          prefill={editing === 'new' ? prefill : undefined}
          folders={folders}
          onCancel={() => setEditing(null)}
          onSave={async (input) => {
            const r = editing === 'new' ? null : editing;
            await attempt(async (b) => {
              if (r) await api.updateRule(r.id, input, b);
              else await api.createRule(input, b);
              setEditing(null);
            });
          }}
        />
      )}
      <Dialog open={confirm !== null} onOpenChange={(_, d) => !d.open && setConfirm(null)}>
        <DialogSurface>
          <DialogBody>
            <DialogTitle>Rules created in Outlook</DialogTitle>
            <DialogContent>Your mailbox has rules that were created in Outlook. Saving this change will delete the rules that only Outlook can run. Do you want to continue?</DialogContent>
            <DialogActions>
              <Button
                appearance="primary"
                onClick={async () => {
                  const c = confirm;
                  setConfirm(null);
                  if (!c) return;
                  try {
                    await c.run(true);
                  } catch (e) {
                    setError(errorText(e));
                  }
                  reload();
                }}
              >
                Continue
              </Button>
              <Button
                onClick={() => {
                  setConfirm(null);
                  reload();
                }}
              >
                Cancel
              </Button>
            </DialogActions>
          </DialogBody>
        </DialogSurface>
      </Dialog>
    </Page>
  );
}

function RowEditor({ kinds, row, folders, onChange, onRemove, label }: { kinds: RowKind[]; row: Row; folders: MailFolder[]; onChange: (r: Row) => void; onRemove: () => void; label: string }) {
  const styles = useStyles();
  const kind = kinds.find((k) => k.key === row.key);
  const folderName = folders.find((f) => f.id === row.text)?.displayName ?? '';
  return (
    <div className={styles.ruleRow}>
      <Dropdown aria-label={label} placeholder="Select one" value={kind?.label ?? ''} selectedOptions={[row.key]} onOptionSelect={(_, d) => d.optionValue && onChange({ key: d.optionValue, text: '' })} style={{ minWidth: 220 }}>
        {kinds.map((k) => (
          <Option key={k.key} value={k.key}>
            {k.label}
          </Option>
        ))}
      </Dropdown>
      {kind && (kind.kind === 'addresses' || kind.kind === 'strings') && (
        <Input className={styles.ruleValue} aria-label={`${kind.label} value`} placeholder={kind.kind === 'addresses' ? 'Email addresses, separated by ;' : 'Words or phrases, separated by ;'} value={row.text} onChange={(_, d) => onChange({ ...row, text: d.value })} />
      )}
      {kind?.kind === 'importance' && (
        <Dropdown aria-label={`${kind.label} value`} value={row.text ? row.text[0].toUpperCase() + row.text.slice(1) : ''} selectedOptions={[row.text]} onOptionSelect={(_, d) => d.optionValue && onChange({ ...row, text: d.optionValue })}>
          <Option value="high">High</Option>
          <Option value="normal">Normal</Option>
          <Option value="low">Low</Option>
        </Dropdown>
      )}
      {kind?.kind === 'folder' && (
        <Dropdown aria-label={`${kind.label} folder`} placeholder="Select a folder" value={folderName} selectedOptions={[row.text]} onOptionSelect={(_, d) => d.optionValue && onChange({ ...row, text: d.optionValue })} style={{ minWidth: 200 }}>
          {folders.map((f) => (
            <Option key={f.id} value={f.id}>
              {f.displayName}
            </Option>
          ))}
        </Dropdown>
      )}
      <Button appearance="subtle" icon={<Dismiss16Regular />} aria-label="Remove" onClick={onRemove} />
    </div>
  );
}

function RuleEditor({ rule, prefill, folders, onCancel, onSave }: { rule: MessageRule | null; prefill?: { name: string; conditions: RulePredicates }; folders: MailFolder[]; onCancel: () => void; onSave: (input: { displayName: string; conditions: Record<string, unknown>; exceptions: Record<string, unknown>; actions: Record<string, unknown> }) => Promise<void> }) {
  const [name, setName] = useState(rule?.displayName ?? prefill?.name ?? '');
  const [rows, setRows] = useState<RuleRows>(() =>
    rule ? toRows(rule.conditions, rule.actions) : prefill ? { ...toRows(prefill.conditions, {}), actions: [{ key: '', text: '' }], stop: true } : { conditions: [{ key: '', text: '' }], actions: [{ key: '', text: '' }], stop: true, extraConditions: {}, extraActions: {} },
  );
  const [saving, setSaving] = useState(false);
  const actionsOk = rows.actions.some((r) => rowComplete(r, ACTIONS));
  const valid = name.trim() !== '' && actionsOk;
  const exceptions = useMemo(() => rule?.exceptions ?? {}, [rule]);
  const setList = (which: 'conditions' | 'actions', i: number, r: Row | null) =>
    setRows((x) => ({ ...x, [which]: r ? x[which].map((y, j) => (j === i ? r : y)) : x[which].filter((_, j) => j !== i) }));
  return (
    <Dialog open modalType="modal" onOpenChange={(_, d) => !d.open && onCancel()}>
      <DialogSurface style={{ maxWidth: 720 }}>
        <DialogBody>
          <DialogTitle>{rule ? 'Edit rule' : 'Add new rule'}</DialogTitle>
          <DialogContent>
            <Field label="Name your rule" required style={{ marginBottom: 12 }}>
              <Input value={name} onChange={(_, d) => setName(d.value)} maxLength={256} />
            </Field>
            <SectionHeading>Add a condition</SectionHeading>
            {rows.conditions.map((r, i) => (
              <RowEditor key={i} label="Condition" kinds={CONDITIONS} row={r} folders={folders} onChange={(n) => setList('conditions', i, n)} onRemove={() => setList('conditions', i, null)} />
            ))}
            <Button appearance="transparent" icon={<Add20Regular />} onClick={() => setRows((x) => ({ ...x, conditions: [...x.conditions, { key: '', text: '' }] }))}>
              Add another condition
            </Button>
            <SectionHeading>Add an action</SectionHeading>
            {rows.actions.map((r, i) => (
              <RowEditor key={i} label="Action" kinds={ACTIONS} row={r} folders={folders} onChange={(n) => setList('actions', i, n)} onRemove={() => setList('actions', i, null)} />
            ))}
            <Button appearance="transparent" icon={<Add20Regular />} onClick={() => setRows((x) => ({ ...x, actions: [...x.actions, { key: '', text: '' }] }))}>
              Add another action
            </Button>
            <div style={{ marginTop: 12 }}>
              <Checkbox label="Stop processing more rules" checked={rows.stop} onChange={(_, d) => setRows((x) => ({ ...x, stop: d.checked === true }))} />
            </div>
          </DialogContent>
          <DialogActions>
            <Button
              appearance="primary"
              disabled={!valid || saving}
              onClick={async () => {
                setSaving(true);
                const { conditions, actions } = fromRows(rows);
                await onSave({ displayName: name.trim(), conditions, exceptions, actions });
                setSaving(false);
              }}
            >
              Save
            </Button>
            <Button onClick={onCancel}>Discard</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}

// ------------------------------------------------------------------------------------------- Junk email

function SenderList({ title, hint, items, onChange }: { title: string; hint: string; items: string[]; onChange: (items: string[]) => void }) {
  const styles = useStyles();
  const [text, setText] = useState('');
  const add = () => {
    const v = text.trim().toLowerCase();
    if (!v || items.includes(v)) return;
    onChange([...items, v]);
    setText('');
  };
  return (
    <>
      <SectionHeading>{title}</SectionHeading>
      <Hint>{hint}</Hint>
      <div className={styles.row}>
        <Input aria-label={`Add to ${title}`} placeholder="Sender address or domain" value={text} onChange={(_, d) => setText(d.value)} onKeyDown={(e) => e.key === 'Enter' && add()} style={{ minWidth: 280 }} />
        <Button icon={<Add20Regular />} onClick={add} disabled={!text.trim()}>
          Add
        </Button>
      </div>
      {items.length > 0 && (
        <ul className={styles.list} aria-label={title}>
          {items.map((s) => (
            <li key={s} className={styles.item}>
              <span className={styles.grow}>{s}</span>
              <Button appearance="subtle" icon={<Delete20Regular />} aria-label={`Remove ${s}`} onClick={() => onChange(items.filter((x) => x !== s))} />
            </li>
          ))}
        </ul>
      )}
    </>
  );
}

export function JunkPage({ api }: { api: SettingsApi }) {
  const state = usePageState(
    () => api.page('junkEmail'),
    (v) => api.updatePage('junkEmail', v),
  );
  const v = state.value;
  return (
    <Page title="Junk email" state={state}>
      {v && (
        <>
          <SenderList title="Blocked senders and domains" hint="Messages from these senders or domains are moved to the Junk Email folder." items={v.blockedSendersAndDomains} onChange={(blockedSendersAndDomains) => state.set({ blockedSendersAndDomains })} />
          <SenderList title="Safe senders and domains" hint="Don't move email from these senders or domains to the Junk Email folder." items={v.trustedSendersAndDomains} onChange={(trustedSendersAndDomains) => state.set({ trustedSendersAndDomains })} />
          <SectionHeading>Filters</SectionHeading>
          <div>
            <Checkbox label="Trust email from my contacts" checked={v.contactsTrusted} onChange={(_, d) => state.set({ contactsTrusted: d.checked === true })} />
          </div>
          <div>
            <Checkbox label="Only trust email from addresses in my Safe senders and domains list" checked={v.trustedListsOnly} onChange={(_, d) => state.set({ trustedListsOnly: d.checked === true })} />
          </div>
        </>
      )}
    </Page>
  );
}

// ------------------------------------------------------------------------------------------- Message handling

export function MessageHandlingPage({ api }: { api: SettingsApi }) {
  const state = usePageState(
    async () => ({ readReceipts: (await api.page('messageHandling')).readReceipts }),
    async (v) => {
      const s = await api.updatePage('messageHandling', { readReceipts: v.readReceipts });
      invalidateMailViewPrefs();
      return { readReceipts: s.readReceipts };
    },
  );
  const v = state.value;
  return (
    <Page title="Message handling" state={state}>
      {v && (
        <>
          <SectionHeading id="read-receipts">Read receipts</SectionHeading>
          <RadioGroup aria-labelledby="read-receipts" value={v.readReceipts} onChange={(_, d) => state.set({ readReceipts: d.value as 'ask' | 'always' | 'never' })}>
            <Radio value="ask" label="Ask me before sending a response" />
            <Radio value="always" label="Always send a response" />
            <Radio value="never" label="Never send a response" />
          </RadioGroup>
        </>
      )}
    </Page>
  );
}
