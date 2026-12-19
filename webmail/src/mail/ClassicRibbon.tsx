// The Classic ribbon of Mail (analysis/95-webmail.md §2.3): the command row is 100px tall (the region is 136px with the
// tab row), made of groups, each with its commands as large buttons (a 32px icon over a 12px label, with a chevron when
// the command has a menu) or small ones (icon and label in a row, up to three stacked) and the group's name in 10px
// below, a thin divider between groups. Commands that do not fit scroll: "Scroll ribbon right" / "left" paddles at the
// ends (`#RightPaddle`, 24x100). The commands are the same `Command` list the Simplified ribbon shows (MailRibbon.tsx).

import { Menu, MenuGroup, MenuGroupHeader, MenuItemRadio, MenuList, MenuPopover, MenuTrigger, Toolbar, ToolbarButton, Tooltip, makeStyles, mergeClasses, tokens } from '@fluentui/react-components';
import { ChevronDown12Regular, ChevronDown20Regular, ChevronLeft16Regular, ChevronRight16Regular, ChevronUp20Regular } from '@fluentui/react-icons';
import { Fragment, useCallback, useEffect, useRef, useState, type ReactElement, type ReactNode } from 'react';
import { owa } from '../theme';
import { saveLocalPrefs } from '../settings/local';
import { MenuEntries, type Command } from './MailRibbon';

