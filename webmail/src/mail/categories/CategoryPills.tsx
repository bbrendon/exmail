// Category pills of a list row and of the reading pane: the category's name on its colour (a category not in the master
// list, or without a colour, is outlined).

import { makeStyles, mergeClasses, tokens } from '@fluentui/react-components';
import type { MasterCategory } from '../../api/types';
import { categoryColor } from './colors';

const useStyles = makeStyles({
  row: { display: 'flex', flexWrap: 'nowrap', gap: '4px', minWidth: 0, overflow: 'hidden' },
  wrap: { flexWrap: 'wrap' },
  pill: {
    display: 'inline-flex',
    alignItems: 'center',
    height: '16px',
    padding: '0 6px',
    borderRadius: '8px',
    fontSize: tokens.fontSizeBase100,
    lineHeight: '16px',
    fontWeight: tokens.fontWeightSemibold,
    whiteSpace: 'nowrap',
    flexShrink: 0,
    maxWidth: '140px',
    overflow: 'hidden',
    textOverflow: 'ellipsis',
    boxSizing: 'border-box',
  },
  large: { height: '20px', lineHeight: '20px', padding: '0 8px', borderRadius: '10px', fontSize: tokens.fontSizeBase200 },
  plain: { border: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke1}`, color: tokens.colorNeutralForeground2 },
});

export function CategoryPills({ names, master, large, wrap }: { names?: readonly string[]; master: readonly MasterCategory[]; large?: boolean; wrap?: boolean }) {
  const styles = useStyles();
  if (!names || names.length === 0) return null;
  return (
    <span className={mergeClasses(styles.row, wrap && styles.wrap)} data-testid="category-pills">
      {names.map((n) => {
        const m = master.find((c) => c.displayName.toLowerCase() === n.toLowerCase());
        const color = categoryColor(m?.color);
        const plain = color.id === 'none';
        return (
          <span
            key={n}
            className={mergeClasses(styles.pill, large && styles.large, plain && styles.plain)}
            style={plain ? undefined : { backgroundColor: color.bg, color: color.fg }}
            data-category={n}
            data-color={color.id}
            title={n}
          >
            {n}
          </span>
        );
      })}
    </span>
  );
}
