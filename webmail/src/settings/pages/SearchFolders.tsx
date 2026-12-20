// Settings > Mail > Search folders (live 365, observed 2026-12-19: the list with its description, the search box "Search folders by name",
// "Add search folder" and the empty state "No search folders"; adding or editing REPLACES the right pane with an inline form: a "Back to
// list" button, the heading "New search folder", then numbered steps (a check mark once a step is complete): 1 the name, 2 the type
// (grouped list), 3 the field of the type, 4 "Filter to specific folders (Optional)" with "Select folders" and "Search subfolders"; the
// Save / Discard bar appears once a type is chosen). Strings: owa.consolidated.mail.runtime `p1pXPe` Search folders, `QdJXQb` the
// description, `ZEis9c` Search folders by name, `wGbC9b`/`tyFole` Add search folder, `Rn2yJc` No search folders, `A1VkKe` Back to
// list, `CjFXH` New search folder, `klD0hc` Edit search folder, `aCHTq` Enter search folder name, `lRseod` Please enter a search folder
// name, `j4Dky` Select search folder type, `yHhWac` Please select a search folder type, `c0$duc` Add people, `d5bAqb` Add categories,
// `aAAVhe` Select a category, `lga7dd` Size larger than, `LGcdW` KB, `elavvd` Show mail older than, `PhMBpe` Specific words to search
// for, `aRxW9d` Add keywords to include., `GW_nNe` Filter to specific folders (Optional), `XeMKi` Select folders, `itfmGc` Search
// subfolders, `XHMdgc` Most Recent, `aOE4fc` Select a different folder, `A0baoe` Create a new folder, `E1oZfd` the delete question.
// The form's own chunk is not in the saved 365 client, so its layout is the measured one (sizes below), the behaviour ours.
// Backend: crates/ex-webmail/src/searchfolders.rs (Exchange `SearchFolder`, the criteria Outlook sees too).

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
  Input,
  Option,
  OptionGroup,
  Popover,
  PopoverSurface,
  PopoverTrigger,
  Text,
  makeStyles,
  mergeClasses,
  tokens,
} from '@fluentui/react-components';
import {
  Add20Regular,
  ArrowLeft20Regular,
  Checkmark16Regular,
  ChevronDown16Regular,
  Delete20Regular,
  Dismiss16Regular,
  Edit20Regular,
  ErrorCircle12Filled,
  Folder20Regular,
  FolderAdd20Regular,
  Search20Regular,
} from '@fluentui/react-icons';
import { useCallback, useEffect, useMemo, useState, type ReactNode } from 'react';
import { ApiError, type ApiClient } from '../../api/client';
import { useApi } from '../../api/context';
import { useDebouncedLiveEvents } from '../../api/live';
import type { EmailAddress, MailFolder } from '../../api/types';
import { RecipientWell } from '../../mail/compose/RecipientWell';
import { useMasterCategories } from '../../mail/categories/store';
import { MailApi } from '../../mail/organize/api';
import { GROUPS, KINDS, SearchFolderApi, describe, draftOf, fieldProblem, hasField, newDraft, parseWords, problem, type Draft, type Kind, type SearchFolder } from '../../mail/searchFolders';
import { Page, SrHeading, errorText } from '../parts';
import { SelectFolderDialog } from './SelectFolderDialog';

