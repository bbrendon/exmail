// The Simplified ribbon of Calendar and People (analysis/95-webmail.md §2.2, §2.10, §2.12): 76px; a first row with the
// navigation pane toggle, File and the Home / View / Help tabs, then the command row of the selected tab: a leading
// brand split button ("New event", "New contact") and the commands, those that do not fit in "More options".
// (Mail has its own, mail/MailRibbon.tsx.)

import {
  Button,
  Menu,
  MenuItem,
  MenuList,
  MenuPopover,
  MenuTrigger,
  Overflow,
  OverflowItem,
  SplitButton,
  Tab,
  TabList,
  Toolbar,
  ToolbarButton,
  ToolbarDivider,
  Tooltip,
  makeStyles,
  mergeClasses,
  tokens,
  useIsOverflowGroupVisible,
  useIsOverflowItemVisible,
  useOverflowMenu,
  type MenuButtonProps,
} from '@fluentui/react-components';
import { MoreHorizontal20Regular, Navigation20Regular } from '@fluentui/react-icons';
import { useState, type ReactElement } from 'react';
import { ClassicGroup, ClassicRow, LargeSplit, LayoutSwitcher } from '../mail/ClassicRibbon';
import type { Command } from '../mail/MailRibbon';
import { useLocalPrefs } from '../settings/local';
import { owa } from '../theme';

const useStyles = makeStyles({
  root: { height: '76px', flexShrink: 0, marginRight: '8px', display: 'flex', flexDirection: 'column', minWidth: 0 },
  row1: { height: '31px', display: 'flex', alignItems: 'center', paddingLeft: '8px' },
  hamburger: { minWidth: '40px', width: '40px', height: '32px', marginLeft: '6px', padding: '3px 9px' },
  file: { minWidth: 'auto', height: '31px', padding: '0 10px', marginLeft: '3px', fontWeight: tokens.fontWeightRegular },
  tabs: { padding: 0 },
  tab: { padding: '6px', margin: '2px', borderRadius: tokens.borderRadiusMedium, height: '27px' },
  row2: { marginTop: '9px', height: '32px', display: 'flex', alignItems: 'center', paddingLeft: '12px', minWidth: 0, gap: tokens.spacingHorizontalXS },
  toolbar: { flex: 1, minWidth: 0, padding: 0, overflow: 'hidden', flexWrap: 'nowrap' },
  item: { display: 'inline-flex', flexShrink: 0 },
  command: { whiteSpace: 'nowrap', fontWeight: tokens.fontWeightRegular },
  // The calendar view switcher: gray icons; the selected view has a neutral background (§2.10).
  gray: { '& svg': { color: owa('ribbonGray') } },
  pressed: { backgroundColor: owa('ribbonPressed'), ':hover': { backgroundColor: owa('ribbonPressed') } },
  lead: { flexShrink: 0, '& button': { whiteSpace: 'nowrap' } },
  divider: { flexShrink: 0 },
});

export interface RibbonCommand {
  id: string;
  group: string;
  label: string;
  icon: ReactElement;
  disabled?: boolean;
  onClick?: () => void;
  /** A toggle (the calendar views): shown with aria-pressed. */
  pressed?: boolean;
  gray?: boolean;
  /** Commands with a menu. */
  menu?: { id: string; label: string; onClick: () => void }[];
}

export interface RibbonLead {
  label: string;
  icon: ReactElement;
  onClick: () => void;
  /** The split half's menu. */
  menu: { id: string; label: string; icon?: ReactElement; onClick: () => void; disabled?: boolean }[];
  menuLabel: string;
}

function OverflowMenuItem({ command: c }: { command: RibbonCommand }) {
  const visible = useIsOverflowItemVisible(c.id);
  if (visible) return null;
  return (
    <MenuItem icon={c.icon} disabled={c.disabled} onClick={c.onClick}>
      {c.label}
    </MenuItem>
  );
}

function MoreOptions({ commands }: { commands: RibbonCommand[] }) {
  const { ref, isOverflowing } = useOverflowMenu<HTMLButtonElement>();
  return (
    <Menu>
      <MenuTrigger disableButtonEnhancement>
        <Tooltip content="More options" relationship="label">
          <ToolbarButton ref={ref} icon={<MoreHorizontal20Regular />} disabled={!isOverflowing} />
        </Tooltip>
      </MenuTrigger>
      <MenuPopover>
        <MenuList>
          {commands.map((c) => (
            <OverflowMenuItem key={c.id} command={c} />
          ))}
        </MenuList>
      </MenuPopover>
    </Menu>
  );
}

function GroupDivider({ group }: { group: string }) {
  const styles = useStyles();
  const visible = useIsOverflowGroupVisible(group);
  if (visible === 'hidden') return null;
  return <ToolbarDivider className={styles.divider} />;
}

