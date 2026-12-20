// Settings > Mail: Compose, Rules, Junk email, Message handling; and Account > Automatic replies. (Message list,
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
  Menu,
  MenuItem,
  MenuList,
  MenuPopover,
  MenuTrigger,
  Option,
  Radio,
  RadioGroup,
  Select,
  Slider,
  Switch,
  Text,
  ToggleButton,
  Tooltip,
  makeStyles,
  tokens,
} from '@fluentui/react-components';
import { Add20Regular, Delete20Regular, Dismiss16Regular, Edit20Regular, ChevronDown12Regular, ChevronDown16Regular, Filter20Regular, TextBold20Regular, TextColor20Regular, TextItalic20Regular, TextUnderline20Regular } from '@fluentui/react-icons';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { ApiError } from '../../api/client';
import { useApi } from '../../api/context';
import type { MailFolder } from '../../api/types';
import type { AutomaticRepliesSetting, ComposeSettings, MessageHandlingSettings, MessageRule, RulePredicates, SettingsApi } from '../api';
import { saveLocalPrefs, useLocalPrefs, type PasteDefault } from '../local';
import { takeRulePrefill } from '../rulePrefill';
import { FONT_BOLD, FONT_ITALIC, FONT_UNDERLINE, HTML_SIZE_PT, invalidateComposePrefs } from '../compose';
import { ACTIONS, CONDITIONS, fromRows, rowComplete, toRows, type Row, type RowKind, type RuleRows } from '../format';
import { invalidateMailViewPrefs } from '../../mail/viewPrefs';
import { Hint, ListToolbar, Page, RichText, SectionHeading, SrHeading, errorText, usePageState } from '../parts';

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
  formatButton: { width: '40px', minWidth: '40px', height: '40px', fontWeight: tokens.fontWeightRegular },
  dates: { display: 'flex', gap: '12px', flexWrap: 'wrap', marginLeft: '28px', marginBottom: '12px' },
});

// ------------------------------------------------------------------------------------------- Compose and reply

const FONTS = ['Aptos', 'Arial', 'Calibri', 'Cambria', 'Courier New', 'Georgia', 'Segoe UI', 'Tahoma', 'Times New Roman', 'Trebuchet MS', 'Verdana'];

/**
 * 365's font boxes (live capture settings-mail-compose): the box has no icon; its drop-down arrow is a button of its own
 * (24x28, 12px arrow). It is not a tab stop here: the box is the control, the arrow only opens its list.
 */
function ChevronButton({ label, onClick }: { label: string; onClick: () => void }) {
  return (
    <button type="button" aria-label={label} tabIndex={-1} onMouseDown={(e) => e.preventDefault()} onClick={onClick} style={{ width: 24, height: 28, padding: 0, border: 0, background: 'transparent', color: 'inherit', fontSize: 12, display: 'inline-flex', alignItems: 'center', justifyContent: 'center' }}>
      <i style={{ display: 'inline-flex' }}><ChevronDown12Regular /></i>
    </button>
  );
}

/** Colours of the font colour menu: 365's names for the first row, the hex value for the others. */
const PALETTE = ['#000000', '#7F7F7F', '#FF0000', '#FFFF00', '#00B050', '#0070C0', '#7030A0', '#FFFFFF'];

type ComposeValue = ComposeSettings & { pasteFromEmail: PasteDefault; pasteFromApps: PasteDefault; pasteFromDocs: PasteDefault; replyAllDefault: boolean; commaSeparators: boolean; undoSendSeconds: number; alwaysShowBcc: boolean; alwaysShowFrom: boolean };

const PASTE_CHOICES: { value: PasteDefault; label: string }[] = [
  { value: 'source', label: 'Keep source formatting' },
  { value: 'merge', label: 'Merge formatting' },
  { value: 'text', label: 'Keep text only' },
];

/** The names 365's "Font color" button shows for the colours of its palette's first row (the rest show the hex value). */
const COLOR_NAMES: Record<string, string> = { '#000000': 'Black', '#FFFFFF': 'White', '#FF0000': 'Red', '#00B050': 'Green', '#0070C0': 'Blue', '#FFFF00': 'Yellow', '#7F7F7F': 'Gray' };

