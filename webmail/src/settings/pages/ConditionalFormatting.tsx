// Settings > Mail > Conditional formatting ("Create conditional formatting rules to personalize colors of your incoming
// messages." `$fTdPd`, "You don't have any conditional formatting rules yet." `tfhcMb`, "Your conditional formatting rules
// for:" `Ypvjte`). The rules colour the message list's rows (mail/automation/rowFormat.ts); kept by
// crates/ex-webmail/src/viewconfig.rs.

import { Button, Checkbox, Dialog, DialogActions, DialogBody, DialogContent, DialogSurface, DialogTitle, Field, Input, Switch, Text, makeStyles, tokens } from '@fluentui/react-components';
import { Add20Regular, ArrowDown20Regular, ArrowUp20Regular, Delete20Regular, Edit20Regular } from '@fluentui/react-icons';
import { useState } from 'react';
import { newId, useFormattingDoc } from '../../mail/automation/docs';
import type { FormatRule } from '../../mail/automation/types';
import { Hint, Page, errorText } from '../parts';

const MAX_RULES = 100;
const COLORS = ['#c50f1f', '#d83b01', '#986f0b', '#107c10', '#0f6cbd', '#5c2e91', '#8e562e', '#505050'];

const useStyles = makeStyles({
  list: { listStyleType: 'none', margin: '12px 0 0', padding: 0 },
  item: { display: 'flex', alignItems: 'center', columnGap: '4px', padding: '8px 0', borderBottom: `1px solid ${tokens.colorNeutralStroke2}` },
  grow: { flex: 1, minWidth: 0 },
  muted: { color: tokens.colorNeutralForeground3 },
  swatches: { display: 'flex', columnGap: '6px', marginTop: '4px' },
  swatch: { width: '24px', height: '24px', borderRadius: '50%', border: '2px solid transparent', cursor: 'pointer', padding: 0 },
});

export function describeFormat(r: FormatRule): string {
  const parts = [
    r.from && `from contains "${r.from}"`,
    r.subject && `subject contains "${r.subject}"`,
    r.to && `to contains "${r.to}"`,
    r.unread && 'unread',
    r.hasAttachments && 'has attachments',
    r.importanceHigh && 'high importance',
    r.flagged && 'flagged',
  ].filter(Boolean);
  return parts.length ? `If ${parts.join(' and ')}` : 'No condition';
}

const blank = (): FormatRule => ({ id: newId(), name: '', enabled: true, color: COLORS[0] });

export function ConditionalFormattingPage() {
  const styles = useStyles();
  const { doc, loaded, save } = useFormattingDoc();
  const [editing, setEditing] = useState<{ rule: FormatRule; isNew: boolean } | null>(null);
  const [error, setError] = useState<string>();
  const [q, setQ] = useState('');
  const rules = doc.rules;
  const put = (next: FormatRule[]) => save({ rules: next }).then(() => setError(undefined), (e: unknown) => setError(errorText(e)));
  const move = (i: number, d: number) => {
    const next = [...rules];
    [next[i], next[i + d]] = [next[i + d], next[i]];
    void put(next);
  };
  return (
    <Page title="Conditional formatting" noFooter>
      <Hint>Create conditional formatting rules to personalize colors of your incoming messages. The first rule that matches a message colors it.</Hint>
      {error && <Text style={{ color: tokens.colorPaletteRedForeground1, display: 'block', marginTop: 8 }}>{error}</Text>}
      <div style={{ marginTop: 12 }}>
        <Button appearance="primary" icon={<Add20Regular />} disabled={rules.length >= MAX_RULES} onClick={() => setEditing({ rule: blank(), isNew: true })}>
          Add new rule
        </Button>
      </div>
      {/* 365: a search box above the list ("Search rules by name or description", `Tgtsjc`). */}
      <Input style={{ marginTop: 12, width: '100%', maxWidth: 360 }} aria-label="Search rules by name or description" placeholder="Search rules by name or description" value={q} onChange={(_, d) => setQ(d.value)} />
      {loaded && rules.length === 0 && (
        <div style={{ marginTop: 12 }}>
          <Hint>You don't have any conditional formatting rules yet.</Hint>
        </div>
      )}
      <ul className={styles.list} aria-label="Conditional formatting rules">
        {rules.map((r, i) => (`${r.name} ${describeFormat(r)}`.toLowerCase().includes(q.trim().toLowerCase()) ? (
          <li key={r.id} className={styles.item}>
            <Switch aria-label={`Turn ${r.name} on or off`} checked={r.enabled} onChange={(_, d) => void put(rules.map((x) => (x.id === r.id ? { ...x, enabled: d.checked } : x)))} />
            <span className={styles.grow}>
              <Text weight="semibold" block style={{ color: r.color, fontWeight: r.bold ? 700 : undefined, fontStyle: r.italic ? 'italic' : undefined }}>
                {r.name}
              </Text>
              <Text size={200} className={styles.muted} block truncate wrap={false}>
                {describeFormat(r)}
              </Text>
            </span>
            <Button appearance="subtle" icon={<ArrowUp20Regular />} aria-label={`Move ${r.name} up`} disabled={i === 0} onClick={() => move(i, -1)} />
            <Button appearance="subtle" icon={<ArrowDown20Regular />} aria-label={`Move ${r.name} down`} disabled={i === rules.length - 1} onClick={() => move(i, 1)} />
            <Button appearance="subtle" icon={<Edit20Regular />} aria-label={`Edit ${r.name}`} onClick={() => setEditing({ rule: { ...r }, isNew: false })} />
            <Button appearance="subtle" icon={<Delete20Regular />} aria-label={`Delete ${r.name}`} onClick={() => void put(rules.filter((x) => x.id !== r.id))} />
          </li>
        ) : null))}
      </ul>
      {editing && (
        <FormatEditor
          rule={editing.rule}
          isNew={editing.isNew}
          onCancel={() => setEditing(null)}
          onSave={(r) => {
            const next = editing.isNew ? [...rules, r] : rules.map((x) => (x.id === r.id ? r : x));
            setEditing(null);
            void put(next);
          }}
        />
      )}
    </Page>
  );
}

