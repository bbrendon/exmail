// "Sharing and permissions" of a mail folder (365: locale keys g73_Nd "Sharing and permissions", gELJ9b "Permissions for
// the {0} folder", ACER9 "Permission level", hmDxwe "Add people", jtUswc/KEJcbc/cmEB$c/oACpd/C6oGYd for the check boxes).
// The server (`/me/mailFolders/{id}/permissions`) keeps Exchange's permission table, so Outlook and /owa/ see it.

import { Button, Checkbox, Dialog, DialogActions, DialogBody, DialogContent, DialogSurface, DialogTitle, Dropdown, Field, Input, Option, Radio, RadioGroup, Table, TableBody, TableCell, TableHeader, TableHeaderCell, TableRow, Text } from '@fluentui/react-components';
import { Delete20Regular } from '@fluentui/react-icons';
import { useCallback, useEffect, useMemo, useState } from 'react';
import { ApiError } from '../../api/client';
import { useApi } from '../../api/context';
import type { MailFolder } from '../../api/types';
import { FolderPermissionsApi, type FolderPermission, type FolderRights, type PermissionLevel } from './api';

export const LEVEL_LABELS: Record<PermissionLevel, string> = {
  owner: 'Owner',
  publishingEditor: 'Publishing editor',
  editor: 'Editor',
  publishingAuthor: 'Publishing author',
  author: 'Author',
  nonEditingAuthor: 'Nonediting author',
  reviewer: 'Reviewer',
  contributor: 'Contributor',
  none: 'None',
  custom: 'Custom',
};

export const LEVELS = Object.keys(LEVEL_LABELS) as PermissionLevel[];

const NO_RIGHTS: FolderRights = { folderOwner: false, folderContact: false, folderVisible: false, createItems: false, createSubfolders: false, read: 'none', edit: 'none', delete: 'none' };

/** What the entry is called: people by name, the two built-in entries as "Default" and "Anonymous". */
export function entryName(p: FolderPermission): string {
  return p.emailAddress.name || p.emailAddress.address || p.id;
}

function errorText(e: unknown): string {
  if (e instanceof ApiError && e.status === 403) return "You don't have permission to give others access to this folder.";
  if (e instanceof ApiError && e.message) return e.message;
  return "Couldn't save the permissions.";
}

