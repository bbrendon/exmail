// "Keyboard shortcuts": the Outlook scheme's shortcuts of Mail (shortcuts.ts), opened by "?" and the Help tab, and from
// Settings > General > Accessibility.

import { Button, Dialog, DialogActions, DialogBody, DialogContent, DialogSurface, DialogTitle, makeStyles, tokens } from '@fluentui/react-components';
import { shellVars, type ThemeName } from '../theme';
import { SHORTCUT_GROUPS } from './shortcuts';

const useStyles = makeStyles({
  table: { borderCollapse: 'collapse', width: '100%', marginBottom: tokens.spacingVerticalM },
  group: { textAlign: 'left', fontWeight: tokens.fontWeightSemibold, padding: `${tokens.spacingVerticalS} 0 ${tokens.spacingVerticalXS}` },
  keys: { fontFamily: tokens.fontFamilyMonospace, whiteSpace: 'nowrap', paddingLeft: tokens.spacingHorizontalL, textAlign: 'right' },
});

export function ShortcutsDialog({ open, onClose, theme }: { open: boolean; onClose: () => void; theme?: ThemeName }) {
  const styles = useStyles();
  return (
    <Dialog open={open} onOpenChange={(_, d) => !d.open && onClose()}>
      <DialogSurface style={theme ? shellVars(theme) : undefined} data-testid="shortcuts-dialog">
        <DialogBody>
          <DialogTitle>Keyboard shortcuts</DialogTitle>
          <DialogContent>
            {SHORTCUT_GROUPS.map((g) => (
              <table key={g.title} className={styles.table} aria-label={g.title}>
                <thead>
                  <tr>
                    <th colSpan={2} className={styles.group}>
                      {g.title}
                    </th>
                  </tr>
                </thead>
                <tbody>
                  {g.rows.map(([what, keys]) => (
                    <tr key={what}>
                      <td>{what}</td>
                      <td className={styles.keys}>{keys}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            ))}
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" onClick={onClose}>
              Close
            </Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}
