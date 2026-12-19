// Settings > Mail > Customize actions ("Quick actions" `mIKPIe`): "Customize your most frequently used actions. Quick
// actions appear beside sender names and subject lines in your message list." (`X_GoD`); "A maximum of four quick
// actions are supported at this time." (`ACAKqb`). Kept by crates/ex-webmail/src/viewconfig.rs.

import { Checkbox, Text, makeStyles, tokens } from '@fluentui/react-components';
import { Archive20Regular, Delete20Regular, Flag20Regular, FolderArrowRight20Regular, Mail20Regular, Pin20Regular } from '@fluentui/react-icons';
import type { ReactNode } from 'react';
import { MAX_QUICK_ACTIONS } from '../../mail/automation/api';
import { useCustomizeActionsDoc } from '../../mail/automation/docs';
import { Hint, Page } from '../parts';
import { useState } from 'react';

/** The actions a row can show (the list's hover actions: Delete, Archive, Flag, Pin, Mark as read / unread). */
// 365's six boxes, in its order and words (mail.runtime.m: "Move to a folder" `m1WMYd`, "Archive" `DFmoi`; the others are the
// list's own action names). Swipe right / left (`NEOmld`, `w7oCCe`: "when you use a touchscreen") is for touch devices: not built.
export const QUICK_ACTION_CHOICES: { id: string; label: string; icon: ReactNode }[] = [
  { id: 'move', label: 'Move to a folder', icon: <FolderArrowRight20Regular /> },
  { id: 'read', label: 'Mark as read/unread', icon: <Mail20Regular /> },
  { id: 'flag', label: 'Flag/Unflag', icon: <Flag20Regular /> },
  { id: 'pin', label: 'Pin/Unpin', icon: <Pin20Regular /> },
  { id: 'archive', label: 'Archive', icon: <Archive20Regular /> },
  { id: 'delete', label: 'Delete', icon: <Delete20Regular /> },
];

const useStyles = makeStyles({
  preview: { display: 'flex', alignItems: 'center', columnGap: '12px', padding: '10px 12px', margin: '12px 0', maxWidth: '520px', border: `1px solid ${tokens.colorNeutralStroke2}`, borderRadius: tokens.borderRadiusMedium, backgroundColor: tokens.colorNeutralBackground1 },
  previewText: { flex: 1, minWidth: 0 },
  previewIcons: { display: 'flex', columnGap: '8px', color: tokens.colorNeutralForeground2 },
  grid: { display: 'grid', gridTemplateColumns: 'repeat(2, minmax(0, 260px))', columnGap: '16px', marginTop: '12px' },
});

export function CustomizeActionsPage() {
  const styles = useStyles();
  const { doc, loaded, save } = useCustomizeActionsDoc();
  const [error, setError] = useState<string>();
  const chosen = doc.quickActions;
  const toggle = (id: string, on: boolean) => {
    const next = on ? [...chosen, id] : chosen.filter((x) => x !== id);
    setError(undefined);
    void save({ quickActions: next }).catch(() => setError("Couldn't save the quick actions."));
  };
  return (
    <Page title="Customize actions" noFooter>
      <Hint>Customize your most frequently used actions. Quick actions appear beside sender names and subject lines in your message list.</Hint>
      {/* The message surface as the list shows it: sender, subject and the chosen actions on hover. */}
      <div className={styles.preview} aria-label="Preview of a message in the list">
        <span className={styles.previewText}>
          <Text weight="semibold" block>
            Sender name
          </Text>
          <Text size={200} block>
            Subject line of the message
          </Text>
        </span>
        <span className={styles.previewIcons}>{QUICK_ACTION_CHOICES.filter((c) => chosen.includes(c.id)).map((c) => <span key={c.id} title={c.label}>{c.icon}</span>)}</span>
      </div>
      {loaded && (
        <div role="group" aria-label="Quick actions" className={styles.grid}>
          {QUICK_ACTION_CHOICES.map((c) => (
            <Checkbox key={c.id} label={c.label} checked={chosen.includes(c.id)} disabled={!chosen.includes(c.id) && chosen.length >= MAX_QUICK_ACTIONS} onChange={(_, d) => toggle(c.id, d.checked === true)} />
          ))}
        </div>
      )}
      <Text size={200} block style={{ marginTop: 8, color: tokens.colorNeutralForeground3 }}>
        A maximum of four quick actions are supported at this time.
      </Text>
      {error && <Text style={{ color: tokens.colorPaletteRedForeground1 }}>{error}</Text>}
    </Page>
  );
}
