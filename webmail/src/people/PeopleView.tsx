// People (analysis/95-webmail.md §2.12): the ribbon (New contact, Edit, Delete), the left nav (the mailbox, then
// its contact folders, "Your contacts" first), the contact list of the folder with a search over the contacts and
// the directory (GET /me/people), and the card of the selected contact or directory entry.

import {
  Avatar,
  Button,
  Divider,
  MessageBar,
  MessageBarBody,
  Spinner,
  Text,
  makeStyles,
  mergeClasses,
  tokens,
} from '@fluentui/react-components';
import { ArrowDownload32Regular, ArrowUpload32Regular, ContactCard32Regular, Delete32Regular, Edit32Regular, Mail32Regular, PersonAdd32Regular, Star32Regular, Tag32Regular, ArrowDownload20Regular, ArrowUpload20Regular, Attach20Regular, Delete16Regular, Delete20Regular, Edit20Regular, Mail20Regular, People16Regular, PersonAdd20Regular, PersonRegular, Star16Regular, Star20Regular, StarOff20Regular, Tag16Regular, TagMultiple20Regular, Mail16Regular, Phone16Regular, Building16Regular, Location16Regular, Gift16Regular, Note16Regular } from '@fluentui/react-icons';
import { useCallback, useEffect, useMemo, useState, type ReactElement } from 'react';
import { useApi } from '../api/context';
import { useDebouncedLiveEvents } from '../api/live';
import { useNavigate } from 'react-router-dom';
import { useMasterCategories } from '../mail/categories/store';
import type { User } from '../api/types';
import { useNarrow } from '../shell/media';
import { AppRibbon } from '../shell/Ribbon';
import type { CGroup, CItem } from '../mail/ClassicRibbon';
import { ChoiceDialog } from '../calendar/ChoiceDialog';
import { PeopleApi, personAddress, type Contact, type ContactFolder, type ContactInput, type Person, type PhysicalAddress } from './api';
import { ContactForm } from './ContactForm';
import { createDraftFor, queuePendingDraft } from './composeHook';
import { ExportDialog, ImportDialog } from './TransferDialogs';
import { ListsPane } from './lists/ListsPane';
import { contactToVCard } from './transfer';
import { owa } from '../theme';
import { useShellSearch } from '../shell/search';
import { orderedName, useLocalPrefs } from '../settings/local';

