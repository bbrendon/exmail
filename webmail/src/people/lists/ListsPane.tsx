// "Your contact lists" (analysis/95-webmail.md §7.23): the lists, and the card of the selected list with its members,
// Email, Edit and Delete. Texts: 365 owamail locale (G0B3Yd "Your contact lists", InZ1Mb, vjw4nb, gg22Pb, bEGAXd, uZ9QO).

import { Avatar, Button, Divider, MessageBar, MessageBarBody, Spinner, Text, makeStyles, mergeClasses, tokens } from '@fluentui/react-components';
import { Delete20Regular, Dismiss16Regular, Edit20Regular, Mail20Regular, People20Regular } from '@fluentui/react-icons';
import { useCallback, useEffect, useMemo, useState } from 'react';
import { useNavigate } from 'react-router-dom';
import { useApi } from '../../api/context';
import { useDebouncedLiveEvents } from '../../api/live';
import type { EmailAddress } from '../../api/types';
import { ChoiceDialog } from '../../calendar/ChoiceDialog';
import { owa } from '../../theme';
import { PeopleApi, type Contact } from '../api';
import { createDraftFor, queuePendingDraft } from '../composeHook';
import { ContactListsApi, listRecipients, listSummary, toMemberInputs, type ContactList } from './api';
import { ListEditor } from './ListEditor';

const useStyles = makeStyles({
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
  head: { padding: '12px 16px 8px', fontWeight: tokens.fontWeightSemibold, flexShrink: 0 },
  rows: { flex: 1, overflowY: 'auto', listStyle: 'none', margin: 0, padding: '0 4px 8px' },
  note: { padding: '8px 12px', color: tokens.colorNeutralForeground3 },
  row: { display: 'flex', alignItems: 'center', gap: tokens.spacingHorizontalS, padding: '6px 8px', borderRadius: tokens.borderRadiusMedium, cursor: 'pointer', ':hover': { backgroundColor: owa('rowHover') } },
  rowSelected: { backgroundColor: owa('rowSelected'), ':hover': { backgroundColor: owa('rowSelected') } },
  lines: { display: 'flex', flexDirection: 'column', minWidth: 0 },
  sub: { color: tokens.colorNeutralForeground3 },
  card: { flex: 1, minWidth: 0, margin: '8px 8px 0 8px', padding: '24px 32px', overflowY: 'auto', borderRadius: `${tokens.borderRadiusXLarge} ${tokens.borderRadiusXLarge} 0 0`, backgroundColor: tokens.colorNeutralBackground1, display: 'flex', flexDirection: 'column', gap: tokens.spacingVerticalM },
  empty: { alignItems: 'center', justifyContent: 'center', color: tokens.colorNeutralForeground3 },
  title: { display: 'flex', alignItems: 'center', gap: tokens.spacingHorizontalL },
  name: { fontSize: tokens.fontSizeBase600, fontWeight: tokens.fontWeightSemibold, lineHeight: tokens.lineHeightBase600 },
  member: { display: 'flex', alignItems: 'center', gap: tokens.spacingHorizontalS, padding: '4px 0' },
});

export interface ListsPaneProps {
  narrow: boolean;
  /** Bumped by the ribbon's "Contact list" item: opens the New contact list dialog. */
  newTick: number;
}

