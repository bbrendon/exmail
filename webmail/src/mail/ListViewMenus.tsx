// The Filter button and the Sort controls of the list header (analysis/95-webmail.md §2.4.1; logic in listView.ts).

import { Button, Menu, MenuDivider, MenuGroup, MenuGroupHeader, MenuItemRadio, MenuList, MenuPopover, MenuTrigger, Tooltip, makeStyles, mergeClasses, tokens } from '@fluentui/react-components';
import {
  ArrowDownExclamation20Regular,
  ArrowSort20Regular,
  ArrowSortDownLines20Regular,
  ArrowSortUpLines20Regular,
  ArrowUpExclamation20Regular,
  Attach20Regular,
  Calendar20Regular,
  Filter20Regular,
  Flag20Regular,
  Mail20Regular,
  MailUnread20Regular,
  Mention20Regular,
  Send20Regular,
  TextSortAscending20Regular,
  TextSortDescending20Regular,
} from '@fluentui/react-icons';
import { useState, type ReactElement } from 'react';
import { COLUMNS, FILTERS, FILTER_ORDER, directionLabel, pickColumn, type ListFilter, type Sort, type SortColumn } from './listView';

const useStyles = makeStyles({
  button: { minWidth: '32px', flexShrink: 0, color: tokens.colorNeutralForeground2 },
  text: { fontWeight: tokens.fontWeightRegular, paddingLeft: tokens.spacingHorizontalSNudge, paddingRight: tokens.spacingHorizontalSNudge, whiteSpace: 'nowrap' },
});

const FILTER_ICONS: Record<ListFilter, ReactElement> = {
  all: <Mail20Regular />,
  unread: <MailUnread20Regular />,
  flagged: <Flag20Regular />,
  toMe: <Send20Regular />,
  files: <Attach20Regular />,
  mentions: <Mention20Regular />,
  invites: <Calendar20Regular />,
};

/** No filter: opens the menu. With a filter: shows it, and a click takes it off (the menu stays closed). */
export function FilterButton({ filter, onFilter, withLabel }: { filter: ListFilter; onFilter: (f: ListFilter) => void; withLabel: boolean }) {
  const styles = useStyles();
  const [open, setOpen] = useState(false);
  const active = filter !== 'all';
  const label = active ? FILTERS[filter].label : 'Filter';
  return (
    <Menu open={open} onOpenChange={(_, d) => setOpen(d.open && !active)} checkedValues={{ filter: [filter] }} onCheckedValueChange={(_, d) => onFilter(d.checkedItems[0] as ListFilter)}>
      <MenuTrigger disableButtonEnhancement>
        <Tooltip content={label} relationship="label">
          <Button
            id="mailListFilterMenu"
            appearance="subtle"
            className={mergeClasses(styles.button, withLabel && styles.text)}
            icon={active ? FILTER_ICONS[filter] : <Filter20Regular />}
            onClick={active ? () => onFilter('all') : undefined}
          >
            {withLabel ? label : undefined}
          </Button>
        </Tooltip>
      </MenuTrigger>
      <MenuPopover>
        <MenuList>
          {FILTER_ORDER.map((f) => (
            <MenuItemRadio key={f} name="filter" value={f} icon={FILTER_ICONS[f]}>
              {FILTERS[f].label}
            </MenuItemRadio>
          ))}
        </MenuList>
      </MenuPopover>
    </Menu>
  );
}

function directionIcon({ column, desc }: Sort): ReactElement {
  switch (COLUMNS[column].icon) {
    case 'text':
      return desc ? <TextSortDescending20Regular /> : <TextSortAscending20Regular />;
    case 'importance':
      return desc ? <ArrowDownExclamation20Regular /> : <ArrowUpExclamation20Regular />;
    default:
      return desc ? <ArrowSortDownLines20Regular /> : <ArrowSortUpLines20Regular />;
  }
}

/** `wide`: a button that turns the order around and the menu's button with the column's name; else one sort icon. */
export function SortControls({ sort, columns, onSort, wide }: { sort: Sort; columns: readonly SortColumn[]; onSort: (s: Sort) => void; wide: boolean }) {
  const styles = useStyles();
  const by = `By ${COLUMNS[sort.column].label}`;
  const menuButton = wide ? (
    <Button id="mailListSortMenu" appearance="subtle" className={mergeClasses(styles.button, styles.text)}>
      {by}
    </Button>
  ) : (
    <Tooltip content={`Sorted: ${by}`} relationship="label">
      <Button id="mailListSortMenu" appearance="subtle" className={styles.button} icon={<ArrowSort20Regular />} />
    </Tooltip>
  );
  return (
    <>
      {wide && (
        <Tooltip content={`Sorted: ${directionLabel(sort)}`} relationship="label">
          <Button appearance="subtle" className={styles.button} icon={directionIcon(sort)} onClick={() => onSort({ ...sort, desc: !sort.desc })} />
        </Tooltip>
      )}
      <Menu
        checkedValues={{ column: [sort.column], direction: [sort.desc ? 'desc' : 'asc'] }}
        onCheckedValueChange={(_, d) => onSort(d.name === 'column' ? pickColumn(sort, d.checkedItems[0] as SortColumn) : { ...sort, desc: d.checkedItems[0] === 'desc' })}
      >
        <MenuTrigger disableButtonEnhancement>{menuButton}</MenuTrigger>
        <MenuPopover>
          <MenuList>
            <MenuGroup>
              <MenuGroupHeader>Sort by</MenuGroupHeader>
              {columns.map((c) => (
                <MenuItemRadio key={c} name="column" value={c}>
                  {COLUMNS[c].label}
                </MenuItemRadio>
              ))}
            </MenuGroup>
            <MenuDivider />
            <MenuGroup>
              <MenuGroupHeader>Sort order</MenuGroupHeader>
              <MenuItemRadio name="direction" value="asc">
                {COLUMNS[sort.column].asc}
              </MenuItemRadio>
              <MenuItemRadio name="direction" value="desc">
                {COLUMNS[sort.column].dsc}
              </MenuItemRadio>
            </MenuGroup>
          </MenuList>
        </MenuPopover>
      </Menu>
    </>
  );
}