const useStyles = makeStyles({
  root: { flex: 1, display: 'flex', flexDirection: 'column', minWidth: 0, minHeight: 0 },
  panes: { flex: 1, display: 'flex', minHeight: 0, minWidth: 0 },
  nav: { width: '260px', flexShrink: 0, padding: '5px 4px 0 12px', overflowY: 'auto', boxSizing: 'border-box' },
  root1: { fontWeight: tokens.fontWeightSemibold, padding: '6px 8px', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' },
  navItem: {
    display: 'flex',
    alignItems: 'center',
    gap: '8px',
    width: '100%',
    height: '28px',
    padding: '0 8px 0 24px',
    border: 'none',
    borderRadius: tokens.borderRadiusMedium,
    background: 'none',
    color: tokens.colorNeutralForeground1,
    fontSize: tokens.fontSizeBase200,
    fontFamily: 'inherit',
    cursor: 'pointer',
    textAlign: 'left',
    ':hover': { backgroundColor: tokens.colorNeutralBackground1Hover },
  },
  navSelected: { backgroundColor: owa('rowSelected'), ':hover': { backgroundColor: owa('rowSelected') } },
  list: {
    width: '340px',
    flexShrink: 0,
    margin: '8px 0 0 5px',
    display: 'flex',
    flexDirection: 'column',
    minHeight: 0,
    borderRadius: `${tokens.borderRadiusXLarge} ${tokens.borderRadiusXLarge} 0 0`,
    backgroundColor: tokens.colorNeutralBackground1,
    overflow: 'hidden',
  },
  listNarrow: { flex: 1, width: 'auto', marginRight: '8px' },
  listHead: { padding: '12px 16px 8px', fontWeight: tokens.fontWeightSemibold, flexShrink: 0 },
  rows: { flex: 1, overflowY: 'auto', listStyle: 'none', margin: 0, padding: '0 4px 8px' },
  group: { padding: '8px 12px 4px', color: tokens.colorNeutralForeground3, fontSize: tokens.fontSizeBase200, fontWeight: tokens.fontWeightSemibold },
  row: {
    display: 'flex',
    alignItems: 'center',
    gap: tokens.spacingHorizontalS,
    padding: '6px 8px',
    borderRadius: tokens.borderRadiusMedium,
    cursor: 'pointer',
    ':hover': { backgroundColor: owa('rowHover') },
  },
  rowSelected: { backgroundColor: owa('rowSelected'), ':hover': { backgroundColor: owa('rowSelected') } },
  lines: { display: 'flex', flexDirection: 'column', minWidth: 0 },
  sub: { color: tokens.colorNeutralForeground3 },
  card: {
    flex: 1,
    minWidth: 0,
    margin: '8px 8px 0 8px',
    padding: '24px 32px',
    overflowY: 'auto',
    borderRadius: `${tokens.borderRadiusXLarge} ${tokens.borderRadiusXLarge} 0 0`,
    backgroundColor: tokens.colorNeutralBackground1,
    display: 'flex',
    flexDirection: 'column',
    gap: tokens.spacingVerticalM,
  },
  empty: { alignItems: 'center', justifyContent: 'center', color: tokens.colorNeutralForeground3 },
  head: { display: 'flex', alignItems: 'center', gap: tokens.spacingHorizontalL },
  name: { fontSize: tokens.fontSizeBase600, fontWeight: tokens.fontWeightSemibold, lineHeight: tokens.lineHeightBase600 },
  detail: { display: 'grid', gridTemplateColumns: '20px 1fr', columnGap: tokens.spacingHorizontalS, rowGap: tokens.spacingVerticalS, alignItems: 'start' },
  notes: { whiteSpace: 'pre-wrap' },
});

function addressText(a: PhysicalAddress | null): string {
  if (!a) return '';
  return [a.street, [a.postalCode, a.city].filter(Boolean).join(' '), a.state, a.countryOrRegion].filter((x) => x && x.trim()).join(', ');
}

/** Contacts whose name, company or addresses contain every word of `q`. */
export function filterContacts(list: Contact[], q: string): Contact[] {
  const words = q.toLowerCase().split(/\s+/).filter(Boolean);
  if (!words.length) return list;
  return list.filter((c) => {
    const hay = [c.displayName, c.givenName, c.surname, c.companyName, ...c.emailAddresses.map((e) => e.address)].join(' ').toLowerCase();
    return words.every((w) => hay.includes(w));
  });
}

/** What the list shows for a contact: its name, else the company, else the first address (365's fallback; the server does the same). */
export function contactName(c: Pick<Contact, 'displayName' | 'companyName' | 'emailAddresses'>): string {
  return c.displayName?.trim() || c.companyName?.trim() || c.emailAddresses[0]?.address || '';
}

const FAVORITES_KEY = 'exmail.webmail.people.favorites';
const MAX_FAVORITES = 500;

/** The contacts the user put in Favorites (kept in this browser, like the mail folder favorites). */
export function loadContactFavorites(storage: Pick<Storage, 'getItem'> | undefined = globalThis.localStorage): string[] {
  try {
    const v: unknown = JSON.parse(storage?.getItem(FAVORITES_KEY) ?? '[]');
    if (Array.isArray(v)) return [...new Set(v.filter((x): x is string => typeof x === 'string' && x.length <= 40))].slice(0, MAX_FAVORITES);
  } catch {
    // Junk or blocked storage: no favorites.
  }
  return [];
}

function saveContactFavorites(ids: string[]): void {
  try {
    globalThis.localStorage?.setItem(FAVORITES_KEY, JSON.stringify(ids.slice(0, MAX_FAVORITES)));
  } catch {
    // Blocked: the change lasts for this page.
  }
}

/** The left tree's entries: a view of the contacts. */
export type PeopleViewKind = { kind: 'folder'; id: string } | { kind: 'favorites' } | { kind: 'lists' } | { kind: 'deleted' } | { kind: 'category'; name: string };

type Selected = { kind: 'contact'; id: string } | { kind: 'person'; person: Person } | null;

export function PeopleView({ user }: { user: User }) {
  const styles = useStyles();
  const client = useApi();
  const api = useMemo(() => new PeopleApi(client), [client]);
  // Settings > People: the display order of contact names.
  const { peopleOrder } = useLocalPrefs();
  const narrow = useNarrow();
  const [navOpen, setNavOpen] = useState(!narrow);
  const [folders, setFolders] = useState<ContactFolder[]>([]);
  const [view, setView] = useState<PeopleViewKind | null>(null);
  const [favs, setFavs] = useState<string[]>(loadContactFavorites);
  const [showImport, setShowImport] = useState(false);
  const [exportList, setExportList] = useState<Contact[] | null>(null);
  const navigate = useNavigate();
  const master = useMasterCategories();
  const defaultFolderId = folders.find((x) => x.wellKnownName === 'contacts')?.id ?? folders[0]?.id ?? null;
  const folderId = view?.kind === 'folder' ? view.id : defaultFolderId;
  const [contacts, setContacts] = useState<Contact[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  // The title bar's search (scoped to People).
  const { query } = useShellSearch();
  const [directory, setDirectory] = useState<Person[]>([]);
  const [selected, setSelected] = useState<Selected>(null);
  const [form, setForm] = useState<{ contact: Contact | null } | null>(null);
  const [confirmDelete, setConfirmDelete] = useState<Contact | null>(null);
  // Bumped by New > Contact list: the lists pane opens its dialog.
  const [newListTick, setNewListTick] = useState(0);

  const loadFolders = useCallback(() => {
    api.folders().then(
      (f) => {
        setFolders(f);
        setView((cur) => (cur && (cur.kind !== 'folder' || f.some((x) => x.id === cur.id)) ? cur : { kind: 'folder', id: (f.find((x) => x.wellKnownName === 'contacts') ?? f[0])?.id ?? '' }));
      },
      (e: Error) => setError(e.message),
    );
  }, [api]);
  useEffect(loadFolders, [loadFolders]);

  const loadContacts = useCallback(() => {
    if (!view || (view.kind === 'folder' && !view.id)) return;
    setLoading(true);
    loadView(api, view, folders, favs).then(
      (c) => {
        setContacts(c);
        setLoading(false);
        setError(null);
      },
      (e: Error) => {
        setError(e.message);
        setLoading(false);
      },
    );
  }, [api, view, folders, favs]);
  useEffect(loadContacts, [loadContacts]);

  useDebouncedLiveEvents((changed) => {
    if (changed === 'all') {
      loadFolders();
      loadContacts();
    } else if (view?.kind !== 'folder' || changed.has(view.id)) loadContacts();
  });

  // The directory part of the search (people that are not contacts of this folder).
  useEffect(() => {
    const q = query.trim();
    if (!q) {
      setDirectory([]);
      return;
    }
    let live = true;
    const t = setTimeout(() => {
      api.search(q, 25).then(
        // Contacts and recent recipients are not the directory.
        (people) => live && setDirectory(people.filter((p) => !['PersonalContact', 'ImplicitContact'].includes(p.personType.subclass) && personAddress(p))),
        () => live && setDirectory([]),
      );
    }, 250);
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [api, query]);

  const visible = useMemo(() => filterContacts(contacts, query), [contacts, query]);
  const contact = selected?.kind === 'contact' ? (contacts.find((c) => c.id === selected.id) ?? null) : null;

  const save = async (input: ContactInput) => {
    if (form?.contact) {
      const c = await api.update(form.contact.id, input);
      setContacts((list) => list.map((x) => (x.id === c.id ? c : x)));
    } else if (folderId) {
      const c = await api.create(folderId, input);
      setContacts((list) => [...list, c].sort((a, b) => a.displayName.localeCompare(b.displayName)));
      setSelected({ kind: 'contact', id: c.id });
    }
    setForm(null);
  };

  const remove = async (c: Contact) => {
    try {
      await api.remove(c.id);
      setContacts((list) => list.filter((x) => x.id !== c.id));
      setSelected(null);
    } catch (e) {
      setError(e instanceof Error ? e.message : 'The contact could not be deleted.');
    }
  };

  const toggleFavorite = (c: Contact) => {
    const next = favs.includes(c.id) ? favs.filter((x) => x !== c.id) : [...favs, c.id];
    setFavs(next);
    saveContactFavorites(next);
  };

  const setCategory = async (c: Contact, name: string) => {
    const has = c.categories.some((x) => x.toLowerCase() === name.toLowerCase());
    const categories = has ? c.categories.filter((x) => x.toLowerCase() !== name.toLowerCase()) : [...c.categories, name];
    try {
      const u = await api.update(c.id, { categories });
      setContacts((list) => list.map((x) => (x.id === u.id ? u : x)));
    } catch (e) {
      setError(e instanceof Error ? e.message : 'The category could not be saved.');
    }
  };

  /** A new message from the contact's card: Email (to the contact) or Share as vCard (the card attached). */
  const startMessage = async (c: Contact, share: boolean) => {
    try {
      const to = share || !c.emailAddresses[0] ? [] : [{ emailAddress: { name: contactName(c), address: c.emailAddresses[0].address } }];
      const id = await createDraftFor(client, to, share ? { name: `${(contactName(c) || 'contact').replace(/[\\/:*?"<>|]/g, '_')}.vcf`, text: contactToVCard(c) } : undefined);
      queuePendingDraft(id);
      navigate('/inbox');
    } catch (e) {
      setError(e instanceof Error ? e.message : 'The message could not be created.');
    }
  };

  const importContacts = async (list: ContactInput[], progress: (n: number) => void): Promise<number> => {
    const target = defaultFolderId;
    if (!target) return 0;
    let done = 0;
    for (const input of list) {
      try {
        await api.create(target, input);
        done++;
        progress(done);
      } catch {
        // The others are still imported ("Imported {0} of {1} contacts.").
      }
    }
    loadContacts();
    return done;
  };

  const openExport = async () => {
    try {
      setExportList(await loadView(api, { kind: 'folder', id: '*' }, folders, favs));
    } catch (e) {
      setError(e instanceof Error ? e.message : 'The contacts could not be exported.');
    }
  };

  const readOnly = view?.kind === 'deleted';
  // 365's Home tab (capture people-ribbon-home): New contact (split), Edit, Delete, Email, Share as vCard, Add to favorites,
  // Add category, Import contacts, Export contacts. (Chat and Call are Teams / Skype commands.)
  const isFav = !!contact && favs.includes(contact.id);
  const item = (c: CItem): CItem => c;
  const home: CGroup[] = [
    {
      id: 'new',
      label: 'New',
      cols: [
        item({
          id: 'new-contact',
          name: 'New contact',
          icon: <PersonAdd32Regular />,
          iconSm: <PersonAdd20Regular />,
          size: 'large',
          lead: true,
          width: 55,
          blue: true,
          onClick: () => setForm({ contact: null }),
          split: {
            name: 'Expand to see more New options',
            menu: [
              { id: 'contact', label: 'New contact', onClick: () => setForm({ contact: null }) },
              // 365: "New contact list" (owamail locale BghEpe).
              {
                id: 'contactList',
                label: 'New contact list',
                onClick: () => {
                  setView({ kind: 'lists' });
                  setSelected(null);
                  setNewListTick((n) => n + 1);
                },
              },
            ],
          },
        }),
      ],
    },
    {
      id: 'manage',
      label: 'Manage',
      cols: [item({ id: 'edit', name: 'Edit', icon: <Edit32Regular />, iconSm: <Edit20Regular />, size: 'large', disabled: !contact || readOnly, onClick: () => contact && setForm({ contact }) })],
    },
    {
      id: 'delete',
      label: 'Delete',
      cols: [item({ id: 'delete', name: 'Delete', icon: <Delete32Regular />, iconSm: <Delete20Regular />, size: 'large', disabled: !contact || readOnly, onClick: () => contact && setConfirmDelete(contact) })],
    },
    {
      id: 'collaborate',
      label: 'Collaborate',
      cols: [
        item({ id: 'email', name: 'Email', icon: <Mail32Regular />, iconSm: <Mail20Regular />, size: 'large', disabled: !contact?.emailAddresses.length, onClick: () => contact && void startMessage(contact, false) }),
        item({ id: 'share', name: 'Share as vCard', icon: <ContactCard32Regular />, iconSm: <Attach20Regular />, size: 'large', disabled: !contact, onClick: () => contact && void startMessage(contact, true) }),
      ],
    },
    {
      id: 'categorize',
      label: 'Categorize',
      cols: [
        item({
          id: 'favorite',
          name: 'Add to favorites',
          label: isFav ? 'Remove from favorites' : 'Add to favorites',
          icon: <Star32Regular />,
          iconSm: isFav ? <StarOff20Regular /> : <Star20Regular />,
          size: 'large',
          disabled: !contact,
          onClick: () => contact && toggleFavorite(contact),
        }),
        item({
          id: 'category',
          name: 'Add category',
          icon: <Tag32Regular />,
          iconSm: <TagMultiple20Regular />,
          size: 'large',
          noChevron: true,
          disabled: !contact || readOnly || master.list.length === 0,
          menu: master.list.map((m) => ({ id: m.id, label: m.displayName, checked: !!contact?.categories.some((x) => x.toLowerCase() === m.displayName.toLowerCase()), onClick: () => contact && void setCategory(contact, m.displayName) })),
        }),
      ],
    },
    {
      id: 'transfer',
      label: 'Import and Export',
      cols: [
        item({ id: 'import', name: 'Import contacts', icon: <ArrowUpload32Regular />, iconSm: <ArrowUpload20Regular />, size: 'large', onClick: () => setShowImport(true) }),
        item({ id: 'export', name: 'Export contacts', icon: <ArrowDownload32Regular />, iconSm: <ArrowDownload20Regular />, size: 'large', onClick: () => void openExport() }),
      ],
    },
  ];

  const showList = !narrow || !selected;
  const showCard = !narrow || !!selected;

  return (
    <div className={styles.root}>
      <AppRibbon navOpen={navOpen} onToggleNav={() => setNavOpen(!navOpen)} home={home} view={[]} />
      <div className={styles.panes}>
        {navOpen && (
          <nav className={styles.nav} aria-label="People navigation">
            <div role="tree" aria-label={user.mail || user.userPrincipalName}>
              <div className={styles.root1} role="treeitem" aria-expanded="true" aria-selected="false">
                {user.mail || user.userPrincipalName}
              </div>
              <div role="group">
                {navEntries(folders, master.list.map((m) => m.displayName)).map((e) => {
                  if (e.heading)
                    return (
                      <div key="h:categories" role="presentation" className={styles.navItem} style={{ paddingLeft: 24, fontWeight: 600, cursor: 'default' }}>
                        {e.icon}
                        {e.label}
                      </div>
                    );
                  const selectedNow = viewKey(view) === viewKey(e.view);
                  return (
                    <button
                      key={viewKey(e.view)}
                      type="button"
                      role="treeitem"
                      aria-selected={selectedNow}
                      aria-level={e.depth + 2}
                      className={mergeClasses(styles.navItem, selectedNow && styles.navSelected)}
                      style={{ paddingLeft: 24 + e.depth * 16 }}
                      onClick={() => {
                        setView(e.view);
                        setSelected(null);
                      }}
                    >
                      {e.icon}
                      {e.label}
                    </button>
                  );
                })}
              </div>
            </div>
          </nav>
        )}
        {view?.kind === 'lists' && <ListsPane narrow={narrow} newTick={newListTick} />}
        {view?.kind !== 'lists' && showList && (
          <section className={mergeClasses(styles.list, narrow && styles.listNarrow)} aria-label="Contacts">
            <Text className={styles.listHead} as="h2">
              {query ? `Results for "${query}"` : viewTitle(view, folders)}
            </Text>
            {error && (
              <MessageBar intent="error">
                <MessageBarBody>{error}</MessageBarBody>
              </MessageBar>
            )}
            {loading && contacts.length === 0 ? (
              <Spinner size="small" style={{ marginTop: 24 }} />
            ) : (
              <ul className={styles.rows} role="listbox" aria-label="Contact list">
                {visible.length === 0 && !directory.length && (
                  <li className={styles.group} role="presentation">
                    {query ? 'No results' : 'No contacts yet'}
                  </li>
                )}
                {visible.map((c) => (
                  <li
                    key={c.id}
                    role="option"
                    aria-selected={selected?.kind === 'contact' && selected.id === c.id}
                    tabIndex={0}
                    className={mergeClasses(styles.row, selected?.kind === 'contact' && selected.id === c.id && styles.rowSelected)}
                    onClick={() => setSelected({ kind: 'contact', id: c.id })}
                    onKeyDown={(k) => k.key === 'Enter' && setSelected({ kind: 'contact', id: c.id })}
                  >
                    <Avatar name={contactName(c)} size={32} />
                    <span className={styles.lines}>
                      <Text truncate wrap={false}>
                        {orderedName(c, peopleOrder) || contactName(c) || '(No name)'}
                      </Text>
                      {(c.emailAddresses[0]?.address || c.companyName) && (
                        <Text size={200} className={styles.sub} truncate wrap={false}>
                          {c.emailAddresses[0]?.address || c.companyName}
                        </Text>
                      )}
                    </span>
                  </li>
                ))}
                {directory.length > 0 && (
                  <li className={styles.group} role="presentation">
                    Directory
                  </li>
                )}
                {directory.map((p) => {
                  const on = selected?.kind === 'person' && selected.person.id === p.id;
                  return (
                    <li
                      key={`d:${p.id}`}
                      role="option"
                      aria-selected={on}
                      tabIndex={0}
                      className={mergeClasses(styles.row, on && styles.rowSelected)}
                      onClick={() => setSelected({ kind: 'person', person: p })}
                      onKeyDown={(k) => k.key === 'Enter' && setSelected({ kind: 'person', person: p })}
                    >
                      <Avatar name={p.displayName} size={32} />
                      <span className={styles.lines}>
                        <Text truncate wrap={false}>
                          {p.displayName}
                        </Text>
                        <Text size={200} className={styles.sub} truncate wrap={false}>
                          {personAddress(p)}
                        </Text>
                      </span>
                    </li>
                  );
                })}
              </ul>
            )}
          </section>
        )}
        {view?.kind !== 'lists' &&
          showCard &&
          (contact ? (
            <ContactCard contact={contact} readOnly={readOnly} onBack={narrow ? () => setSelected(null) : undefined} onEdit={() => setForm({ contact })} onDelete={() => setConfirmDelete(contact)} />
          ) : selected?.kind === 'person' ? (
            <section className={styles.card} aria-label={selected.person.displayName}>
              {narrow && <Button onClick={() => setSelected(null)}>Back</Button>}
              <div className={styles.head}>
                <Avatar name={selected.person.displayName} size={72} />
                <span className={styles.lines}>
                  <Text className={styles.name}>{selected.person.displayName}</Text>
                  {selected.person.jobTitle && <Text className={styles.sub}>{selected.person.jobTitle}</Text>}
                </span>
              </div>
              <Divider />
              <div className={styles.detail}>
                <Mail16Regular />
                <Text>{personAddress(selected.person)}</Text>
              </div>
            </section>
          ) : (
            <section className={mergeClasses(styles.card, styles.empty)} aria-label="No contact selected">
              <PersonRegular fontSize={48} />
              <Text>Select a contact to see the details.</Text>
            </section>
          ))}
      </div>
      {showImport && <ImportDialog onImport={importContacts} onClose={() => setShowImport(false)} />}
      {exportList && <ExportDialog contacts={exportList} onClose={() => setExportList(null)} />}
      {form && <ContactForm contact={form.contact} onSave={save} onClose={() => setForm(null)} />}
      {confirmDelete && (
        <ChoiceDialog
          title="Delete contact"
          text={`${confirmDelete.displayName || 'This contact'} will be moved to Deleted Items.`}
          confirm="Delete"
          onConfirm={() => {
            const c = confirmDelete;
            setConfirmDelete(null);
            void remove(c);
          }}
          onCancel={() => setConfirmDelete(null)}
        />
      )}
    </div>
  );
}

function ContactCard({ contact: c, readOnly, onBack, onEdit, onDelete }: { contact: Contact; readOnly?: boolean; onBack?: () => void; onEdit: () => void; onDelete: () => void }) {
  const styles = useStyles();
  const phones = [
    ...(c.mobilePhone ? [{ label: 'Mobile', value: c.mobilePhone }] : []),
    ...c.businessPhones.map((p) => ({ label: 'Work', value: p })),
    ...c.homePhones.map((p) => ({ label: 'Home', value: p })),
  ];
  const work = [c.jobTitle, c.department, c.companyName].filter(Boolean).join(', ');
  const addresses = [
    { label: 'Work', value: addressText(c.businessAddress) },
    { label: 'Home', value: addressText(c.homeAddress) },
    { label: 'Other', value: addressText(c.otherAddress) },
  ].filter((a) => a.value);
  return (
    <section className={styles.card} aria-label={c.displayName || 'Contact'}>
      {onBack && <Button onClick={onBack}>Back</Button>}
      <div className={styles.head}>
        <Avatar name={contactName(c)} size={72} />
        <span className={styles.lines}>
          <Text className={styles.name}>{contactName(c) || '(No name)'}</Text>
          {work && <Text className={styles.sub}>{work}</Text>}
        </span>
        <span style={{ flex: 1 }} />
        {!readOnly && (
          <>
            <Button icon={<Edit20Regular />} onClick={onEdit}>
              Edit
            </Button>
            <Button icon={<Delete20Regular />} onClick={onDelete}>
              Delete
            </Button>
          </>
        )}
      </div>
      <Divider />
      <div className={styles.detail}>
        {c.emailAddresses.map((e) => [<Mail16Regular key={`i:${e.address}`} />, <Text key={e.address}>{e.address}</Text>])}
        {phones.map((p, i) => [<Phone16Regular key={`pi:${i}`} />, <Text key={`p:${i}`}>{`${p.label}: ${p.value}`}</Text>])}
        {work && [<Building16Regular key="wi" />, <Text key="w">{work}</Text>]}
        {addresses.map((a) => [<Location16Regular key={`ai:${a.label}`} />, <Text key={`a:${a.label}`}>{`${a.label}: ${a.value}`}</Text>])}
        {c.birthday && [<Gift16Regular key="bi" />, <Text key="b">{new Date(c.birthday).toLocaleDateString(undefined, { timeZone: 'UTC', year: 'numeric', month: 'long', day: 'numeric' })}</Text>]}
        {c.personalNotes && [<Note16Regular key="ni" />, <Text key="n" className={styles.notes}>{c.personalNotes}</Text>]}
      </div>
    </section>
  );
}

function viewKey(v: PeopleViewKind | null): string {
  if (!v) return '';
  return v.kind === 'folder' ? `f:${v.id}` : v.kind === 'category' ? `c:${v.name}` : v.kind;
}

function viewTitle(v: PeopleViewKind | null, folders: ContactFolder[]): string {
  if (!v) return 'Contacts';
  switch (v.kind) {
    case 'favorites':
      return 'Favorites';
    case 'lists':
      return 'Your contact lists';
    case 'deleted':
      return 'Deleted';
    case 'category':
      return v.name;
    default: {
      const f = folders.find((x) => x.id === v.id);
      return f?.wellKnownName === 'contacts' ? 'Your contacts' : (f?.displayName ?? 'Contacts');
    }
  }
}

interface NavEntry {
  view: PeopleViewKind;
  /** A group heading (365: the "Categories" group): not selectable. */
  heading?: boolean;
  label: string;
  depth: number;
  icon: ReactElement;
}

/** The left tree like 365's: Your contacts (and its folders), Favorites, Your contact lists, Deleted (and the contact
 * folders below Deleted Items), then the categories. */
export function navEntries(folders: ContactFolder[], categories: string[]): NavEntry[] {
  const main = folders.find((f) => f.wellKnownName === 'contacts');
  const out: NavEntry[] = [];
  if (main) out.push({ view: { kind: 'folder', id: main.id }, label: 'Your contacts', depth: 0, icon: <PersonRegular fontSize={16} /> });
  for (const f of folders.filter((x) => x !== main && !x.inDeletedItems)) out.push({ view: { kind: 'folder', id: f.id }, label: f.displayName, depth: 1, icon: <PersonRegular fontSize={16} /> });
  out.push({ view: { kind: 'favorites' }, label: 'Favorites', depth: 0, icon: <Star16Regular /> });
  out.push({ view: { kind: 'lists' }, label: 'Your contact lists', depth: 0, icon: <People16Regular /> });
  out.push({ view: { kind: 'deleted' }, label: 'Deleted', depth: 0, icon: <Delete16Regular /> });
  for (const f of folders.filter((x) => x.inDeletedItems)) out.push({ view: { kind: 'folder', id: f.id }, label: f.displayName, depth: 1, icon: <PersonRegular fontSize={16} /> });
  // 365 lists the master categories as their own "Categories" group at the root level, not below Deleted.
  if (categories.length) out.push({ view: { kind: 'category', name: '' }, heading: true, label: 'Categories', depth: 0, icon: <Tag16Regular /> });
  for (const name of categories) out.push({ view: { kind: 'category', name }, label: name, depth: 1, icon: <Tag16Regular /> });
  return out;
}

/** The contacts of a view. `{folder '*'}` is every folder outside Deleted Items (Export). */
async function loadView(api: PeopleApi, v: PeopleViewKind, folders: ContactFolder[], favs: string[]): Promise<Contact[]> {
  const all = async () => (await Promise.all(folders.filter((f) => !f.inDeletedItems).map((f) => api.contacts(f.id)))).flat();
  switch (v.kind) {
    case 'folder':
      return v.id === '*' ? all() : api.contacts(v.id);
    case 'deleted':
      return api.contacts('deleted');
    case 'lists':
      return [];
    case 'favorites':
      return (await all()).filter((c) => favs.includes(c.id)).sort((a, b) => contactName(a).localeCompare(contactName(b)));
    case 'category':
      return (await all()).filter((c) => c.categories.some((x) => x.toLowerCase() === v.name.toLowerCase())).sort((a, b) => contactName(a).localeCompare(contactName(b)));
  }
}