export function ComposePage({ api }: { api: SettingsApi }) {
  const styles = useStyles();
  const local = useLocalPrefs();
  const state = usePageState<ComposeValue>(
    // The signature is edited in Account > Signatures (pages/Signatures.tsx), as in Outlook on the web.
    async () => ({ ...(await api.page('compose')), pasteFromEmail: local.pasteFromEmail, pasteFromApps: local.pasteFromApps, pasteFromDocs: local.pasteFromDocs, replyAllDefault: local.replyAllDefault, commaSeparators: local.commaSeparators, undoSendSeconds: local.undoSendSeconds, alwaysShowBcc: local.alwaysShowBcc, alwaysShowFrom: local.alwaysShowFrom }),
    async (v) => {
      saveLocalPrefs({ pasteFromEmail: v.pasteFromEmail, pasteFromApps: v.pasteFromApps, pasteFromDocs: v.pasteFromDocs, replyAllDefault: v.replyAllDefault, commaSeparators: v.commaSeparators, undoSendSeconds: v.undoSendSeconds, alwaysShowBcc: v.alwaysShowBcc, alwaysShowFrom: v.alwaysShowFrom });
      const font = await api.updatePage('compose', { fontName: v.fontName, fontSize: v.fontSize, fontColor: v.fontColor, fontFlags: v.fontFlags, format: v.format });
      invalidateComposePrefs();
      return { ...font, pasteFromEmail: v.pasteFromEmail, pasteFromApps: v.pasteFromApps, pasteFromDocs: v.pasteFromDocs, replyAllDefault: v.replyAllDefault, commaSeparators: v.commaSeparators, undoSendSeconds: v.undoSendSeconds, alwaysShowBcc: v.alwaysShowBcc, alwaysShowFrom: v.alwaysShowFrom };
    },
  );
  const colorInput = useRef<HTMLInputElement>(null);
  const [open, setOpen] = useState<'font' | 'size' | null>(null);
  const v = state.value;
  const fonts = v && !FONTS.includes(v.fontName) ? [v.fontName, ...FONTS] : FONTS;
  const color = v && /^#[0-9a-f]{6}$/i.test(v.fontColor) ? v.fontColor.toUpperCase() : '#000000';
  const toggle = (flag: number) => v && state.set({ fontFlags: v.fontFlags ^ flag });
  const paste = (key: 'pasteFromEmail' | 'pasteFromApps' | 'pasteFromDocs', label: string) =>
    v && (
      <Dropdown aria-label={label} value={PASTE_CHOICES.find((c) => c.value === v[key])?.label ?? ''} selectedOptions={[v[key]]} onOptionSelect={(_, d) => d.optionValue && state.set({ [key]: d.optionValue as PasteDefault })} style={{ width: 395, minWidth: 395 }}>
        {PASTE_CHOICES.map((c) => (
          <Option key={c.value} value={c.value}>
            {c.label}
          </Option>
        ))}
      </Dropdown>
    );
  return (
    <Page title="Compose" state={state} auto>
      {v && (
        <>
          {/* 365 (live capture settings-mail-compose; mail.runtime.m `SbO_rb`, `fdhnR`, `Kgyfh`, `jX4nj`, `sEEIsd`, `iSOsFe`): "Message format"
              with the compose format and the default font, then "Cut, copy, and paste". The format and the font are Exchange's
              `DefaultFormat` and `DefaultFont*` (`MailboxMessageConfigurationSchema`); Reply or Reply all, Undo send and Recipient separators
              follow below; "Loop component display" and "Microsoft Edge Autofill" are cloud / browser features and are left out. */}
          <SectionHeading>Message format</SectionHeading>
          {/* 365 (`gKDiPe`, `QwFQd`, `olT9Bc`): "Always show Bcc" / "Always show From" open every new message with that field; the
              description line read from live 365 (2026-12-19), it is not in the saved bundles. */}
          <Hint>Choose whether to show the From and Bcc fields when composing a message.</Hint>
          <Checkbox label="Always show Bcc" checked={v.alwaysShowBcc} onChange={(_, d) => state.set({ alwaysShowBcc: d.checked === true })} />
          <Checkbox label="Always show From" checked={v.alwaysShowFrom} onChange={(_, d) => state.set({ alwaysShowFrom: d.checked === true })} />
          <div role="group" aria-label="Compose messages in format" style={{ display: 'flex', alignItems: 'center', gap: 8, margin: '8px 0 12px' }}>
            <span>Compose messages in</span>
            <Dropdown aria-label="Compose message format" value={v.format === 'plainText' ? 'Plain text' : 'HTML'} selectedOptions={[v.format]} onOptionSelect={(_, d) => d.optionValue && state.set({ format: d.optionValue as 'html' | 'plainText' })} style={{ minWidth: 123, width: 123 }}>
              <Option value="html">HTML</Option>
              <Option value="plainText">Plain text</Option>
            </Dropdown>
            <span>format</span>
          </div>
          <div className={styles.row}>
            <Dropdown aria-label="Font" expandIcon={null} open={open === 'font'} onOpenChange={(_, d) => setOpen(d.open ? 'font' : null)} button={{ style: { fontSize: 14, minHeight: 24, height: 24 } }} value={v.fontName} selectedOptions={[v.fontName]} onOptionSelect={(_, d) => d.optionValue && state.set({ fontName: d.optionValue })} style={{ minWidth: 222, width: 222, height: 24, minHeight: 24, fontSize: 14, padding: 0 }}>
              {fonts.map((f) => (
                <Option key={f} value={f}>
                  {f}
                </Option>
              ))}
            </Dropdown>
            <ChevronButton label="Font" onClick={() => setOpen((o) => (o === 'font' ? null : 'font'))} />
            <Dropdown aria-label="Font size" expandIcon={null} open={open === 'size'} onOpenChange={(_, d) => setOpen(d.open ? 'size' : null)} button={{ style: { fontSize: 14, minHeight: 24, height: 24 } }} value={String(HTML_SIZE_PT[v.fontSize - 1] ?? v.fontSize)} selectedOptions={[String(v.fontSize)]} onOptionSelect={(_, d) => d.optionValue && state.set({ fontSize: Number(d.optionValue) })} style={{ minWidth: 46, width: 46, height: 24, minHeight: 24, fontSize: 14, padding: 0 }}>
              {HTML_SIZE_PT.map((p, i) => (
                <Option key={p} value={String(i + 1)} text={String(p)}>{`${p}`}</Option>
              ))}
            </Dropdown>
            <ChevronButton label="Font size" onClick={() => setOpen((o) => (o === 'size' ? null : 'size'))} />
            <ToggleButton aria-label="Bold" className={styles.formatButton} appearance="subtle" icon={<TextBold20Regular />} checked={(v.fontFlags & FONT_BOLD) !== 0} onClick={() => toggle(FONT_BOLD)} />
            <ToggleButton aria-label="Italic" className={styles.formatButton} appearance="subtle" icon={<TextItalic20Regular />} checked={(v.fontFlags & FONT_ITALIC) !== 0} onClick={() => toggle(FONT_ITALIC)} />
            <ToggleButton aria-label="Underline" className={styles.formatButton} appearance="subtle" icon={<TextUnderline20Regular />} checked={(v.fontFlags & FONT_UNDERLINE) !== 0} onClick={() => toggle(FONT_UNDERLINE)} />
            {/* 365 (live capture settings-mail-compose): "Font color" is a menu button (haspopup) with a chevron, weight 600. */}
            <Menu>
              <MenuTrigger disableButtonEnhancement>
                <Button className={styles.formatButton} style={{ minWidth: 58, width: 58, padding: '0 0 0 11px', justifyContent: 'flex-start', gap: 4, fontWeight: 600 }} appearance="subtle" aria-haspopup="true" aria-label={`Font color${COLOR_NAMES[color] ?? color}`} icon={<TextColor20Regular style={{ color }} />}>
                  <ChevronDown16Regular style={{ width: 14, height: 14, flexShrink: 0, position: 'relative', top: 2, marginLeft: -7 }} />
                </Button>
              </MenuTrigger>
              <MenuPopover>
                <MenuList aria-label="Font color">
                  {PALETTE.map((c) => (
                    <MenuItem key={c} icon={<span aria-hidden style={{ width: 16, height: 16, borderRadius: 2, backgroundColor: c, border: '1px solid #8a8a8a', display: 'inline-block' }} />} onClick={() => state.set({ fontColor: c })}>
                      {COLOR_NAMES[c] ?? c}
                    </MenuItem>
                  ))}
                  <MenuItem onClick={() => colorInput.current?.click()}>More colors...</MenuItem>
                </MenuList>
              </MenuPopover>
            </Menu>
            <input ref={colorInput} type="color" tabIndex={-1} aria-hidden value={color.toLowerCase()} onChange={(e) => state.set({ fontColor: e.target.value.toUpperCase() })} style={{ position: 'absolute', width: 0, height: 0, opacity: 0, pointerEvents: 'none' }} />
          </div>
          <div
            className={styles.sample}
            style={{ fontFamily: v.fontName, fontSize: `${HTML_SIZE_PT[v.fontSize - 1] ?? 12}pt`, color, fontWeight: v.fontFlags & FONT_BOLD ? 700 : 400, fontStyle: v.fontFlags & FONT_ITALIC ? 'italic' : 'normal', textDecoration: v.fontFlags & FONT_UNDERLINE ? 'underline' : 'none' }}
          >
            Messages you write will look like this by default.
          </div>
          <Hint>You can also change the format of your messages in the new message window.</Hint>
          <SectionHeading>Cut, copy, and paste</SectionHeading>
          <Hint>Choose how content from different apps is pasted when writing an email.</Hint>
          <div className={styles.field}>{paste('pasteFromEmail', 'Pasting from emails and calendar')}</div>
          <div className={styles.field}>{paste('pasteFromApps', 'Pasting from other apps')}</div>
          <div className={styles.field}>{paste('pasteFromDocs', 'Pasting from documents')}</div>
          {/* 365 (OptionsView `m8` key "reply": `afLx0c`, `ofdTF`, `fD6Nec`, `cQQbZ`; `IsReplyAllTheDefaultResponse`): the default response of the reading pane.
              Exchange SE has no such mailbox setting, so it is kept in this browser (settings/local.ts). Loop component display is cloud only. */}
          <SectionHeading id="reply-default">Reply or Reply all</SectionHeading>
          <Hint>Choose your default response when you reply from the reading pane.</Hint>
          <RadioGroup aria-labelledby="reply-default" value={v.replyAllDefault ? 'replyAll' : 'reply'} onChange={(_, d) => state.set({ replyAllDefault: d.value === 'replyAll' })}>
            <Radio value="reply" label="Reply" />
            <Radio value="replyAll" label="Reply all" />
          </RadioGroup>
          {/* 365 ("Undo send" `kne2Ke`, `WwWpx`, `c8XK_`, `IyuBFc`, `ov_pp`; the component itself is a chunk that was not saved): a delay of 1 to 30 seconds. */}
          <SectionHeading id="undo-send">Undo send</SectionHeading>
          <Hint>Give yourself a few extra seconds to catch mistakes before an email is really sent.</Hint>
          <Hint>Choose how long you can select Undo after you send an email.</Hint>
          <div style={{ display: 'flex', alignItems: 'center', gap: 12 }}>
            <Slider aria-label="Undo send" aria-valuetext={`${v.undoSendSeconds} seconds`} min={0} max={30} step={5} value={v.undoSendSeconds} onChange={(_, d) => state.set({ undoSendSeconds: Math.min(30, Math.max(0, d.value)) })} style={{ width: 431, minWidth: 431 }} />
            <span data-testid="undo-send-value">{`${v.undoSendSeconds} seconds`}</span>
          </div>
          {v.undoSendSeconds > 10 && <Hint>Choosing a delay longer than 10 seconds may result in the email not being sent due to network issues, the app closing, or the computer shutting down.</Hint>}
          {/* 365 (`AnINz`, `_CYEu`, `EHGJpc`): semicolons separate recipients by default; this lets a comma do it too. */}
          <SectionHeading id="recipient-separators">Recipient separators</SectionHeading>
          <Hint>Semicolons are used to separate recipients by default.</Hint>
          <Checkbox label="Also use commas as recipient separators" checked={v.commaSeparators} onChange={(_, d) => state.set({ commaSeparators: d.checked === true })} />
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
  const [ruleQuery, setRuleQuery] = useState('');
  const [onlyOn, setOnlyOn] = useState(false);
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
      <ListToolbar label="Search rules" value={ruleQuery} onChange={setRuleQuery}>
        <Tooltip content="Filter rules" relationship="label">
          <ToggleButton icon={<Filter20Regular />} checked={onlyOn} onClick={() => setOnlyOn((v) => !v)} />
        </Tooltip>
        <Button style={{ paddingInline: 22 }} icon={<Add20Regular />} onClick={() => setEditing('new')}>
          Add rule
        </Button>
      </ListToolbar>
      <SrHeading>Inbox rules list</SrHeading>
      {rules && rules.length === 0 && (
        <div style={{ marginTop: 12 }}>
          <Hint>You don't have any rules yet.</Hint>
        </div>
      )}
      <ul className={styles.list} aria-label="Rules">
        {rules?.filter((r) => (!onlyOn || r.isEnabled) && r.displayName.toLowerCase().includes(ruleQuery.trim().toLowerCase())).map((r) => (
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

function SenderList({ title, hint, addLabel, items, onChange }: { title: string; hint: string; addLabel: string; items: string[]; onChange: (items: string[]) => void }) {
  const styles = useStyles();
  const [text, setText] = useState('');
  const [adding, setAdding] = useState(false);
  const add = () => {
    const v = text.trim().toLowerCase();
    if (v && !items.includes(v)) onChange([...items, v]);
    setText('');
    setAdding(false);
  };
  return (
    <>
      <Text weight="semibold" block style={{ marginTop: 12 }}>
        {title}
      </Text>
      <Hint>{hint}</Hint>
      {/* 365 (live capture settings-mail-junk-email): a button ("Add safe sender") that opens the input row, not a box that is always there. */}
      {adding ? (
        <div className={styles.row}>
          <Input aria-label={`Add to ${title}`} placeholder="Sender address or domain" value={text} autoFocus onChange={(_, d) => setText(d.value)} onKeyDown={(e) => (e.key === 'Enter' ? add() : e.key === 'Escape' && (e.stopPropagation(), setText(''), setAdding(false)))} style={{ minWidth: 280 }} />
          <Button icon={<Add20Regular />} onClick={add} disabled={!text.trim()}>
            Add
          </Button>
          <Button onClick={() => { setText(''); setAdding(false); }}>Cancel</Button>
        </div>
      ) : (
        <Button appearance="subtle" icon={<Add20Regular />} style={{ fontWeight: 600, marginBottom: 8 }} onClick={() => setAdding(true)}>
          {addLabel}
        </Button>
      )}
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
    <Page title="Junk email" state={state} saveAlwaysEnabled>
      {v && (
        <>
          {/* 365 (live capture settings-mail-junk-email): Incoming mail handling, External content visibility `EPCiEd`, Security options
              `ZW5cae`, Senders. External content is OWA's `blockexternalcontent`; the Security option (Safe Links, the cloud's) is not built. */}
          <SectionHeading>Incoming mail handling</SectionHeading>
          <div>
            <Checkbox label="Only trust email from addresses in my Safe senders and domains list" checked={v.trustedListsOnly} onChange={(_, d) => state.set({ trustedListsOnly: d.checked === true })} />
          </div>
          <SectionHeading id="external-content">External content visibility</SectionHeading>
          <Hint>Choose how external content in emails should be displayed.</Hint>
          <RadioGroup aria-labelledby="external-content" value={v.blockExternalContent ? 'block' : 'show'} onChange={(_, d) => state.set({ blockExternalContent: d.value === 'block' })}>
            <Radio value="block" label="Block pictures from the web in messages" />
            <Radio value="show" label="Always show pictures from the web in messages" />
          </RadioGroup>
          <SectionHeading id="security-options">Security options</SectionHeading>
          <Checkbox label="Trust email from my contacts" checked={v.contactsTrusted} onChange={(_, d) => state.set({ contactsTrusted: d.checked === true })} />
          <SectionHeading>Senders</SectionHeading>
          <SenderList title="Safe senders and domains" hint="Don't move email from these senders or domains to the Junk Email folder." addLabel="Add safe sender" items={v.trustedSendersAndDomains} onChange={(trustedSendersAndDomains) => state.set({ trustedSendersAndDomains })} />
          <SenderList title="Blocked senders and domains" hint="Messages from these senders or domains are moved to the Junk Email folder." addLabel="Add blocked sender" items={v.blockedSendersAndDomains} onChange={(blockedSendersAndDomains) => state.set({ blockedSendersAndDomains })} />
        </>
      )}
    </Page>
  );
}

// ------------------------------------------------------------------------------------------- Message handling

export function MessageHandlingPage({ api }: { api: SettingsApi }) {
  const local = useLocalPrefs();
  type V = Pick<MessageHandlingSettings, 'readReceipts' | 'markAsRead' | 'markAsReadDelaySeconds' | 'afterMoveOrDelete'> & { actionConfirmations: boolean };
  const pick = (s: MessageHandlingSettings, actionConfirmations: boolean): V => ({ readReceipts: s.readReceipts, markAsRead: s.markAsRead, markAsReadDelaySeconds: s.markAsReadDelaySeconds, afterMoveOrDelete: s.afterMoveOrDelete, actionConfirmations });
  const state = usePageState<V>(
    async () => pick(await api.page('messageHandling'), local.actionConfirmations),
    async (v) => {
      saveLocalPrefs({ actionConfirmations: v.actionConfirmations });
      const s = await api.updatePage('messageHandling', { readReceipts: v.readReceipts, markAsRead: v.markAsRead, markAsReadDelaySeconds: v.markAsReadDelaySeconds, afterMoveOrDelete: v.afterMoveOrDelete });
      invalidateMailViewPrefs();
      return pick(s, v.actionConfirmations);
    },
  );
  const v = state.value;
  return (
    <Page title="Message handling" state={state} auto>
      {v && (
        <>
          {/* 365 (live capture settings-mail-message-handling): Message options `xExsdc`, Mark as read, Read receipts, Action confirmations
              `cVntQc`, Translation (the cloud's: not built). The choice after a move or delete is Exchange's `AfterMoveOrDeleteBehavior`. */}
          <SectionHeading id="message-options">Message options</SectionHeading>
          <Hint>When I move or delete a message in the reading pane:</Hint>
          <RadioGroup aria-labelledby="message-options" value={v.afterMoveOrDelete} onChange={(_, d) => state.set({ afterMoveOrDelete: d.value as 'previous' | 'next' | 'returnToView' })}>
            <Radio value="next" label="Open the next item" />
            <Radio value="previous" label="Open the previous item" />
            <Radio value="returnToView" label="Return to the message list" />
          </RadioGroup>
          {/* 365: "Mark as read" with the seconds to wait (a combobox that is off unless the delay choice is on); moved here from Reading Pane. */}
          <SectionHeading id="mark-read">Mark as read</SectionHeading>
          <RadioGroup aria-labelledby="mark-read" value={v.markAsRead} onChange={(_, d) => state.set({ markAsRead: d.value as 'delayed' | 'onSelectionChange' | 'never' })}>
            <Radio value="onSelectionChange" label="Mark as read when the selection changes" />
            <Radio value="delayed" label="Mark displayed items as read after the item is displayed for" />
            <Radio value="never" label="Don't automatically mark items as read" />
          </RadioGroup>
          <div style={{ marginLeft: 28, marginBottom: 12 }}>
            <Select size="small" aria-label="Seconds to wait before marking item as read" disabled={v.markAsRead !== 'delayed'} value={String(v.markAsReadDelaySeconds)} onChange={(_, d) => state.set({ markAsReadDelaySeconds: Number(d.value) })} style={{ width: 80, height: 24, fontSize: 12 }}>
              {Array.from({ length: 31 }, (_, i) => (
                <option key={i} value={String(i)}>
                  {i}
                </option>
              ))}
            </Select>
          </div>
          <SectionHeading id="read-receipts">Read receipts</SectionHeading>
          <RadioGroup aria-labelledby="read-receipts" value={v.readReceipts} onChange={(_, d) => state.set({ readReceipts: d.value as 'ask' | 'always' | 'never' })}>
            <Radio value="ask" label="Ask me before sending a response" />
            <Radio value="always" label="Always send a response" />
            <Radio value="never" label="Never send a response" />
          </RadioGroup>
          <SectionHeading id="action-confirmations">Action confirmations</SectionHeading>
          <Hint>When I move, delete, or archive a message</Hint>
          <Checkbox label="Confirm that the action was successful" checked={v.actionConfirmations} onChange={(_, d) => state.set({ actionConfirmations: d.checked === true })} />
        </>
      )}
    </Page>
  );
}
