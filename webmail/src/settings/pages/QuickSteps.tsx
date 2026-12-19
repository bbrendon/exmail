// Settings > Mail > Quick steps ("Manage quick steps" `KLHNYb`, "Create, edit, delete, and rearrange quick steps."
// `eckUGb`, "Add quick step" `RfPzgb`, "Name your quick step" `IJQV4d`, "Quick step shortcut" `sG6J2d`, "You haven't
// created any quick steps yet" `dkPNtb`, "Are you sure you want to delete this quick step?" `Z1hKY`, "You have reached the
// maximum number of quick steps, please delete a quick step to add another." `AhKbob`). The document is 365's
// `Mail_QuickSteps` (mail/automation/types.ts), kept by crates/ex-webmail/src/viewconfig.rs.

import { Button, Dialog, DialogActions, DialogBody, DialogContent, DialogSurface, DialogTitle, Dropdown, Field, Input, Option, Text, makeStyles, tokens } from '@fluentui/react-components';
import { Add20Regular, ArrowDown20Regular, ArrowUp20Regular, Delete20Regular, Edit20Regular } from '@fluentui/react-icons';
import { useEffect, useState } from 'react';
import { MAX_QUICK_STEPS, QUICK_STEPS_VERSION } from '../../mail/automation/api';
import { newId, useFolderList, useQuickStepsDoc } from '../../mail/automation/docs';
import { takeNewQuickStep } from '../../mail/automation/intent';
import { ACTION_TYPES, actionLabel, stepComplete } from '../../mail/automation/quickSteps';
import type { QuickStep, QuickStepAction, QuickStepActionType } from '../../mail/automation/types';
import { useMasterCategories } from '../../mail/categories/store';
import { Hint, Page, errorText } from '../parts';
import type { MailFolder } from '../../api/types';

const useStyles = makeStyles({
  list: { listStyleType: 'none', margin: '12px 0 0', padding: 0 },
  item: { display: 'flex', alignItems: 'center', columnGap: '4px', padding: '8px 0', borderBottom: `1px solid ${tokens.colorNeutralStroke2}` },
  grow: { flex: 1, minWidth: 0 },
  muted: { color: tokens.colorNeutralForeground3 },
  row: { display: 'flex', columnGap: '8px', marginBottom: '8px', alignItems: 'center' },
});

const blank = (): QuickStep => ({ id: newId(), name: '', actions: [{ type: 'markRead' }] });

export function QuickStepsPage() {
  const styles = useStyles();
  const { doc, loaded, save } = useQuickStepsDoc();
  const folders = useFolderList();
  const [editing, setEditing] = useState<{ step: QuickStep; isNew: boolean } | null>(null);
  const [confirm, setConfirm] = useState<QuickStep | null>(null);
  const [error, setError] = useState<string>();
  const [q, setQ] = useState('');
  const folderName = (id: string) => folders.find((f) => f.id === id)?.displayName ?? '';
  // "New quick step" of the ribbon opens the editor at once.
  useEffect(() => {
    if (loaded && takeNewQuickStep()) setEditing({ step: blank(), isNew: true });
  }, [loaded]);
  const put = (steps: QuickStep[]) => save({ version: QUICK_STEPS_VERSION, quickSteps: steps }).then(() => setError(undefined), (e: unknown) => setError(errorText(e)));
  const steps = doc.quickSteps;
  const move = (i: number, d: number) => {
    const next = [...steps];
    [next[i], next[i + d]] = [next[i + d], next[i]];
    void put(next);
  };
  return (
    <Page title="Quick steps" noFooter>
      <Hint>Quick steps are like rules but applied manually per message. With them, you can take multiple actions on a message in one click.</Hint>
      {error && <Text style={{ color: tokens.colorPaletteRedForeground1, display: 'block', marginTop: 8 }}>{error}</Text>}
      <div style={{ marginTop: 12 }}>
        <Button appearance="primary" icon={<Add20Regular />} disabled={steps.length >= MAX_QUICK_STEPS} onClick={() => setEditing({ step: blank(), isNew: true })}>
          Add quick step
        </Button>
        {steps.length >= MAX_QUICK_STEPS && <Hint>You have reached the maximum number of quick steps, please delete a quick step to add another.</Hint>}
      </div>
      {/* 365: "Search quick steps by name" (`Sk8dyd`) above the list. */}
      <Input style={{ marginTop: 12, width: '100%', maxWidth: 360 }} aria-label="Search quick steps by name" placeholder="Search quick steps by name" value={q} onChange={(_, d) => setQ(d.value)} />
      {loaded && steps.length === 0 && (
        <div style={{ marginTop: 12 }}>
          <Hint>You haven't created any quick steps yet</Hint>
        </div>
      )}
      <ul className={styles.list} aria-label="Quick steps list">
        {steps.map((s, i) => (q.trim() && !s.name.toLowerCase().includes(q.trim().toLowerCase()) ? null : (
          <li key={s.id} className={styles.item}>
            <span className={styles.grow}>
              <Text weight="semibold" block>
                {s.name}
                {s.hotkey ? `  (Ctrl+Shift+${s.hotkey})` : ''}
              </Text>
              <Text size={200} className={styles.muted} block truncate wrap={false}>
                {s.actions.map((a) => actionLabel(a, folderName)).join(', ')}
              </Text>
            </span>
            <Button appearance="subtle" icon={<ArrowUp20Regular />} aria-label={`Move ${s.name} up`} disabled={i === 0} onClick={() => move(i, -1)} />
            <Button appearance="subtle" icon={<ArrowDown20Regular />} aria-label={`Move ${s.name} down`} disabled={i === steps.length - 1} onClick={() => move(i, 1)} />
            <Button appearance="subtle" icon={<Edit20Regular />} aria-label={`Edit ${s.name}`} onClick={() => setEditing({ step: structuredClone(s), isNew: false })} />
            <Button appearance="subtle" icon={<Delete20Regular />} aria-label={`Delete ${s.name}`} onClick={() => setConfirm(s)} />
          </li>
        )))}
      </ul>
      {editing && (
        <QuickStepEditor
          step={editing.step}
          isNew={editing.isNew}
          folders={folders}
          taken={steps.filter((s) => s.id !== editing.step.id).map((s) => s.hotkey)}
          onCancel={() => setEditing(null)}
          onSave={(s) => {
            const next = editing.isNew ? [...steps, s] : steps.map((x) => (x.id === s.id ? s : x));
            setEditing(null);
            void put(next);
          }}
        />
      )}
      <Dialog open={confirm !== null} onOpenChange={(_, d) => !d.open && setConfirm(null)}>
        <DialogSurface>
          <DialogBody>
            <DialogTitle>Delete quick step</DialogTitle>
            <DialogContent>Are you sure you want to delete this quick step?</DialogContent>
            <DialogActions>
              <Button
                appearance="primary"
                onClick={() => {
                  const c = confirm;
                  setConfirm(null);
                  if (c) void put(steps.filter((x) => x.id !== c.id));
                }}
              >
                Delete
              </Button>
              <Button onClick={() => setConfirm(null)}>Cancel</Button>
            </DialogActions>
          </DialogBody>
        </DialogSurface>
      </Dialog>
    </Page>
  );
}