function CommandButton({ command: c }: { command: RibbonCommand }) {
  const styles = useStyles();
  const className = mergeClasses(styles.command, c.gray && styles.gray, c.pressed && styles.pressed);
  if (c.menu) {
    return (
      <Menu>
        <MenuTrigger disableButtonEnhancement>
          <ToolbarButton className={className} icon={c.icon} disabled={c.disabled}>
            {c.label}
          </ToolbarButton>
        </MenuTrigger>
        <MenuPopover>
          <MenuList>
            {c.menu.map((m) => (
              <MenuItem key={m.id} onClick={m.onClick}>
                {m.label}
              </MenuItem>
            ))}
          </MenuList>
        </MenuPopover>
      </Menu>
    );
  }
  return (
    <ToolbarButton className={className} icon={c.icon} disabled={c.disabled} onClick={c.onClick} aria-pressed={c.pressed}>
      {c.label}
    </ToolbarButton>
  );
}

function CommandRow({ commands, label }: { commands: RibbonCommand[]; label: string }) {
  const styles = useStyles();
  const groups: string[] = [];
  for (const c of commands) if (!groups.includes(c.group)) groups.push(c.group);
  return (
    <Overflow padding={40}>
      <Toolbar className={styles.toolbar} aria-label={label}>
        {groups.map((g, gi) => [
          ...commands
            .filter((c) => c.group === g)
            .map((c) => (
              <OverflowItem key={c.id} id={c.id} groupId={g}>
                <div className={styles.item}>
                  <CommandButton command={c} />
                </div>
              </OverflowItem>
            )),
          gi < groups.length - 1 ? <GroupDivider key={`d:${g}`} group={g} /> : null,
        ])}
        <MoreOptions commands={commands} />
      </Toolbar>
    </Overflow>
  );
}

export type RibbonTabName = 'home' | 'view' | 'help';

export interface AppRibbonProps {
  navOpen: boolean;
  onToggleNav: () => void;
  lead: RibbonLead;
  home: RibbonCommand[];
  view: RibbonCommand[];
  help: RibbonCommand[];
  /** Names of the groups in the Classic layout (`RibbonCommand.group` to the text under the group). */
  groupLabels?: Record<string, string>;
}

/** A command as the Classic row shows it: a large button over its label (Outlook's Calendar and People tabs). */
function classicCommand(c: RibbonCommand): Command {
  return { id: c.id, group: c.group, label: c.label, icon: c.icon, disabled: c.disabled, onClick: c.onClick, pressed: c.pressed, large: true, menu: c.menu };
}

export function AppRibbon({ navOpen, onToggleNav, lead, home, view, help, groupLabels = {} }: AppRibbonProps) {
  const styles = useStyles();
  const classic = useLocalPrefs().ribbon === 'classic';
  const [tab, setTab] = useState<RibbonTabName>('home');
  const commands = tab === 'home' ? home : tab === 'view' ? view : help;
  const tabLabel = tab === 'home' ? 'Home' : tab === 'view' ? 'View' : 'Help';
  const leadButton = (
    <Menu positioning="below-start">
      <MenuTrigger disableButtonEnhancement>
        {(triggerProps: MenuButtonProps) => (
          <SplitButton
            className={styles.lead}
            appearance="primary"
            icon={lead.icon}
            menuButton={{ ...triggerProps, 'aria-label': lead.menuLabel }}
            primaryActionButton={{ onClick: lead.onClick }}
          >
            {lead.label}
          </SplitButton>
        )}
      </MenuTrigger>
      <MenuPopover>
        <MenuList>
          {lead.menu.map((m) => (
            <MenuItem key={m.id} icon={m.icon} onClick={m.onClick} disabled={m.disabled}>
              {m.label}
            </MenuItem>
          ))}
        </MenuList>
      </MenuPopover>
    </Menu>
  );
  return (
    <div className={styles.root} role="region" aria-label="Ribbon" style={{ height: classic ? '136px' : '76px' }}>
      <div className={styles.row1}>
        <Tooltip content={navOpen ? 'Hide navigation pane' : 'Show navigation pane'} relationship="label">
          <Button appearance="subtle" className={styles.hamburger} icon={<Navigation20Regular />} onClick={onToggleNav} aria-expanded={navOpen} />
        </Tooltip>
        <Button appearance="subtle" className={styles.file} disabled>
          File
        </Button>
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
        {!classic && tab === 'home' && leadButton}
        {classic ? (
          <ClassicRow
            key={tab}
            commands={commands.map(classicCommand)}
            label={tabLabel}
            groupLabels={groupLabels}
            isLarge={() => true}
            lead={
              tab === 'home' ? (
                <ClassicGroup label="New">
                  <LargeSplit
                    icon={lead.icon}
                    label={lead.label}
                    onClick={lead.onClick}
                    menu={<>{lead.menu.map((m) => <MenuItem key={m.id} icon={m.icon} onClick={m.onClick} disabled={m.disabled}>{m.label}</MenuItem>)}</>}
                    menuLabel="Expand to see more New options"
                  />
                </ClassicGroup>
              ) : undefined
            }
          />
        ) : (
          <CommandRow key={tab} commands={commands} label={tabLabel} />
        )}
        <Toolbar aria-label="Ribbon layout" style={{ padding: 0, flexShrink: 0, alignSelf: classic ? 'flex-end' : undefined }}>
          <LayoutSwitcher classic={classic} />
        </Toolbar>
      </div>
    </div>
  );
}
