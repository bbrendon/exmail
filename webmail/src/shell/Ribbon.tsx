// The ribbon of Calendar and People (analysis/95-webmail.md §2.2, §2.10, §2.12): a first row with the navigation pane
// toggle and the Home / View / Help tabs (no File: 365's Calendar and People have none), then the command row of the
// selected tab, drawn as live 365 draws it (captures calendar-ribbon-*, people-ribbon-home): Classic as large buttons in
// groups, Simplified as one row of 32px buttons, those that do not fit in "More options". The views give one list of
// commands per tab (`CGroup`s); both layouts are drawn from it. (Mail has its own, mail/MailRibbon.tsx.)

import { Button, Tab, TabList, Toolbar, Tooltip, makeStyles, tokens } from '@fluentui/react-components';
import { Navigation20Regular } from '@fluentui/react-icons';
import { useState } from 'react';
import { ClassicRow, LayoutSwitcher, SimpleRow, type CGroup, type CItem } from '../mail/ClassicRibbon';
import { useLocalPrefs } from '../settings/local';

const useStyles = makeStyles({
  root: { height: '76px', flexShrink: 0, marginRight: '8px', display: 'flex', flexDirection: 'column', minWidth: 0 },
  row1: { height: '31px', display: 'flex', alignItems: 'center', paddingLeft: '8px' },
  hamburger: { minWidth: '40px', width: '40px', height: '32px', marginLeft: '6px', padding: '3px 10px', justifyContent: 'flex-start', position: 'relative', fontSize: '14px', fontWeight: tokens.fontWeightSemibold },
  tabs: { padding: 0 },
  tab: { padding: '6px', margin: '2px', borderRadius: tokens.borderRadiusMedium, height: '27px', fontSize: '14px' },
  row2: { marginTop: '9px', height: '32px', display: 'flex', alignItems: 'center', paddingLeft: '12px', minWidth: 0, gap: tokens.spacingHorizontalXS },
});

export type RibbonTabName = 'home' | 'view' | 'help';

export interface AppRibbonProps {
  navOpen: boolean;
  onToggleNav: () => void;
  home: CGroup[];
  view: CGroup[];
  help?: CGroup[];
}

/** The Simplified row of a tab: the groups' commands in a line, the leading one brand-coloured. */
function simpleOf(groups: CGroup[]): CItem[] {
  return groups.flatMap((g) => g.cols.flatMap((x) => ('rows' in x ? x.rows.flat() : Array.isArray(x) ? x : [x])).map((c) => ({ ...c, group: g.id, width: undefined, icon: c.iconSm ?? c.icon, iconOnly: false, primary: c.lead })));
}

export function AppRibbon({ navOpen, onToggleNav, home, view, help = [] }: AppRibbonProps) {
  const styles = useStyles();
  const classic = useLocalPrefs().ribbon === 'classic';
  const [tab, setTab] = useState<RibbonTabName>('home');
  const groups = tab === 'home' ? home : tab === 'view' ? view : help;
  const tabLabel = tab === 'home' ? 'Home' : tab === 'view' ? 'View' : 'Help';
  return (
    <div className={styles.root} role="region" aria-label="Ribbon" style={{ height: classic ? '136px' : '76px' }}>
      <div className={styles.row1}>
        <Tooltip content={navOpen ? 'Hide navigation pane' : 'Show navigation pane'} relationship="label">
          <Button appearance="subtle" className={styles.hamburger} icon={<Navigation20Regular />} onClick={onToggleNav} aria-expanded={navOpen}>
            <span style={{ position: 'absolute', width: 0, height: 0, overflow: 'hidden' }}>{navOpen ? 'Hide navigation pane' : 'Show navigation pane'}</span>
          </Button>
        </Tooltip>
        <TabList className={styles.tabs} size="small" aria-label="Ribbon tabs" selectedValue={tab} onTabSelect={(_, d) => setTab(d.value as RibbonTabName)}>
          <Tab className={styles.tab} value="home">
            Home
          </Tab>
          <Tab className={styles.tab} value="view">
            View
          </Tab>
          <Tab className={styles.tab} value="help">
            Help
          </Tab>
        </TabList>
      </div>
      <div className={styles.row2} style={classic ? { marginTop: '5px', height: '100px', alignItems: 'flex-start', paddingLeft: '4px' } : undefined}>
        {classic ? <ClassicRow key={tab} groups={groups} label={tabLabel} /> : <SimpleRow key={tab} items={simpleOf(groups)} label={tabLabel} />}
        <Toolbar aria-label="Ribbon layout" style={{ padding: 0, flexShrink: 0, alignSelf: classic ? 'flex-end' : undefined }}>
          <LayoutSwitcher classic={classic} />
        </Toolbar>
      </div>
    </div>
  );
}