function QuickStepEditor({ step, isNew, folders, taken, onCancel, onSave }: { step: QuickStep; isNew: boolean; folders: MailFolder[]; taken: (number | undefined)[]; onCancel: () => void; onSave: (s: QuickStep) => void }) {
  const styles = useStyles();
  const master = useMasterCategories();
  const [s, setS] = useState(step);
  const setAction = (i: number, a: QuickStepAction | null) => setS((x) => ({ ...x, actions: a ? x.actions.map((y, j) => (j === i ? a : y)) : x.actions.filter((_, j) => j !== i) }));
  return (
    <Dialog open modalType="modal" onOpenChange={(_, d) => !d.open && onCancel()}>
      <DialogSurface style={{ maxWidth: 560 }} data-testid="quickstep-editor">
        <DialogBody>
          <DialogTitle>{isNew ? 'Create Quick Step' : 'Edit quick step'}</DialogTitle>
          <DialogContent>
            <Field label="Name your quick step" required style={{ marginBottom: 12 }}>
              <Input value={s.name} maxLength={255} onChange={(_, d) => setS({ ...s, name: d.value })} />
            </Field>
            <Field label="Quick step shortcut" style={{ marginBottom: 12 }}>
              <Dropdown
                aria-label="Quick step shortcut"
                value={s.hotkey ? `Ctrl+Shift+${s.hotkey}` : 'None'}
                selectedOptions={[String(s.hotkey ?? 0)]}
                onOptionSelect={(_, d) => setS({ ...s, hotkey: Number(d.optionValue) || undefined })}
              >
                <Option value="0">None</Option>
                {[1, 2, 3, 4, 5, 6, 7, 8, 9].map((n) => (
                  <Option key={n} value={String(n)} disabled={taken.includes(n)}>{`Ctrl+Shift+${n}`}</Option>
                ))}
              </Dropdown>
            </Field>
            {s.actions.map((a, i) => {
              const needs = ACTION_TYPES.find((t) => t.type === a.type)?.needs;
              return (
                <div key={i} className={styles.row}>
                  <Dropdown
                    aria-label="Action"
                    style={{ minWidth: 180 }}
                    value={ACTION_TYPES.find((t) => t.type === a.type)?.label ?? ''}
                    selectedOptions={[a.type]}
                    onOptionSelect={(_, d) => setAction(i, { type: d.optionValue as QuickStepActionType })}
                  >
                    {ACTION_TYPES.map((t) => (
                      <Option key={t.type} value={t.type}>
                        {t.label}
                      </Option>
                    ))}
                  </Dropdown>
                  {needs === 'folder' && (
                    <Dropdown aria-label="Folder" placeholder="Choose a folder" value={folders.find((f) => f.id === a.extraInfo?.folderId)?.displayName ?? ''} selectedOptions={a.extraInfo?.folderId ? [a.extraInfo.folderId] : []} onOptionSelect={(_, d) => setAction(i, { ...a, extraInfo: { folderId: d.optionValue } })}>
                      {folders.map((f) => (
                        <Option key={f.id} value={f.id}>
                          {f.displayName}
                        </Option>
                      ))}
                    </Dropdown>
                  )}
                  {needs === 'category' && (
                    <Dropdown aria-label="Category" placeholder="Choose a category" value={a.extraInfo?.categoryId ?? ''} selectedOptions={a.extraInfo?.categoryId ? [a.extraInfo.categoryId] : []} onOptionSelect={(_, d) => setAction(i, { ...a, extraInfo: { categoryId: d.optionValue } })}>
                      {master.list.map((c) => (
                        <Option key={c.id} value={c.displayName}>
                          {c.displayName}
                        </Option>
                      ))}
                    </Dropdown>
                  )}
                  <Button appearance="subtle" icon={<Delete20Regular />} aria-label="Remove the action" onClick={() => setAction(i, null)} />
                </div>
              );
            })}
            <Button appearance="transparent" icon={<Add20Regular />} disabled={s.actions.length >= 12} onClick={() => setS({ ...s, actions: [...s.actions, { type: 'markRead' }] })}>
              Add an action
            </Button>
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" disabled={!stepComplete(s)} onClick={() => onSave({ ...s, name: s.name.trim() })}>
              Save
            </Button>
            <Button onClick={onCancel}>Cancel</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}