const useStyles = makeStyles({
  wrap: { flex: 1, minWidth: 0, height: '100px', position: 'relative', display: 'flex' },
  scroller: { flex: 1, minWidth: 0, display: 'flex', overflowX: 'hidden', overflowY: 'hidden', flexWrap: 'nowrap', padding: 0, alignItems: 'stretch' },
  group: { display: 'flex', flexDirection: 'column', flexShrink: 0, padding: '0 4px', borderRight: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}` },
  body: { display: 'flex', flex: 1, minHeight: 0, alignItems: 'flex-start', columnGap: '2px', paddingTop: '4px' },
  col: { display: 'flex', flexDirection: 'column', rowGap: '2px', justifyContent: 'flex-start' },
  label: { fontSize: '10px', lineHeight: '14px', height: '18px', color: tokens.colorNeutralForeground2, textAlign: 'center', whiteSpace: 'nowrap', paddingTop: '2px' },
  large: {
    flexDirection: 'column',
    minWidth: '52px',
    height: '72px',
    padding: '4px 6px',
    rowGap: '2px',
    justifyContent: 'flex-start',
    fontWeight: tokens.fontWeightRegular,
    fontSize: '12px',
    lineHeight: '16px',
    whiteSpace: 'normal',
    '& svg': { width: '32px', height: '32px' },
  },
  largeText: { display: 'flex', flexDirection: 'column', alignItems: 'center', textAlign: 'center', maxWidth: '76px' },
  small: { minWidth: 'auto', height: '24px', justifyContent: 'flex-start', padding: '0 6px', fontWeight: tokens.fontWeightRegular, fontSize: '12px', whiteSpace: 'nowrap', '& svg': { width: '16px', height: '16px' } },
  blue: { '& svg': { color: owa('customBlueForeground1') } },
  pressed: { backgroundColor: owa('ribbonPressed'), ':hover': { backgroundColor: owa('ribbonPressed') } },
  paddle: {
    position: 'absolute',
    top: 0,
    height: '100px',
    width: '24px',
    minWidth: '24px',
    padding: 0,
    zIndex: 1,
    backgroundColor: tokens.colorNeutralBackground1,
    border: `1px solid ${tokens.colorNeutralStroke1}`,
    borderRadius: '2px',
  },
  right: { right: 0 },
  left: { left: 0 },
});

type Cell = { kind: 'large'; c: Command } | { kind: 'col'; cs: Command[] };

/** A group's commands in columns: each large command alone, small ones stacked three high. */
export function cellsOf(commands: Command[], isLarge: (c: Command) => boolean): Cell[] {
  const cells: Cell[] = [];
  for (const c of commands) {
    if (isLarge(c)) cells.push({ kind: 'large', c });
    else {
      const last = cells[cells.length - 1];
      if (last?.kind === 'col' && last.cs.length < 3) last.cs.push(c);
      else cells.push({ kind: 'col', cs: [c] });
    }
  }
  return cells;
}

function Button({ c, large }: { c: Command; large: boolean }) {
  const styles = useStyles();
  const className = mergeClasses(large ? styles.large : styles.small, c.blue && styles.blue, c.pressed && styles.pressed);
  const text: ReactNode = large ? (
    <span className={styles.largeText}>
      <span>{c.label}</span>
      {c.menu && <ChevronDown12Regular aria-hidden />}
    </span>
  ) : c.iconOnly ? undefined : (
    c.label
  );
  const iconOnly = !large && c.iconOnly;
  if (c.menu) {
    return (
      <Menu>
        <MenuTrigger disableButtonEnhancement>
          <ToolbarButton className={className} icon={c.icon} disabled={c.disabled || c.menu.length === 0} aria-label={iconOnly ? c.label : undefined} title={iconOnly ? c.label : undefined}>
            {text}
          </ToolbarButton>
        </MenuTrigger>
        <MenuPopover>
          <MenuList>
            <MenuEntries entries={c.menu} />
          </MenuList>
        </MenuPopover>
      </Menu>
    );
  }
  return (
    <ToolbarButton
      className={className}
      icon={c.icon}
      disabled={c.disabled}
      onClick={c.onClick}
      aria-pressed={c.pressed}
      aria-label={iconOnly ? c.label : undefined}
      title={iconOnly ? c.label : undefined}
      onMouseDown={(e) => e.preventDefault()}
    >
      {text}
    </ToolbarButton>
  );
}

/** A group of the row with its name under it. */
export function ClassicGroup({ label, children }: { label: string; children: ReactNode }) {
  const styles = useStyles();
  return (
    <div role="group" aria-label={label} className={styles.group}>
      <div className={styles.body}>{children}</div>
      <div className={styles.label}>{label}</div>
    </div>
  );
}

/** A large split button ("New mail"): the command above, its menu's chevron below. */
export function LargeSplit({ icon, label, onClick, disabled, menu, menuLabel }: { icon: ReactElement; label: string; onClick?: () => void; disabled?: boolean; menu: ReactElement; menuLabel: string }) {
  const styles = useStyles();
  return (
    <div className={styles.col} style={{ alignItems: 'center' }}>
      <ToolbarButton className={mergeClasses(styles.large, styles.blue)} style={{ height: '56px' }} icon={icon} disabled={disabled} onClick={onClick}>
        <span className={styles.largeText}>{label}</span>
      </ToolbarButton>
      <Menu>
        <MenuTrigger disableButtonEnhancement>
          <ToolbarButton className={styles.small} style={{ height: '16px', justifyContent: 'center' }} icon={<ChevronDown12Regular />} aria-label={menuLabel} />
        </MenuTrigger>
        <MenuPopover>
          <MenuList>{menu}</MenuList>
        </MenuPopover>
      </Menu>
    </div>
  );
}

export interface ClassicRowProps {
  commands: Command[];
  label: string;
  /** Names of the groups (`Command.group` to the text under the group). */
  groupLabels: Record<string, string>;
  isLarge: (c: Command) => boolean;
  /** A leading group, before the commands (Home: New mail). */
  lead?: ReactElement;
}

export function ClassicRow({ commands, label, groupLabels, isLarge, lead }: ClassicRowProps) {
  const styles = useStyles();
  const scroller = useRef<HTMLDivElement>(null);
  const [edges, setEdges] = useState({ left: false, right: false });
  const measure = useCallback(() => {
    const el = scroller.current;
    if (!el) return;
    setEdges({ left: el.scrollLeft > 0, right: el.scrollLeft + el.clientWidth < el.scrollWidth - 1 });
  }, []);
  useEffect(() => {
    measure();
    const el = scroller.current;
    if (!el || typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, [measure, commands.length]);
  const groups: string[] = [];
  for (const c of commands) if (!groups.includes(c.group)) groups.push(c.group);
  return (
    <div className={styles.wrap}>
      {edges.left && (
        <button type="button" id="LeftPaddle" className={mergeClasses(styles.paddle, styles.left)} aria-label="Scroll ribbon left" onClick={() => scroller.current?.scrollBy({ left: -300, behavior: 'smooth' })}>
          <ChevronLeft16Regular />
        </button>
      )}
      <Toolbar className={styles.scroller} aria-label={label} ref={scroller} onScroll={measure}>
        {lead}
        {groups.map((g) => (
          <div key={g} role="group" aria-label={groupLabels[g] ?? g} className={styles.group}>
            <div className={styles.body}>
              {cellsOf(
                commands.filter((c) => c.group === g),
                isLarge,
              ).map((cell, i) =>
                cell.kind === 'large' ? (
                  <Button key={cell.c.id} c={cell.c} large />
                ) : (
                  <div key={`col${i}`} className={styles.col}>
                    {cell.cs.map((c) => (
                      <Fragment key={c.id}>
                        <Button c={c} large={false} />
                      </Fragment>
                    ))}
                  </div>
                ),
              )}
            </div>
            <div className={styles.label}>{groupLabels[g] ?? g}</div>
          </div>
        ))}
      </Toolbar>
      {edges.right && (
        <button type="button" id="RightPaddle" className={mergeClasses(styles.paddle, styles.right)} aria-label="Scroll ribbon right" onClick={() => scroller.current?.scrollBy({ left: 300, behavior: 'smooth' })}>
          <ChevronRight16Regular />
        </button>
      )}
    </div>
  );
}


/** The ribbon's "Switch layouts" button and its Classic / Simplified menu (Mail, Calendar and People share the choice). */
export function LayoutSwitcher({ classic }: { classic: boolean }) {
  return (
    <Menu positioning="below-end">
      <MenuTrigger disableButtonEnhancement>
        <Tooltip content="Switch layouts" relationship="label">
          <ToolbarButton id="RibbonModeToggle" aria-label="Switch layouts" icon={classic ? <ChevronUp20Regular /> : <ChevronDown20Regular />} />
        </Tooltip>
      </MenuTrigger>
      <MenuPopover>
        <MenuList>
          <MenuGroup>
            <MenuGroupHeader>Ribbon layout</MenuGroupHeader>
            <MenuItemRadio name="ribbon" value="classic" onClick={() => saveLocalPrefs({ ribbon: 'classic' })}>
              Classic ribbon
            </MenuItemRadio>
            <MenuItemRadio name="ribbon" value="simplified" onClick={() => saveLocalPrefs({ ribbon: 'simplified' })}>
              Simplified ribbon
            </MenuItemRadio>
          </MenuGroup>
        </MenuList>
      </MenuPopover>
    </Menu>
  );
}
