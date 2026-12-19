// The "Other Emails (n)" rollup row at the top of the Focused list (see focusedBar.ts). The count of unread Other messages comes
// with the folder (`unreadOtherItemCount`); the senders are read from Other's newest unread messages.

import { Button, makeStyles, tokens } from '@fluentui/react-components';
import { Dismiss16Regular } from '@fluentui/react-icons';
import { useEffect, useRef, useState } from 'react';
import { useApi } from '../api/context';
import { newSenders, nextBar, rollupSenders, rollupTitle } from './focusedBar';
import { DEFAULT_SORT, viewQuery } from './listView';

const useStyles = makeStyles({
  bar: {
    display: 'flex',
    alignItems: 'center',
    columnGap: tokens.spacingHorizontalS,
    minHeight: '48px',
    padding: `${tokens.spacingVerticalXS} ${tokens.spacingHorizontalM}`,
    cursor: 'pointer',
    borderBottom: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}`,
    ':hover': { backgroundColor: tokens.colorNeutralBackground1Hover },
  },
  text: { display: 'flex', flexDirection: 'column', minWidth: 0, flex: 1 },
  title: { fontWeight: tokens.fontWeightSemibold, color: tokens.colorBrandForeground1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' },
  senders: { fontSize: tokens.fontSizeBase200, color: tokens.colorNeutralForeground3, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' },
});

export function FocusedBar({ folderKey, unread, active, onOpenOther }: { folderKey: string; unread: number; active: boolean; onOpenOther: () => void }) {
  const styles = useStyles();
  const api = useApi();
  const base = useRef<number | undefined>(undefined);
  const [names, setNames] = useState<string[]>([]);
  const [fresh, setFresh] = useState(0);
  useEffect(() => {
    base.current = undefined;
    setNames([]);
  }, [folderKey]);
  useEffect(() => {
    if (!active) {
      // Other is shown (or Focused Inbox is off): what is unread there has been seen.
      base.current = unread;
      setNames([]);
      return;
    }
    const { base: b, fresh: n } = nextBar(base.current, unread);
    base.current = b;
    setFresh(n);
    if (n <= 0) {
      setNames([]);
      return;
    }
    let live = true;
    api.messages(folderKey, 20, 0, viewQuery('other', 'all', DEFAULT_SORT)).then(
      (page) => live && setNames(newSenders(page.value, n)),
      () => undefined,
    );
    return () => {
      live = false;
    };
  }, [api, folderKey, unread, active]);
  if (!active || names.length === 0) return null;
  return (
    <div className={styles.bar} role="button" tabIndex={0} aria-label={`${rollupTitle(fresh)} ${rollupSenders(names)}`} data-testid="other-bar" onClick={onOpenOther} onKeyDown={(e) => e.key === 'Enter' && onOpenOther()}>
      <div className={styles.text}>
        <span className={styles.title}>{rollupTitle(fresh)}</span>
        <span className={styles.senders} title={rollupSenders(names)}>{rollupSenders(names)}</span>
      </div>
      <Button
        appearance="transparent"
        size="small"
        aria-label="Dismiss"
        icon={<Dismiss16Regular />}
        onClick={(e) => {
          e.stopPropagation();
          base.current = unread;
          setNames([]);
        }}
      />
    </div>
  );
}