const useStyles = makeStyles({
  list: { listStyleType: 'none', margin: '12px 0 0', padding: 0 },
  row: {
    display: 'flex',
    alignItems: 'center',
    gap: '8px',
    padding: '8px 0',
    borderBottom: `1px solid ${tokens.colorNeutralStroke2}`,
  },
  grow: { flex: 1, minWidth: 0 },
  muted: { color: tokens.colorNeutralForeground3 },
  // Live 365 (2026-12-20): the pane content has 20px padding (the settings panel's own, as on every page); the form heading is indented 16px, 32px below "Back to list".
  pane: {
    boxSizing: 'border-box',
    height: '100%',
    '& h2': { margin: '0 0 16px' },
  },
  formPane: { '& h2': { margin: '0 0 16px 16px' } },
  desc: {
    display: 'block',
    fontSize: tokens.fontSizeBase300,
    lineHeight: '20px',
    color: tokens.colorNeutralForeground3,
    margin: 0,
    paddingBottom: '16px',
    borderBottom: `1px solid ${tokens.colorNeutralStroke2}`,
  },
  toolbar: {
    display: 'flex',
    alignItems: 'center',
    columnGap: '34px',
    margin: '16px -5px 12px 0',
  },
  search: {
    width: '589px',
    height: '32px',
    flexShrink: 0,
    minWidth: 0,
    boxSizing: 'border-box',
  },
  add: { width: '183px', height: '32px', flexShrink: 0 },
  steps: {
    listStyleType: 'none',
    margin: '16px -5px 0 0',
    padding: 0,
    display: 'flex',
    flexDirection: 'column',
    rowGap: '46px',
  },
  step: { display: 'flex', columnGap: '12px', alignItems: 'flex-start' },
  circle: {
    boxSizing: 'border-box',
    flexShrink: 0,
    width: '32px',
    height: '32px',
    borderRadius: '50%',
    border: 'none',
    backgroundColor: tokens.colorNeutralBackground3,
    display: 'inline-flex',
    alignItems: 'center',
    justifyContent: 'center',
    fontSize: '16px',
    color: tokens.colorNeutralForeground3,
  },
  circleDone: {
    backgroundColor: tokens.colorBrandBackground2,
    color: tokens.colorBrandForeground1,
  },
  stepBody: {
    flex: 1,
    minWidth: 0,
    display: 'flex',
    flexDirection: 'column',
    rowGap: '6px',
  },
  filterRow: {
    display: 'flex',
    flexDirection: 'column',
    rowGap: '6px',
    paddingLeft: '44px',
    marginTop: '-14px',
  },
  filterCheck: {
    '& label': { fontSize: '16px', fontWeight: tokens.fontWeightRegular },
    '& input + div, & > div': { width: '20px', height: '20px' },
  },
  label: {
    fontSize: '16px',
    lineHeight: '22px',
    fontWeight: tokens.fontWeightRegular,
  },
  label14: {
    fontSize: tokens.fontSizeBase300,
    lineHeight: '20px',
    fontWeight: tokens.fontWeightRegular,
  },
  wide: { width: '720px', maxWidth: 'none', minWidth: 0 },
  combo: { width: '722px', maxWidth: 'none', minWidth: 0 }, // the combobox element inside the 1px border is 720
  well: {
    boxSizing: 'border-box',
    width: '722px',
    maxWidth: 'none',
    minHeight: '39px',
    border: `1px solid ${tokens.colorNeutralStroke1}`,
    borderRadius: '2px',
    display: 'flex',
    alignItems: 'center',
    '& > *': { flex: 1, border: 'none', minHeight: 0 },
  },
  category: {
    width: '280px',
    height: '32px',
    minWidth: 0,
    maxWidth: '280px',
    borderRadius: '4px',
    fontWeight: tokens.fontWeightSemibold,
  },
  size: {
    width: '96px',
    height: '32px',
    minWidth: 0,
    boxSizing: 'border-box',
    '& input': { width: '66px' },
  },
  date: {
    width: '179px',
    height: '32px',
    minWidth: 0,
    borderRadius: '2px',
    boxSizing: 'border-box',
  },
  hint14: {
    fontSize: tokens.fontSizeBase300,
    fontStyle: 'italic',
    color: tokens.colorNeutralForeground3,
    display: 'block',
    minHeight: '44px',
  },
  errRow: {
    display: 'flex',
    alignItems: 'center',
    columnGap: '4px',
    marginTop: '-4px',
    fontSize: tokens.fontSizeBase200,
    color: tokens.colorPaletteRedForeground1,
  },
  inline: { display: 'flex', alignItems: 'center', columnGap: '8px' },
  folders: {
    width: '722px',
    maxWidth: 'none',
    height: '34px',
    justifyContent: 'space-between',
    fontWeight: tokens.fontWeightRegular,
  },
  folderText: {
    overflow: 'hidden',
    textOverflow: 'ellipsis',
    whiteSpace: 'nowrap',
  },
  surface: {
    width: '712px',
    maxWidth: '712px',
    maxHeight: '420px',
    overflowY: 'auto',
    display: 'flex',
    flexDirection: 'column',
    rowGap: '4px',
    padding: '8px',
    boxSizing: 'border-box',
  },
  action: {
    justifyContent: 'flex-start',
    fontWeight: tokens.fontWeightRegular,
    fontSize: tokens.fontSizeBase300,
  },
  empty: {
    marginTop: '32px',
    display: 'flex',
    flexDirection: 'column',
    alignItems: 'center',
  },
  emptyText: {
    fontSize: tokens.fontSizeBase300,
    lineHeight: '24px',
    fontWeight: tokens.fontWeightSemibold,
  },
  error: { color: tokens.colorPaletteRedForeground1 },
  pickList: {
    display: 'flex',
    flexDirection: 'column',
    maxHeight: '60vh',
    overflowY: 'auto',
  },
});