export function FolderPermissionsDialog({ folder, onClose }: { folder: MailFolder | null; onClose: () => void }) {
  const api = useApi();
  const permApi = useMemo(() => new FolderPermissionsApi(api), [api]);
  const [entries, setEntries] = useState<FolderPermission[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [address, setAddress] = useState('');
  const [level, setLevel] = useState<PermissionLevel>('reviewer');
  const [selected, setSelected] = useState<string | null>(null);
  // Edits wait for OK, as in 365 (OK / Cancel); adding and removing a person apply at once.
  const [draft, setDraft] = useState<Record<string, { role: PermissionLevel; rights: FolderRights }>>({});
  const id = folder?.id;

  const load = useCallback(() => {
    if (!id) return;
    permApi.list(id).then(
      (r) => {
        setEntries(r.value);
        setSelected((s) => s ?? r.value[0]?.id ?? null);
      },
      (e) => setError(errorText(e)),
    );
  }, [id, permApi]);
  useEffect(() => {
    setEntries([]);
    setError(null);
    setAddress('');
    setSelected(null);
    setDraft({});
    load();
  }, [load]);

  const run = (p: Promise<unknown>) => p.then(() => (setError(null), load()), (e) => setError(errorText(e)));
  const view = (p: FolderPermission) => draft[p.id] ?? { role: p.role, rights: p.rights ?? NO_RIGHTS };
  const current = entries.find((p) => p.id === selected) ?? null;
  const edit = (p: FolderPermission, role: PermissionLevel, rights?: FolderRights) =>
    setDraft((d) => ({ ...d, [p.id]: { role, rights: rights ?? (role === 'custom' ? view(p).rights : p.rights ?? NO_RIGHTS) } }));
  const save = async () => {
    if (!folder) return;
    try {
      for (const [pid, d] of Object.entries(draft)) await permApi.change(folder.id, pid, { role: d.role, rights: d.role === 'custom' ? d.rights : undefined });
      onClose();
    } catch (e) {
      setError(errorText(e));
    }
  };

  return (
    <Dialog open={folder !== null} onOpenChange={(_, d) => !d.open && onClose()}>
      <DialogSurface style={{ maxWidth: 680 }}>
        <DialogBody>
          <DialogTitle>{folder ? `Permissions for the ${folder.displayName} folder` : 'Sharing and permissions'}</DialogTitle>
          <DialogContent>
            {error && (
              <Text role="alert" style={{ color: 'var(--colorPaletteRedForeground1)', display: 'block', marginBottom: 8 }}>
                {error}
              </Text>
            )}
            <div style={{ display: 'flex', gap: 8, marginBottom: 12 }}>
              <Input style={{ flex: 1 }} value={address} onChange={(_, d) => setAddress(d.value)} placeholder="Enter a name or email address" aria-label="Add people" />
              <LevelPicker value={level} onChange={setLevel} label="Permission level for new person" omit={['custom']} />
              <Button disabled={!address.trim()} onClick={() => folder && void run(permApi.add(folder.id, address.trim(), { role: level }).then(() => setAddress('')))}>
                Add
              </Button>
            </div>
            <Table size="small" role="grid" aria-label="Folder permissions list" data-testid="folder-permissions-list">
              <TableHeader>
                <TableRow>
                  <TableHeaderCell>Name</TableHeaderCell>
                  <TableHeaderCell>Permission level</TableHeaderCell>
                  <TableHeaderCell style={{ width: 40 }} />
                </TableRow>
              </TableHeader>
              <TableBody>
                {entries.map((p) => (
                  <TableRow key={p.id} aria-selected={p.id === selected} onClick={() => setSelected(p.id)} style={p.id === selected ? { background: 'var(--colorSubtleBackgroundSelected)' } : undefined}>
                    <TableCell>{entryName(p)}</TableCell>
                    <TableCell>{LEVEL_LABELS[view(p).role]}</TableCell>
                    <TableCell>
                      {p.isRemovable && <Button appearance="subtle" size="small" icon={<Delete20Regular />} aria-label={`Remove ${entryName(p)}`} onClick={() => folder && void run(permApi.remove(folder.id, p.id))} />}
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
            {current && <PermissionDetail entry={current} state={view(current)} onChange={(role, rights) => edit(current, role, rights)} />}
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" onClick={() => void save()}>
              OK
            </Button>
            <Button onClick={onClose}>Cancel</Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}

function LevelPicker({ value, onChange, label, omit = [] }: { value: PermissionLevel; onChange: (l: PermissionLevel) => void; label: string; omit?: PermissionLevel[] }) {
  return (
    <Dropdown aria-label={label} value={LEVEL_LABELS[value]} selectedOptions={[value]} onOptionSelect={(_, d) => d.optionValue && onChange(d.optionValue as PermissionLevel)} style={{ minWidth: 190 }}>
      {LEVELS.filter((l) => !omit.includes(l)).map((l) => (
        <Option key={l} value={l}>
          {LEVEL_LABELS[l]}
        </Option>
      ))}
    </Dropdown>
  );
}

function PermissionDetail({ entry, state, onChange }: { entry: FolderPermission; state: { role: PermissionLevel; rights: FolderRights }; onChange: (role: PermissionLevel, rights?: FolderRights) => void }) {
  const r = state.rights;
  const set = (patch: Partial<FolderRights>) => onChange('custom', { ...r, ...patch });
  const group = { display: 'flex', flexDirection: 'column' as const, gap: 2 };
  return (
    <div style={{ marginTop: 12, display: 'flex', flexDirection: 'column', gap: 8 }}>
      <Field label="Permission level">
        <LevelPicker value={state.role} label={`Permission level for ${entryName(entry)}`} onChange={(l) => onChange(l, l === 'custom' ? r : undefined)} />
      </Field>
      <div style={{ display: 'grid', gridTemplateColumns: 'repeat(4, 1fr)', gap: 12 }}>
        <div style={group}>
          <Text weight="semibold">Read</Text>
          <RadioGroup aria-label="Read" value={r.read} onChange={(_, d) => set({ read: d.value as FolderRights['read'] })}>
            <Radio value="none" label="None" />
            <Radio value="fullDetails" label="Full details" />
          </RadioGroup>
        </div>
        <div style={group}>
          <Text weight="semibold">Write</Text>
          <Checkbox label="Create items" checked={r.createItems} onChange={(_, d) => set({ createItems: !!d.checked })} />
          <Checkbox label="Create subfolders" checked={r.createSubfolders} onChange={(_, d) => set({ createSubfolders: !!d.checked })} />
          <Checkbox label="Edit own" checked={r.edit !== 'none'} onChange={(_, d) => set({ edit: d.checked ? 'own' : 'none' })} />
          <Checkbox label="Edit all" checked={r.edit === 'all'} onChange={(_, d) => set({ edit: d.checked ? 'all' : r.edit === 'all' ? 'own' : r.edit })} />
        </div>
        <div style={group}>
          <Text weight="semibold">Delete access</Text>
          <RadioGroup aria-label="Delete access" value={r.delete} onChange={(_, d) => set({ delete: d.value as FolderRights['delete'] })}>
            <Radio value="none" label="None" />
            <Radio value="own" label="Own" />
            <Radio value="all" label="All" />
          </RadioGroup>
        </div>
        <div style={group}>
          <Text weight="semibold">Other</Text>
          <Checkbox label="Folder owner" checked={r.folderOwner} onChange={(_, d) => set({ folderOwner: !!d.checked })} />
          <Checkbox label="Folder contact" checked={r.folderContact} onChange={(_, d) => set({ folderContact: !!d.checked })} />
          <Checkbox label="Folder visible" checked={r.folderVisible} onChange={(_, d) => set({ folderVisible: !!d.checked })} />
        </div>
      </div>
    </div>
  );
}
