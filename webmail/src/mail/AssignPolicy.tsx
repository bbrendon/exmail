// "Assign policy" (365 locale fjwYUe / gKJ1n; menu builder module 840177 `Cmd` 616 for messages, the folder menu's own):
// the personal retention tags of the mailbox's policy (visible, not archive; 365 `rD`: `IsVisible && !IsArchive`), the
// one in effect checked, and "Use parent folder policy" (aDt2xb) that clears it. The tags are
// `GET /me/settings/retentionPolicies`, the current one and the change are `.../retentionPolicy` of the message or folder
// (crates/ex-webmail retention.rs; Exchange PolicyTagHelper.SetPolicyTagForDelete* / RetentionTagPropertyBase).

import { Menu, MenuItem, MenuItemRadio, MenuList, MenuPopover, MenuTrigger, Spinner } from '@fluentui/react-components';
import { useEffect, useState, type ReactElement } from 'react';
import { useApi } from '../api/context';
import { SettingsApi, type RetentionTag } from '../settings/api';

interface PolicyState {
  id: string | null;
  isExplicit: boolean;
}

/** The tags a user may assign, by name (365 sorts them with `rI.A`). */
export function assignableTags(tags: RetentionTag[]): RetentionTag[] {
  return tags.filter((t) => t.type === 'Personal' && !t.isArchive).sort((a, b) => a.name.localeCompare(b.name));
}

const NONE = 'parent';

function Choices({ kind, id, onError }: { kind: 'message' | 'folder'; id: string; onError: (text: string) => void }) {
  const api = useApi();
  const [tags, setTags] = useState<RetentionTag[] | null>(null);
  const [current, setCurrent] = useState<string>(NONE);
  const base = kind === 'message' ? `/me/messages/${encodeURIComponent(id)}` : `/me/mailFolders/${encodeURIComponent(id)}`;

  useEffect(() => {
    let live = true;
    void Promise.all([new SettingsApi(api).retentionPolicies().catch(() => [] as RetentionTag[]), api.request<PolicyState>(`${base}/retentionPolicy`).catch(() => null)]).then(([t, s]) => {
      if (!live) return;
      setTags(assignableTags(t));
      setCurrent(s?.isExplicit && s.id ? s.id : NONE);
    });
    return () => {
      live = false;
    };
  }, [api, base]);

  const choose = (value: string) => {
    setCurrent(value);
    api.request<PolicyState>(`${base}/retentionPolicy`, { method: 'POST', body: { retentionId: value === NONE ? null : value } }).catch(() => onError("Couldn't apply retention policy"));
  };

  if (!tags) return <Spinner size="tiny" style={{ padding: 8 }} />;
  return (
    <MenuList checkedValues={{ policy: [current] }} onCheckedValueChange={(_, d) => choose(d.checkedItems[0] ?? NONE)}>
      {tags.map((t) => (
        <MenuItemRadio key={t.id} name="policy" value={t.id}>
          {t.name}
        </MenuItemRadio>
      ))}
      <MenuItemRadio name="policy" value={NONE}>
        Use parent folder policy
      </MenuItemRadio>
    </MenuList>
  );
}

/** The "Assign policy" submenu of a message's Advanced actions or of the folder menu. */
export function AssignPolicySubmenu({ kind, id, onError, role, minWidth }: { kind: 'message' | 'folder'; id: string; onError: (text: string) => void; role?: 'button'; minWidth?: number }): ReactElement {
  return (
    <Menu>
      <MenuTrigger disableButtonEnhancement>
        <MenuItem {...(role ? { role } : {})}>Assign policy</MenuItem>
      </MenuTrigger>
      <MenuPopover style={minWidth ? { minWidth } : undefined}>
        <Choices kind={kind} id={id} onError={onError} />
      </MenuPopover>
    </Menu>
  );
}