type Entry = { folder: MailFolder; depth: number };

/** The folders a search can look in: every mail folder of the mailbox with its depth (the unopened branches are fetched). */
async function loadFolders(client: ApiClient): Promise<Entry[]> {
  const out: Entry[] = [];
  const walk = async (list: MailFolder[], depth: number) => {
    for (const f of list) {
      if (f.isHidden || f.wellKnownName === 'searchfolders' || out.length >= 300) continue;
      out.push({ folder: f, depth });
      if (f.childFolderCount > 0 && depth < 4) await walk(await client.childFolders(f.id).catch(() => []), depth + 1);
    }
  };
  await walk(await client.mailFolders(), 0);
  return out;
}

const ALL = 'msgfolderroot';
// Live 365: an invalid box has a red border (colorPaletteRedBorder2, rgb(209,52,56)).
const invalid = { borderColor: tokens.colorPaletteRedBorder2 };

export function SearchFoldersPage() {
  const styles = useStyles();
  const client = useApi();
  const sf = useMemo(() => new SearchFolderApi(client), [client]);
  const [folders, setFolders] = useState<SearchFolder[]>();
  const [mailFolders, setMailFolders] = useState<Entry[]>([]);
  const [q, setQ] = useState('');
  const [error, setError] = useState<string>();
  const [editing, setEditing] = useState<SearchFolder | 'new' | null>(null);
  const [deleting, setDeleting] = useState<SearchFolder | null>(null);
  const reload = useCallback(() => {
    sf.list().then(setFolders, (e: unknown) => setError(errorText(e)));
  }, [sf]);
  useEffect(reload, [reload]);
  useDebouncedLiveEvents(reload, 500);
  useEffect(() => {
    let live = true;
    loadFolders(client).then(
      (l) => live && setMailFolders(l),
      () => undefined,
    );
    return () => {
      live = false;
    };
  }, [client]);
  const names = useMemo(() => new Map([...mailFolders.map(({ folder }) => [folder.id, folder.displayName] as const), [ALL, 'all folders']]), [mailFolders]);
  const shown = (folders ?? []).filter((f) => f.displayName.toLowerCase().includes(q.trim().toLowerCase()));
  if (editing) {
    return (
      <SearchFolderForm
        folder={editing === 'new' ? null : editing}
        mailFolders={mailFolders}
        onFolderCreated={(f) => setMailFolders((l) => [...l, { folder: f, depth: 0 }])}
        onBack={() => setEditing(null)}
        onSave={async (d) => {
          if (editing === 'new') await sf.create(d);
          else await sf.update(editing.id, d);
          setEditing(null);
          reload();
        }}
      />
    );
  }
  return (
    <div className={styles.pane}>
      <Page title="Search folders" noFooter>
        <Text className={styles.desc}>A search folder is a virtual folder that provides a view of all email items that match specific search criteria that you set.</Text>
        <div className={styles.toolbar}>
          <Input
            type="search"
            className={styles.search}
            contentBefore={<Search20Regular />}
            aria-label="Search folders by name"
            placeholder="Search folders by name"
            value={q}
            onChange={(_, d) => setQ(d.value)}
          />
          <Button appearance="primary" className={styles.add} icon={<Add20Regular />} onClick={() => setEditing('new')}>
            Add search folder
          </Button>
        </div>
        <SrHeading>Search Folders List</SrHeading>
        {error && (
          <Text
            style={{
              color: tokens.colorPaletteRedForeground1,
              display: 'block',
              marginTop: 8,
            }}
          >
            {error}
          </Text>
        )}
        {folders && folders.length === 0 && <EmptyState />}
        <ul className={styles.list} aria-label="Search folders">
          {shown.map((f) => (
            <li key={f.id} className={styles.row}>
              <span className={styles.grow}>
                <Text weight="semibold" block>
                  {f.displayName}
                </Text>
                <Text size={200} block className={styles.muted}>
                  {f.isSupported ? describe(f, names) : 'Created in Outlook'}
                </Text>
              </span>
              <Button
                appearance="subtle"
                icon={<Edit20Regular />}
                aria-label={`Edit ${f.displayName}`}
                title={draftOf(f) ? 'Edit search folder' : 'Search folder editing not available'}
                disabled={!draftOf(f)}
                onClick={() => setEditing(f)}
              />
              <Button appearance="subtle" icon={<Delete20Regular />} aria-label={`Delete ${f.displayName}`} onClick={() => setDeleting(f)} />
            </li>
          ))}
        </ul>
        <Dialog open={deleting !== null} onOpenChange={(_, d) => !d.open && setDeleting(null)}>
          <DialogSurface>
            <DialogBody>
              <DialogTitle>Delete search folder</DialogTitle>
              <DialogContent>Are you sure you want to delete this search folder? The items contained in this folder will not be deleted.</DialogContent>
              <DialogActions>
                <Button
                  appearance="primary"
                  onClick={() => {
                    const f = deleting;
                    setDeleting(null);
                    if (f) sf.remove(f.id).then(reload, (e: unknown) => setError(errorText(e)));
                  }}
                >
                  Delete
                </Button>
                <Button onClick={() => setDeleting(null)}>Cancel</Button>
              </DialogActions>
            </DialogBody>
          </DialogSurface>
        </Dialog>
      </Page>
    </div>
  );
}

