// Settings > Mail > Retention policies (read-only): the policy tags of the mailbox, as 365's page lists them ("Retention policies"
// `Iyplnb`, "Retention policies let you control how long items in your mailbox will be saved. The following list shows the
// retention policies and archive policies that are currently available to you." `kqD1Pb`; the default policy text `CdNcrc`).
// Adding tags needs the Exchange admin tools
// (Set-RetentionPolicy), so the page has no "Add new policy" (`UJxOI`).

import { Text, makeStyles, tokens } from '@fluentui/react-components';
import { useEffect, useState } from 'react';
import type { RetentionTag, SettingsApi } from '../api';
import { Hint, Page, SectionHeading, errorText } from '../parts';

const useStyles = makeStyles({
  table: { width: '100%', maxWidth: '760px', borderCollapse: 'collapse', marginTop: '8px' },
  th: { textAlign: 'left', padding: '6px 8px', fontWeight: tokens.fontWeightSemibold, borderBottom: `1px solid ${tokens.colorNeutralStroke2}` },
  td: { padding: '6px 8px', verticalAlign: 'top', borderBottom: `1px solid ${tokens.colorNeutralStroke2}` },
  muted: { color: tokens.colorNeutralForeground3 },
});

/** "7 days", "1 year" etc.: the tag's age limit; 0 is "never" (a tag without an age limit). */
export function retentionPeriod(days: number): string {
  if (days <= 0) return 'Never';
  if (days % 365 === 0) return days === 365 ? '1 year' : `${days / 365} years`;
  if (days % 30 === 0 && days >= 60) return `${days / 30} months`;
  return days === 1 ? '1 day' : `${days} days`;
}

/** Exchange's `RetentionActionType` names as the user reads them. */
export function retentionAction(a: string): string {
  switch (a) {
    case 'DeleteAndAllowRecovery':
      return 'Delete (allow recovery)';
    case 'PermanentlyDelete':
      return 'Permanently delete';
    case 'MoveToArchive':
      return 'Move to archive';
    case 'MarkAsPastRetentionLimit':
      return 'Mark as past retention limit';
    default:
      return a === 'None' || !a ? '' : a;
  }
}

function Table({ tags }: { tags: RetentionTag[] }) {
  const styles = useStyles();
  return (
    <table className={styles.table}>
      <thead>
        <tr>
          <th className={styles.th}>Name</th>
          <th className={styles.th}>Retention period</th>
          <th className={styles.th}>Action</th>
          <th className={styles.th}>Description</th>
        </tr>
      </thead>
      <tbody>
        {tags.map((t) => (
          <tr key={t.id}>
            <td className={styles.td}>{t.name}</td>
            <td className={styles.td}>{retentionPeriod(t.retentionDays)}</td>
            <td className={styles.td}>{retentionAction(t.action)}</td>
            <td className={styles.td}>{t.description}</td>
          </tr>
        ))}
      </tbody>
    </table>
  );
}

export function RetentionPoliciesPage({ api }: { api: SettingsApi }) {
  const [tags, setTags] = useState<RetentionTag[]>();
  const [error, setError] = useState<string>();
  useEffect(() => {
    api.retentionPolicies().then(setTags, (e: unknown) => setError(errorText(e)));
  }, [api]);
  const defaults = (tags ?? []).filter((t) => t.type === 'All');
  const folder = (tags ?? []).filter((t) => t.type !== 'All' && t.type !== 'Personal' && !t.isArchive);
  const personal = (tags ?? []).filter((t) => t.type === 'Personal' || (t.isArchive && t.type !== 'All'));
  return (
    <Page title="Retention policies" noFooter>
      <Hint>Retention policies let you control how long items in your mailbox will be saved. The following list shows the retention policies and archive policies that are currently available to you.</Hint>
      {error && <Text style={{ color: tokens.colorPaletteRedForeground1, display: 'block' }}>We couldn't get a list of your retention policies. Please try again.</Text>}
      {tags && tags.length === 0 && <Hint>No retention policies are assigned to your mailbox.</Hint>}
      {defaults.length > 0 && (
        <>
          <SectionHeading>Default policy</SectionHeading>
          <Hint>This policy applies to all folders and items in your mailbox that you don't tag with a different policy. The default policy is assigned by your administrator and can't be changed or removed.</Hint>
          <Table tags={defaults} />
        </>
      )}
      {folder.length > 0 && (
        <>
          <SectionHeading>Folder policies</SectionHeading>
          <Table tags={folder} />
        </>
      )}
      {personal.length > 0 && (
        <>
          <SectionHeading>Personal tags</SectionHeading>
          <Table tags={personal} />
        </>
      )}
    </Page>
  );
}
