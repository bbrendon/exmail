// Settings > Account: Email account, Shared with me, Categories and Storage (Automatic replies is in Mail.tsx).

import {
  Button,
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
  Persona,
  ProgressBar,
  Spinner,
  Text,
  makeStyles,
  tokens,
} from '@fluentui/react-components';
import { Delete20Regular } from '@fluentui/react-icons';
import { useCallback, useEffect, useState } from 'react';
import type { User } from '../../api/types';
import { mailboxUrl } from '../../mailbox';
import { CATEGORY_COLORS, categoryColor } from '../../mail/categories/colors';
import { useMasterCategories } from '../../mail/categories/store';
import type { AccountInfo, SettingsApi, SharedMailbox, StorageInfo } from '../api';
import { formatBytes } from '../format';
import { Hint, Page, SectionHeading, errorText } from '../parts';

const useStyles = makeStyles({
  list: { listStyle: 'none', padding: 0, margin: '8px 0', maxWidth: '640px' },
  item: { display: 'flex', alignItems: 'center', gap: '8px', padding: '6px 8px', borderBottom: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}` },
  grow: { flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' },
  muted: { color: tokens.colorNeutralForeground3 },
  swatch: { width: '16px', height: '16px', borderRadius: tokens.borderRadiusSmall, flexShrink: 0, border: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke1}` },
  row: { display: 'flex', gap: '8px', alignItems: 'flex-end', flexWrap: 'wrap', margin: '8px 0 12px' },
  bar: { maxWidth: '480px', margin: '8px 0' },
});