/** 365's empty list: an illustration and "No search folders" (`Rn2yJc`). */
function EmptyState() {
  const styles = useStyles();
  return (
    <div className={styles.empty}>
      <svg width="200" height="200" viewBox="0 0 200 200" fill="none" aria-hidden>
        <rect x="30" y="56" width="140" height="100" rx="10" stroke={tokens.colorNeutralStroke1} strokeWidth="3" />
        <path d="M30 80h140" stroke={tokens.colorNeutralStroke1} strokeWidth="3" />
        <circle cx="128" cy="118" r="20" stroke={tokens.colorBrandStroke1} strokeWidth="5" />
        <path d="M142 132l20 20" stroke={tokens.colorBrandStroke1} strokeWidth="5" strokeLinecap="round" />
      </svg>
      <Text className={styles.emptyText}>No search folders</Text>
    </div>
  );
}

/** One numbered step: a circle with the number, a check mark once the step is complete. */
function Step({ n, done, children }: { n: number; done: boolean; children: ReactNode }) {
  const styles = useStyles();
  return (
    <li className={styles.step} data-step={n} data-done={done ? 'true' : 'false'}>
      <span className={mergeClasses(styles.circle, done && styles.circleDone)} role="img" aria-label={done ? `Step ${n} complete` : `Step ${n}`}>
        {done ? <Checkmark16Regular /> : n}
      </span>
      <div className={styles.stepBody}>{children}</div>
    </li>
  );
}

