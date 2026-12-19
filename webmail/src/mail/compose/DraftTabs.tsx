// The draft-tab strip at the bottom of the reading area (analysis/95-webmail.md §2.7): a "Draft: subject" chip for each
// message being written, the one shown highlighted. Closing a chip keeps the draft (it stays in Drafts), the chip
// itself is a Fluent InteractionTag (primary: switch to the draft; secondary: Close).

import { InteractionTag, InteractionTagPrimary, InteractionTagSecondary, TagGroup, makeStyles, tokens } from '@fluentui/react-components';
import { Mail20Regular } from '@fluentui/react-icons';

export interface DraftTab {
  /** The draft's id on the server. */
  id: string;
  subject: string;
}

const useStyles = makeStyles({
  strip: {
    flexShrink: 0,
    minHeight: '42px',
    boxSizing: 'border-box',
    padding: '4px 0 0 8px',
    display: 'flex',
    alignItems: 'flex-start',
    columnGap: '6px',
    overflowX: 'auto',
    backgroundColor: tokens.colorNeutralBackground1,
    borderTop: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}`,
  },
  tab: { width: '200px', height: '32px', padding: '0 7px', borderRadius: '4px', flexShrink: 0 },
  active: { backgroundColor: tokens.colorBrandBackground2, fontWeight: tokens.fontWeightSemibold, borderRadius: '4px 0 4px 4px' },
});

/** The chip's text: Outlook's "Draft: subject" (a draft without a subject shows "(No subject)"). */
export function tabLabel(subject: string): string {
  return `Draft: ${subject.trim() || '(No subject)'}`;
}

export function DraftTabs({ tabs, activeId, onSelect, onClose }: { tabs: DraftTab[]; activeId?: string; onSelect: (t: DraftTab) => void; onClose: (t: DraftTab) => void }) {
  const styles = useStyles();
  if (tabs.length === 0) return null;
  return (
    <TagGroup role="tablist" aria-label="Drafts" className={styles.strip} data-testid="draft-tabs" onDismiss={(_, d) => {
      const t = tabs.find((x) => x.id === d.value);
      if (t) onClose(t);
    }}>
      {tabs.map((t) => (
        <InteractionTag key={t.id} value={t.id} className={t.id === activeId ? `${styles.tab} ${styles.active}` : styles.tab} shape="rounded" appearance="filled">
          <InteractionTagPrimary role="tab" aria-selected={t.id === activeId} icon={<Mail20Regular />} onClick={() => onSelect(t)} title={tabLabel(t.subject)}>
            {tabLabel(t.subject)}
          </InteractionTagPrimary>
          <InteractionTagSecondary aria-label={`Close ${tabLabel(t.subject)}`} />
        </InteractionTag>
      ))}
    </TagGroup>
  );
}