/** Loads once; the page shows the spinner or the error until then. */
function useLoaded<T>(load: () => Promise<T>): { value: T | undefined; error?: string; reload: () => void } {
  const [value, setValue] = useState<T>();
  const [error, setError] = useState<string>();
  const [n, setN] = useState(0);
  useEffect(() => {
    let live = true;
    load().then(
      (v) => live && setValue(v),
      (e: unknown) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
    // `load` is a closure over a stable api: the page reloads on `reload` only.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [n]);
  return { value, error, reload: useCallback(() => setN((x) => x + 1), []) };
}

// ------------------------------------------------------------------------------------------- Email account

export function EmailAccountPage({ api, user }: { api: SettingsApi; user: User }) {
  const styles = useStyles();
  const [info, setInfo] = useState<AccountInfo>();
  const [storage, setStorage] = useState<StorageInfo>();
  useEffect(() => {
    api.accountInfo().then(setInfo, () => undefined);
    api.storage().then(setStorage, () => undefined);
  }, [api]);
  return (
    <Page title="Email account">
      <Persona name={info?.displayName ?? (user.displayName || user.mail)} secondaryText={user.mail} size="huge" avatar={{ color: 'colorful' }} />
      <SectionHeading>Email address</SectionHeading>
      <Text>{user.mail}</Text>
      {info && info.aliases.filter((a) => a.toLowerCase() !== user.mail.toLowerCase()).length > 0 && (
        <>
          <SectionHeading>Also known as</SectionHeading>
          <ul className={styles.list} aria-label="Email aliases">
            {info.aliases
              .filter((a) => a.toLowerCase() !== user.mail.toLowerCase())
              .map((a) => (
                <li key={a} className={styles.item}>
                  {a}
                </li>
              ))}
          </ul>
        </>
      )}
      {storage && (
        <>
          <SectionHeading>Storage</SectionHeading>
          <Text>{storageSummary(storage)}</Text>
        </>
      )}
    </Page>
  );
}

/** "1.2 MB used of 2 GB" or "1.2 MB used" for a mailbox without a limit. */
export function storageSummary(s: Pick<StorageInfo, 'sizeInBytes' | 'prohibitSendReceiveQuota' | 'prohibitSendQuota' | 'issueWarningQuota'>): string {
  const limit = s.prohibitSendReceiveQuota ?? s.prohibitSendQuota ?? s.issueWarningQuota;
  return limit ? `${formatBytes(s.sizeInBytes)} used of ${formatBytes(limit)}` : `${formatBytes(s.sizeInBytes)} used. There is no limit on this mailbox.`;
}

// ------------------------------------------------------------------------------------------- Shared with me

export function accessText(m: Pick<SharedMailbox, 'fullAccess' | 'sendAs' | 'sendOnBehalf'>): string {
  const r = [m.fullAccess && 'Full access', m.sendAs && 'Send as', m.sendOnBehalf && 'Send on behalf'].filter(Boolean);
  return r.join(', ') || 'Folder access';
}

export function SharedWithMePage({ api }: { api: SettingsApi }) {
  const styles = useStyles();
  const { value, error } = useLoaded(() => api.sharedWithMe());
  return (
    <Page title="Shared with me">
      <Hint>Mailboxes other people or the administrator gave you access to.</Hint>
      {error && <Text role="alert">{error}</Text>}
      {!value && !error && <Spinner size="small" label="Loading..." />}
      {value && value.length === 0 && <Text>No one has shared a mailbox with you.</Text>}
      {value && value.length > 0 && (
        <ul className={styles.list} aria-label="Shared mailboxes">
          {value.map((m) => (
            <li key={m.mail} className={styles.item}>
              <Persona name={m.displayName} secondaryText={m.mail} avatar={{ color: 'colorful' }} className={styles.grow} />
              <Text className={styles.muted}>{accessText(m)}</Text>
              {m.fullAccess && (
                <Button as="a" href={mailboxUrl(m.mail)} target="_blank" rel="noopener">
                  Open
                </Button>
              )}
            </li>
          ))}
        </ul>
      )}
    </Page>
  );
}

// ------------------------------------------------------------------------------------------- Categories

export function CategoriesPage() {
  const styles = useStyles();
  const cats = useMasterCategories();
  const [name, setName] = useState('');
  const [color, setColor] = useState(CATEGORY_COLORS[0].id);
  const [error, setError] = useState<string>();
  const run = async (f: () => Promise<unknown>) => {
    setError(undefined);
    try {
      await f();
    } catch (e) {
      setError(errorText(e));
    }
  };
  return (
    <Page title="Categories">
      <Hint>Categories you create here are available to Outlook and every other mail client of this mailbox.</Hint>
      {error && <Text role="alert">{error}</Text>}
      <div className={styles.row}>
        <Field label="Name">
          <Input value={name} maxLength={255} onChange={(_, d) => setName(d.value)} />
        </Field>
        <Field label="Color">
          <Dropdown value={categoryColor(color).name} selectedOptions={[color]} onOptionSelect={(_, d) => d.optionValue && setColor(d.optionValue)} listbox={{ style: { maxHeight: 280 } }}>
            {CATEGORY_COLORS.map((c) => (
              <Option key={c.id} value={c.id} text={c.name}>
                <span className={styles.swatch} style={{ backgroundColor: c.bg, display: 'inline-block', marginRight: 8, verticalAlign: 'middle' }} />
                {c.name}
              </Option>
            ))}
          </Dropdown>
        </Field>
        <Button
          appearance="primary"
          disabled={!name.trim()}
          onClick={() =>
            void run(async () => {
              await cats.create(name.trim(), color);
              setName('');
            })
          }
        >
          Add category
        </Button>
      </div>
      {cats.list.length === 0 ? (
        <Text>You have no categories yet.</Text>
      ) : (
        <ul className={styles.list} aria-label="Categories">
          {cats.list.map((c) => (
            <li key={c.id} className={styles.item}>
              <span className={styles.swatch} style={{ backgroundColor: categoryColor(c.color).bg }} />
              <Text className={styles.grow}>{c.displayName}</Text>
              <Dropdown aria-label={`Color of ${c.displayName}`} value={categoryColor(c.color).name} selectedOptions={[c.color]} onOptionSelect={(_, d) => d.optionValue && void run(() => cats.recolor(c.id, d.optionValue!))} listbox={{ style: { maxHeight: 280 } }} style={{ minWidth: 140 }}>
                {CATEGORY_COLORS.map((x) => (
                  <Option key={x.id} value={x.id}>
                    {x.name}
                  </Option>
                ))}
              </Dropdown>
              <Button appearance="subtle" icon={<Delete20Regular />} aria-label={`Delete ${c.displayName}`} onClick={() => void run(() => cats.remove(c.id))} />
            </li>
          ))}
        </ul>
      )}
    </Page>
  );
}

// ------------------------------------------------------------------------------------------- Storage

export function StoragePage({ api }: { api: SettingsApi }) {
  const styles = useStyles();
  const { value, error, reload } = useLoaded(() => api.storage());
  const [empty, setEmpty] = useState<{ id: string; name: string } | null>(null);
  const [failed, setFailed] = useState<string>();
  const limit = value ? (value.prohibitSendReceiveQuota ?? value.prohibitSendQuota ?? value.issueWarningQuota) : null;
  const folders = value ? [...value.folders].sort((a, b) => b.sizeInBytes - a.sizeInBytes) : [];
  const emptiable = (f: { wellKnownName: string | null }) => f.wellKnownName === 'deleteditems' || f.wellKnownName === 'junkemail';
  return (
    <Page title="Storage">
      {error && <Text role="alert">{error}</Text>}
      {failed && <Text role="alert">{failed}</Text>}
      {!value && !error && <Spinner size="small" label="Loading..." />}
      {value && (
        <>
          <Text block>{storageSummary(value)}</Text>
          {limit ? <ProgressBar className={styles.bar} aria-label="Mailbox storage used" value={Math.min(1, value.sizeInBytes / limit)} /> : null}
          {value.status !== 'BelowLimit' && <Text role="alert">Your mailbox is over a storage limit ({value.status}). Delete items to free up space.</Text>}
          <Hint>
            {value.itemCount} items. Recoverable items (deleted items kept for recovery): {value.recoverableItemCount} items, {formatBytes(value.recoverableItemsSizeInBytes)}.
          </Hint>
          <SectionHeading>Folders</SectionHeading>
          <ul className={styles.list} aria-label="Folder sizes">
            {folders.map((f) => (
              <li key={f.id} className={styles.item}>
                <Text className={styles.grow}>{f.displayName}</Text>
                <Text className={styles.muted}>{f.totalItemCount} items</Text>
                <Text style={{ minWidth: 72, textAlign: 'right' }}>{formatBytes(f.sizeInBytes)}</Text>
                {emptiable(f) && (
                  <Button size="small" disabled={f.totalItemCount === 0} onClick={() => setEmpty({ id: f.id, name: f.displayName })}>
                    Empty
                  </Button>
                )}
              </li>
            ))}
          </ul>
        </>
      )}
      <Dialog open={empty !== null} onOpenChange={(_, d) => !d.open && setEmpty(null)}>
        <DialogSurface>
          <DialogBody>
            <DialogTitle>Empty {empty?.name}?</DialogTitle>
            <DialogContent>All items in {empty?.name} will be permanently deleted.</DialogContent>
            <DialogActions>
              <Button
                appearance="primary"
                onClick={() => {
                  const f = empty;
                  setEmpty(null);
                  if (!f) return;
                  setFailed(undefined);
                  api.emptyFolder(f.id).then(reload, (e: unknown) => setFailed(errorText(e)));
                }}
              >
                Empty
              </Button>
              <Button onClick={() => setEmpty(null)}>Cancel</Button>
            </DialogActions>
          </DialogBody>
        </DialogSurface>
      </Dialog>
    </Page>
  );
}