function FolderPicker({ entries, value, onChange, onCreated }: { entries: Entry[]; value: string[]; onChange: (ids: string[]) => void; onCreated: (f: MailFolder) => void }) {
  const styles = useStyles();
  const client = useApi();
  const mail = useMemo(() => new MailApi(client), [client]);
  const [open, setOpen] = useState(false);
  const [all, setAll] = useState(false);
  const [query, setQuery] = useState('');
  const [creating, setCreating] = useState(false);
  const [name, setName] = useState('');
  const [failure, setFailure] = useState<string>();
  const byId = new Map(entries.map((e) => [e.folder.id, e.folder] as const));
  const q = query.trim().toLowerCase();
  const shown = q ? entries.filter((e) => e.folder.displayName.toLowerCase().includes(q)).map((e) => e.folder) : [];
  // Each pick adds one folder; picking a chosen one again removes it (365 shows the chosen folders in the button).
  const toggle = (id: string, on: boolean) => onChange(on ? [...new Set([...value, id])] : value.filter((x) => x !== id));
  const text = value
    .map((id) => byId.get(id)?.displayName)
    .filter(Boolean)
    .join(', ');
  const createNamed = async (n: string): Promise<MailFolder | undefined> => {
    try {
      const f = await mail.createFolder(n);
      onCreated(f);
      toggle(f.id, true);
      setFailure(undefined);
      return f;
    } catch (e) {
      setFailure(errorText(e));
      return undefined;
    }
  };
  const create = async () => {
    const n = name.trim();
    if (!n) return;
    if (await createNamed(n)) {
      setName('');
      setCreating(false);
    }
  };
  return (
    <>
      <Popover open={open} onOpenChange={(_, d) => setOpen(d.open)} positioning="below-start">
        <PopoverTrigger disableButtonEnhancement>
          <Button className={styles.folders} aria-label="Select folders" iconPosition="after" icon={<ChevronDown16Regular />}>
            <span className={styles.folderText}>{text || 'Select folders'}</span>
          </Button>
        </PopoverTrigger>
        <PopoverSurface className={styles.surface} aria-label="Select folders">
          <Input
            placeholder="Search for a folder"
            aria-label="Search for a folder"
            contentBefore={<Search20Regular />}
            contentAfter={query ? <Button appearance="transparent" size="small" aria-label="Clear search" icon={<Dismiss16Regular />} onClick={() => setQuery('')} /> : undefined}
            value={query}
            onChange={(_, d) => setQuery(d.value)}
          />
          {shown.map((f) => (
            <Button
              key={f.id}
              appearance="subtle"
              className={styles.action}
              role="menuitemcheckbox"
              aria-checked={value.includes(f.id)}
              icon={<Folder20Regular />}
              onClick={() => toggle(f.id, !value.includes(f.id))}
            >
              {f.displayName}
              {value.includes(f.id) ? ' (selected)' : ''}
            </Button>
          ))}
          {!q && (
            <>
              <Button appearance="subtle" className={styles.action} icon={<Folder20Regular />} onClick={() => (setOpen(false), setAll(true))}>
                Select a different folder
              </Button>
              {creating ? (
                <div className={styles.inline}>
                  <Input aria-label="Folder name" placeholder="Folder name" value={name} onChange={(_, d) => setName(d.value)} onKeyDown={(e) => e.key === 'Enter' && void create()} />
                  <Button appearance="primary" onClick={() => void create()}>
                    Save
                  </Button>
                </div>
              ) : (
                <Button appearance="subtle" className={styles.action} icon={<FolderAdd20Regular />} onClick={() => setCreating(true)}>
                  Create a new folder
                </Button>
              )}
              {failure && (
                <Text size={200} role="alert" className={styles.error}>
                  {failure}
                </Text>
              )}
            </>
          )}
        </PopoverSurface>
      </Popover>
      <SelectFolderDialog open={all} entries={entries} onSelect={(f) => toggle(f.id, true)} onClose={() => setAll(false)} onNew={createNamed} />
    </>
  );
}