function FormatEditor({ rule, isNew, onCancel, onSave }: { rule: FormatRule; isNew: boolean; onCancel: () => void; onSave: (r: FormatRule) => void }) {
  const styles = useStyles();
  const [r, setR] = useState(rule);
  const text = (k: 'from' | 'subject' | 'to', label: string) => (
    <Field label={label} style={{ marginBottom: 8 }}>
      <Input value={r[k] ?? ''} maxLength={255} onChange={(_, d) => setR({ ...r, [k]: d.value })} />
    </Field>
  );
  const valid = r.name.trim() !== '' && describeFormat(r) !== 'No condition';
  return (
    <Dialog open modalType="modal" onOpenChange={(_, d) => !d.open && onCancel()}>
      <DialogSurface style={{ maxWidth: 520 }} data-testid="format-editor">
        <DialogBody>
          <DialogTitle>{isNew ? 'Add new rule' : 'Edit rule'}</DialogTitle>
          <DialogContent>
            <Field label="Name your rule" required style={{ marginBottom: 8 }}>
              <Input value={r.name} maxLength={255} onChange={(_, d) => setR({ ...r, name: d.value })} />
            </Field>
            {text('from', 'From contains')}
            {text('subject', 'Subject contains')}
            {text('to', 'To contains')}
            <Checkbox label="Unread" checked={r.unread === true} onChange={(_, d) => setR({ ...r, unread: d.checked === true })} />
            <Checkbox label="Has attachments" checked={r.hasAttachments === true} onChange={(_, d) => setR({ ...r, hasAttachments: d.checked === true })} />
            <Checkbox label="High importance" checked={r.importanceHigh === true} onChange={(_, d) => setR({ ...r, importanceHigh: d.checked === true })} />
            <Checkbox label="Flagged" checked={r.flagged === true} onChange={(_, d) => setR({ ...r, flagged: d.checked === true })} />
            <Field label="Font color" style={{ marginTop: 8 }}>
              <div className={styles.swatches} role="radiogroup" aria-label="Font color">
                {COLORS.map((c) => (
                  <button key={c} type="button" role="radio" aria-checked={r.color === c} aria-label={c} className={styles.swatch} style={{ backgroundColor: c, borderColor: r.color === c ? tokens.colorNeutralForeground1 : 'transparent' }} onClick={() => setR({ ...r, color: c })} />
                ))}
              </div>
            </Field>
            <Checkbox label="Bold" checked={r.bold === true} onChange={(_, d) => setR({ ...r, bold: d.checked === true })} />
            <Checkbox label="Italic" checked={r.italic === true} onChange={(_, d) => setR({ ...r, italic: d.checked === true })} />
            <Text block style={{ marginTop: 8, color: r.color, fontWeight: r.bold ? 700 : undefined, fontStyle: r.italic ? 'italic' : undefined }}>
              Sample message subject
            </Text>
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" disabled={!valid} onClick={() => onSave({ ...r, name: r.name.trim() })}>
              Save
            </Button>
            <Button onClick={onCancel}>Cancel</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}
