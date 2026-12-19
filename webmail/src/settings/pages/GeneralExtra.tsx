// Settings > General: Notifications and Distribution groups.

import { Button, Checkbox, Dialog, DialogActions, DialogBody, DialogContent, DialogSurface, DialogTitle, Spinner, Text, makeStyles, tokens } from '@fluentui/react-components';
import { useEffect, useState } from 'react';
import type { DistributionGroup, SettingsApi } from '../api';
import { invalidateNotifications, playChime } from '../notify';
import { Hint, Page, SectionHeading, errorText, usePageState } from '../parts';

const useStyles = makeStyles({
  list: { listStyle: 'none', padding: 0, margin: '8px 0', maxWidth: '640px' },
  item: { display: 'flex', alignItems: 'center', gap: '8px', padding: '6px 8px', borderBottom: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}` },
  grow: { flex: 1, minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' },
  muted: { color: tokens.colorNeutralForeground3 },
});

// ------------------------------------------------------------------------------------------- Notifications

type Permission = NotificationPermission | 'unsupported';

function browserPermission(): Permission {
  return typeof Notification === 'undefined' ? 'unsupported' : Notification.permission;
}

export function NotificationsPage({ api }: { api: SettingsApi }) {
  const [permission, setPermission] = useState<Permission>(browserPermission);
  const state = usePageState(
    () => api.page('notifications'),
    async (v) => {
      const s = await api.updatePage('notifications', v);
      invalidateNotifications();
      return s;
    },
  );
  const v = state.value;
  return (
    <Page title="Notifications" state={state}>
      {v && (
        <>
          <SectionHeading>New mail</SectionHeading>
          <Hint>These choices are kept with your mailbox. Notifications appear while Outlook is open in this browser.</Hint>
          <Checkbox
            label="Show a desktop notification when new mail arrives in the Inbox"
            checked={v.desktop}
            onChange={(_, d) => {
              state.set({ desktop: d.checked === true });
              // The browser asks once, from this click.
              if (d.checked === true && permission === 'default') void Notification.requestPermission().then(setPermission);
            }}
          />
          {v.desktop && permission === 'denied' && <Hint>Notifications are blocked for this site. Allow them in your browser's site settings.</Hint>}
          {v.desktop && permission === 'unsupported' && <Hint>This browser does not support desktop notifications.</Hint>}
          <Checkbox label="Play a sound when new mail arrives" checked={v.sound} onChange={(_, d) => state.set({ sound: d.checked === true })} />
          {v.sound && (
            <div>
              <Button size="small" onClick={playChime}>
                Play sound
              </Button>
            </div>
          )}
        </>
      )}
    </Page>
  );
}

// ------------------------------------------------------------------------------------------- Distribution groups

export function groupRole(g: Pick<DistributionGroup, 'isOwner' | 'isMember'>): string {
  return g.isOwner && g.isMember ? 'Owner and member' : g.isOwner ? 'Owner' : 'Member';
}

export function DistributionGroupsPage({ api }: { api: SettingsApi }) {
  const styles = useStyles();
  const [groups, setGroups] = useState<DistributionGroup[]>();
  const [error, setError] = useState<string>();
  const [leaving, setLeaving] = useState<DistributionGroup | null>(null);
  useEffect(() => {
    api.distributionGroups().then(setGroups, (e: unknown) => setError(errorText(e)));
  }, [api]);
  const owned = groups?.filter((g) => g.isOwner) ?? [];
  const member = groups?.filter((g) => g.isMember && !g.isOwner) ?? [];
  const section = (title: string, list: DistributionGroup[]) => (
    <>
      <SectionHeading>{title}</SectionHeading>
      {list.length === 0 ? (
        <Text className={styles.muted}>None</Text>
      ) : (
        <ul className={styles.list} aria-label={title}>
          {list.map((g) => (
            <li key={g.id} className={styles.item}>
              <div className={styles.grow}>
                <Text block>{g.displayName}</Text>
                {g.mail && <Text className={styles.muted}>{g.mail}</Text>}
              </div>
              <Text className={styles.muted}>{groupRole(g)}</Text>
              {g.canLeave && (
                <Button size="small" onClick={() => setLeaving(g)}>
                  Leave
                </Button>
              )}
            </li>
          ))}
        </ul>
      )}
    </>
  );
  return (
    <Page title="Distribution groups">
      <Hint>Groups you belong to and groups you own. You can leave a group when its owner allows it.</Hint>
      {error && <Text role="alert">{error}</Text>}
      {!groups && !error && <Spinner size="small" label="Loading..." />}
      {groups && (
        <>
          {section('Groups I own', owned)}
          {section('Groups I belong to', member)}
        </>
      )}
      <Dialog open={leaving !== null} onOpenChange={(_, d) => !d.open && setLeaving(null)}>
        <DialogSurface>
          <DialogBody>
            <DialogTitle>Leave {leaving?.displayName}?</DialogTitle>
            <DialogContent>You will stop receiving the messages sent to this group.</DialogContent>
            <DialogActions>
              <Button
                appearance="primary"
                onClick={() => {
                  const g = leaving;
                  setLeaving(null);
                  if (g) api.joinGroup(g.id, false).then(setGroups, (e: unknown) => setError(errorText(e)));
                }}
              >
                Leave
              </Button>
              <Button onClick={() => setLeaving(null)}>Cancel</Button>
            </DialogActions>
          </DialogBody>
        </DialogSurface>
      </Dialog>
    </Page>
  );
}