export function ListsPane({ narrow, newTick }: ListsPaneProps) {
  const styles = useStyles();
  const client = useApi();
  const api = useMemo(() => new ContactListsApi(client), [client]);
  const people = useMemo(() => new PeopleApi(client), [client]);
  const navigate = useNavigate();
  const [lists, setLists] = useState<ContactList[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [selected, setSelected] = useState<ContactList | null>(null);
  const [editing, setEditing] = useState<{ list: ContactList | null } | null>(null);
  const [confirm, setConfirm] = useState<ContactList | null>(null);

  const load = useCallback(() => {
    api.lists().then(
      (l) => {
        setLists(l);
        setLoading(false);
        setError(null);
        setSelected((cur) => (cur && l.some((x) => x.id === cur.id) ? cur : null));
      },
      (e: Error) => {
        setError(e.message);
        setLoading(false);
      },
    );
  }, [api]);
  useEffect(load, [load]);
  useDebouncedLiveEvents(() => load());
  useEffect(() => {
    if (newTick > 0) setEditing({ list: null });
  }, [newTick]);

  const open = async (l: ContactList) => {
    try {
      setSelected(await api.get(l.id));
    } catch {
      setError("Couldn't open contact list");
    }
  };

  const edit = async (l: ContactList) => {
    try {
      setEditing({ list: await api.get(l.id) });
    } catch {
      setError("We couldn't open this contact list for editing. Please try again.");
    }
  };

  const save = async (name: string, chosen: EmailAddress[], description: string) => {
    const contacts = await allContacts(people);
    const members = toMemberInputs(chosen, contacts);
    const saved = editing?.list ? await api.update(editing.list.id, { displayName: name, members, description }) : await api.create(name, members, description);
    setEditing(null);
    setSelected(saved);
    load();
  };

  const remove = async (l: ContactList) => {
    try {
      await api.remove(l.id);
      setSelected(null);
      load();
    } catch {
      setError("Couldn't delete one or more contact lists.");
    }
  };

  const dropMember = async (l: ContactList, memberId: string) => {
    try {
      await api.removeMember(l.id, memberId);
      setSelected(await api.get(l.id));
      load();
    } catch (e) {
      setError(e instanceof Error ? e.message : "Couldn't save contact list.");
    }
  };

  const email = async (l: ContactList) => {
    try {
      const full = l.members ? l : await api.get(l.id);
      const id = await createDraftFor(client, listRecipients(full));
      queuePendingDraft(id);
      navigate('/inbox');
    } catch (e) {
      setError(e instanceof Error ? e.message : 'The message could not be created.');
    }
  };

  const showList = !narrow || !selected;
  const showCard = !narrow || !!selected;
  return (
    <>
      {showList && (
        <section className={mergeClasses(styles.list, narrow && styles.listNarrow)} aria-label="Contact lists">
          <Text className={styles.head} as="h2">
            Your contact lists
          </Text>
          {error && (
            <MessageBar intent="error">
              <MessageBarBody>{error}</MessageBarBody>
            </MessageBar>
          )}
          {loading ? (
            <Spinner size="small" style={{ marginTop: 24 }} />
          ) : (
            <ul className={styles.rows} role="listbox" aria-label="Your contact lists">
              {lists.length === 0 && (
                <li className={styles.note} role="presentation">
                  <div>You can email everyone in a contact list at the same time. Your contact lists are private and visible only to you.</div>
                  <div>You haven&apos;t created any contact lists yet.</div>
                  <Button style={{ marginTop: 8 }} onClick={() => setEditing({ list: null })}>
                    New contact list
                  </Button>
                </li>
              )}
              {lists.map((l) => (
                <li
                  key={l.id}
                  role="option"
                  aria-selected={selected?.id === l.id}
                  tabIndex={0}
                  className={mergeClasses(styles.row, selected?.id === l.id && styles.rowSelected)}
                  onClick={() => void open(l)}
                  onKeyDown={(k) => k.key === 'Enter' && void open(l)}
                >
                  <Avatar icon={<People20Regular />} name={l.displayName} size={32} />
                  <span className={styles.lines}>
                    <Text truncate wrap={false}>
                      {l.displayName}
                    </Text>
                    <Text size={200} className={styles.sub} truncate wrap={false}>
                      {listSummary(l.memberCount)}
                    </Text>
                  </span>
                </li>
              ))}
            </ul>
          )}
        </section>
      )}
      {showCard &&
        (selected ? (
          <section className={styles.card} aria-label={selected.displayName}>
            {narrow && <Button onClick={() => setSelected(null)}>Back</Button>}
            <div className={styles.title}>
              <Avatar icon={<People20Regular />} name={selected.displayName} size={72} />
              <span className={styles.lines}>
                <Text className={styles.name}>{selected.displayName}</Text>
                <Text className={styles.sub}>{listSummary(selected.memberCount)}</Text>
              </span>
              <span style={{ flex: 1 }} />
              <Button icon={<Mail20Regular />} disabled={selected.memberCount === 0} onClick={() => void email(selected)}>
                Email
              </Button>
              <Button icon={<Edit20Regular />} onClick={() => void edit(selected)}>
                Edit
              </Button>
              <Button icon={<Delete20Regular />} onClick={() => setConfirm(selected)}>
                Delete
              </Button>
            </div>
            <Divider />
            {(selected.members ?? []).map((m) => (
              <div key={m.id} className={styles.member}>
                <Avatar name={m.name || m.address} size={28} />
                <span className={styles.lines} style={{ flex: 1 }}>
                  <Text truncate wrap={false}>
                    {m.name || m.address}
                  </Text>
                  {m.name && m.name !== m.address && (
                    <Text size={200} className={styles.sub} truncate wrap={false}>
                      {m.address}
                    </Text>
                  )}
                </span>
                <Button appearance="subtle" size="small" icon={<Dismiss16Regular />} aria-label={`Remove ${m.name || m.address} from contact list`} title="Remove from contact list" onClick={() => void dropMember(selected, m.id)} />
              </div>
            ))}
          </section>
        ) : (
          <section className={mergeClasses(styles.card, styles.empty)} aria-label="No contact list selected">
            <People20Regular />
            <Text>Select a contact list to see its members.</Text>
          </section>
        ))}
      {editing && <ListEditor list={editing.list} onSave={save} onClose={() => setEditing(null)} />}
      {confirm && (
        <ChoiceDialog
          title="Delete contact list"
          text={`Do you want to delete the contact list "${confirm.displayName}"? Contacts are not deleted, just the contact list.`}
          confirm="Delete"
          onConfirm={() => {
            const l = confirm;
            setConfirm(null);
            void remove(l);
          }}
          onCancel={() => setConfirm(null)}
        />
      )}
    </>
  );
}

/** Every contact of the mailbox (to tell which chosen address belongs to a contact). */
async function allContacts(people: PeopleApi): Promise<Contact[]> {
  try {
    const folders = await people.folders();
    return (await Promise.all(folders.filter((f) => !f.inDeletedItems).map((f) => people.contacts(f.id)))).flat();
  } catch {
    return [];
  }
}