function SearchFolderForm({
  folder,
  mailFolders,
  onFolderCreated,
  onBack,
  onSave,
}: {
  folder: SearchFolder | null;
  mailFolders: Entry[];
  onFolderCreated: (f: MailFolder) => void;
  onBack: () => void;
  onSave: (d: Draft) => Promise<void>;
}) {
  const styles = useStyles();
  const categories = useMasterCategories();
  const initial = useMemo<Draft>(() => (folder && draftOf(folder)) || newDraft(), [folder]);
  const [d, setD] = useState<Draft>(initial);
  const [people, setPeople] = useState<EmailAddress[]>(() => initial.people.map((a) => ({ name: a, address: a })));
  const [peopleText, setPeopleText] = useState('');
  const [touched, setTouched] = useState({
    name: false,
    kind: false,
    field: false,
  });
  const [saving, setSaving] = useState(false);
  const [failure, setFailure] = useState<string>();
  const set = (patch: Partial<Draft>) => setD((x) => ({ ...x, ...patch }));
  const touch = (k: 'name' | 'kind' | 'field') => setTouched((t) => ({ ...t, [k]: true }));
  const current: Draft = {
    ...d,
    people: people.map((p) => p.address.toLowerCase()),
  };
  const issue = problem(current);
  const kind = KINDS.find((k) => k.key === d.kind);
  const field = d.kind ? fieldProblem(current) : null;
  const nameTaken = failure === 'A search folder with that name already exists';
  const nameIssue = nameTaken ? failure : touched.name && !d.name.trim() ? 'Please enter a search folder name' : undefined;
  const kindIssue = touched.kind && !d.kind ? 'Please select a search folder type' : undefined;
  const fieldIssue = touched.field ? (field ?? undefined) : undefined;
  const n3 = hasField(d.kind);
  const save = async () => {
    if (issue) return;
    setSaving(true);
    setFailure(undefined);
    try {
      await onSave({
        ...current,
        name: d.name.trim(),
        words: parseWords(d.words).join('; '),
      });
    } catch (e) {
      setFailure(e instanceof ApiError && e.status === 409 ? 'A search folder with that name already exists' : errorText(e));
      setSaving(false);
    }
  };
  const err = (m?: string | null) =>
    m ? (
      <span role="alert" className={styles.errRow}>
        <ErrorCircle12Filled aria-hidden />
        {m}
      </span>
    ) : null;
  const wellLabel = d.kind === 'groups' ? 'Add public groups' : 'Add people';
  return (
    <div className={mergeClasses(styles.pane, styles.formPane)}>
      <Page
        title={folder ? 'Edit search folder' : 'New search folder'}
        noFooter
        back={
          <Button appearance="outline" icon={<ArrowLeft20Regular />} style={{ marginBottom: 32 }} onClick={onBack}>
            Back to list
          </Button>
        }
        footer={
          d.kind ? (
            <>
              <Button appearance="primary" style={{ width: 96 }} disabled={!!issue || saving} onClick={() => void save()}>
                Save
              </Button>
              <Button style={{ width: 96 }} disabled={saving} onClick={onBack}>
                Discard
              </Button>
            </>
          ) : undefined
        }
      >
        <ol className={styles.steps}>
          <Step n={1} done={!!d.name.trim() && !nameTaken}>
            <Input
              className={styles.wide}
              style={{ height: 30, ...(nameIssue ? invalid : undefined) }}
              autoFocus
              aria-label="Search folder name"
              placeholder="Enter search folder name"
              value={d.name}
              maxLength={256}
              onChange={(_, x) => set({ name: x.value })}
              onBlur={() => touch('name')}
            />
            {err(nameIssue)}
          </Step>
          <Step n={2} done={!!d.kind}>
            <Text className={styles.label}>Type</Text>
            <Dropdown
              className={styles.combo}
              style={{ height: 32, ...(kindIssue ? invalid : undefined) }}
              aria-label="Select search folder type"
              placeholder="Select search folder type"
              value={kind?.label ?? ''}
              selectedOptions={d.kind ? [d.kind] : []}
              onOptionSelect={(_, x) => set({ kind: (x.optionValue ?? '') as Kind | '' })}
              onOpenChange={(_, x) => !x.open && touch('kind')}
            >
              {GROUPS.map((g) => (
                <OptionGroup key={g.label} label={g.label}>
                  {g.kinds.map((k) => (
                    <Option key={k.key} value={k.key}>
                      {k.label}
                    </Option>
                  ))}
                </OptionGroup>
              ))}
            </Dropdown>
            {err(kindIssue)}
          </Step>
          {n3 && (
            <Step n={3} done={!field}>
              {(d.kind === 'people' || d.kind === 'fromTo' || d.kind === 'groups') && (
                <>
                  <Text className={styles.label14}>Add people</Text>
                  <div className={styles.well}>
                    <RecipientWell
                      label={wellLabel === 'Add public groups' ? 'Add people' : wellLabel}
                      hideLabel
                      value={people}
                      onChange={(v) => (setPeople(v), touch('field'))}
                      text={peopleText}
                      onText={setPeopleText}
                      groupsOnly={d.kind === 'groups'}
                    />
                  </div>
                </>
              )}
              {d.kind === 'categories' && (
                <>
                  <Text className={styles.label}>Add categories</Text>
                  <Dropdown
                    className={styles.category}
                    expandIcon={null}
                    multiselect
                    aria-label="Select a category"
                    placeholder="Select a category"
                    value={d.categories.join(', ')}
                    selectedOptions={d.categories}
                    onOptionSelect={(_, x) => (set({ categories: x.selectedOptions }), touch('field'))}
                  >
                    {categories.list.map((c) => (
                      <Option key={c.id} value={c.displayName}>
                        {c.displayName}
                      </Option>
                    ))}
                  </Dropdown>
                </>
              )}
              {d.kind === 'large' && (
                <>
                  <Text className={styles.label}>Size larger than</Text>
                  <div className={styles.inline}>
                    <Input
                      className={styles.size}
                      type="number"
                      min={1}
                      aria-label="Size larger than"
                      contentAfter={<Text>KB</Text>}
                      value={String(d.largeKb)}
                      onChange={(_, x) => (set({ largeKb: Number(x.value) }), touch('field'))}
                    />
                  </div>
                </>
              )}
              {d.kind === 'old' && (
                <>
                  <Text className={styles.label}>Show mail older than</Text>
                  <Input className={styles.date} type="date" aria-label="Show mail older than" value={d.olderThan} onChange={(_, x) => (set({ olderThan: x.value }), touch('field'))} />
                </>
              )}
              {d.kind === 'words' && (
                <>
                  <Text className={styles.label}>Specific words to search for</Text>
                  <Input
                    className={styles.wide}
                    style={{ height: 30 }}
                    aria-label="Specific words to search for"
                    placeholder="Add keywords to include."
                    value={d.words}
                    onChange={(_, x) => (set({ words: x.value }), touch('field'))}
                  />
                  <Text className={styles.hint14}>Please enter words to search for in email subject and body.</Text>
                </>
              )}
              {err(fieldIssue)}
            </Step>
          )}
          <li className={styles.filterRow} data-done={!d.filterFolders || d.sources.length > 0 ? 'true' : 'false'}>
            <Checkbox className={styles.filterCheck} label="Filter to specific folders (Optional)" checked={d.filterFolders} onChange={(_, x) => set({ filterFolders: x.checked === true })} />
            {d.filterFolders && (
              <>
                <FolderPicker entries={mailFolders} value={d.sources} onChange={(sources) => set({ sources })} onCreated={onFolderCreated} />
                <Checkbox label="Search subfolders" checked={d.nested} onChange={(_, x) => set({ nested: x.checked === true })} />
              </>
            )}
          </li>
        </ol>
        {failure && !nameTaken && (
          <Text role="alert" block className={styles.error} style={{ marginTop: 12 }}>
            {folder ? 'Error editing search folder' : 'Error creating search folder'}: {failure}
          </Text>
        )}
      </Page>
    </div>
  );
}
