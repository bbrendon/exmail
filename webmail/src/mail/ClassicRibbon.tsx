// The Classic ribbon (analysis/95-webmail.md §2.3), drawn as live 365 draws it (capture 2026-12-19, viewport 1457x812,
// tests/snap): the command row is 100px tall (the region is 136px with the tab row), made of groups. A large button is
// 40px wide at least and 72px high: a 32px icon 2px from the top, the 12px label (wrapped to the width of its longest
// word) 2px under it and, for a menu, a 12px chevron 4px under the label (inline after the last word when the label has
// several words). A small button is 24px high: a 16px icon, the 12px label (if shown) and an 8px chevron. A split button
// is its command and an "Expand to see ..." button. Labels the browser draws as CSS content (`data-label`) keep the
// accessible text in a visually hidden span, as 365 does (its `innerText` is the command's name).
// Commands that do not fit scroll: "Scroll ribbon right" / "left" paddles at the ends (`#RightPaddle`, 24x100).

import {
  Menu,
  MenuItem,
  MenuList,
  MenuPopover,
  MenuTrigger,
  Overflow,
  OverflowItem,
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
} from '@fluentui/react-components';
import { FlashPlay20Regular, MoreHorizontal20Regular, ChevronDown12Regular, ChevronDown20Regular, ChevronLeft16Regular, ChevronRight16Regular, ChevronUp12Regular } from '@fluentui/react-icons';
import { useCallback, useEffect, useRef, useState, type CSSProperties, type ReactElement, type ReactNode } from 'react';
import { owa } from '../theme';
import { saveLocalPrefs } from '../settings/local';
import { MenuEntries, type Command, type MenuEntry } from './MailRibbon';

export type Cell = { kind: 'large'; c: Command } | { kind: 'col'; cs: Command[] };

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

const useStyles = makeStyles({
  wrap: { flex: 1, minWidth: 0, height: '100px', position: 'relative', display: 'flex' },
  scroller: { flex: 1, minWidth: 0, display: 'flex', overflowX: 'hidden', overflowY: 'hidden', flexWrap: 'nowrap', padding: 0, alignItems: 'stretch' },
  group: { display: 'flex', flexDirection: 'column', flexShrink: 0, padding: '0 4px', borderRight: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}` },
  body: { display: 'flex', flex: 1, minHeight: 0, alignItems: 'flex-start', columnGap: '2px', paddingTop: '4px' },
  col: { display: 'flex', flexDirection: 'column', alignItems: 'flex-start', rowGap: '2px', justifyContent: 'flex-start' },
  row: { display: 'flex', flexDirection: 'row', alignItems: 'flex-start' },
  label: { fontSize: '10px', lineHeight: '14px', height: '18px', color: tokens.colorNeutralForeground2, textAlign: 'center', whiteSpace: 'nowrap', paddingTop: '2px' },
  // Every button: 365's own box, not Fluent's.
  base: {
    position: 'relative',
    boxSizing: 'border-box',
    minWidth: 0,
    margin: 0,
    columnGap: 0,
    rowGap: 0,
    fontWeight: tokens.fontWeightRegular,
    whiteSpace: 'normal',
    overflow: 'visible',
    '& svg': { flexShrink: 0 },
  },
  large: {
    display: 'flex',
    flexDirection: 'column',
    alignItems: 'center',
    justifyContent: 'flex-start',
    minWidth: '40px',
    width: 'min-content',
    height: '72px',
    padding: '0 2px',
    fontSize: '16px',
    lineHeight: '20px',
    '& > svg': { width: '32px', height: '32px', marginTop: '2px' },
  },
  top: { height: '36px', width: '100%', minWidth: '40px' },
  bottom: { height: '36px', width: '100%', minWidth: '40px', padding: '0 2px' },
  small: {
    display: 'flex',
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'flex-start',
    height: '24px',
    paddingLeft: '6px',
    paddingRight: '4px',
    paddingTop: 0,
    paddingBottom: 0,
    fontSize: '12px',
    lineHeight: '16px',
    whiteSpace: 'nowrap',
    '& > svg': { width: '16px', height: '16px' },
  },
  chev: { width: '24px', minWidth: '24px', height: '24px', padding: 0, justifyContent: 'center' },
  lab: { display: 'block', marginTop: '2px', fontSize: '12px', lineHeight: '16px', textAlign: 'center', width: 'min-content', fontWeight: tokens.fontWeightRegular },
  labSmall: { display: 'block', marginTop: 0, textAlign: 'left', width: 'auto', whiteSpace: 'nowrap', paddingRight: '4px' },
  pseudo: { '&::before': { content: 'attr(data-label)' } },
  nowrap: { whiteSpace: 'nowrap' },
  // The accessible text of a button drawn without a real label: 1px, clipped, centred (365's hidden span).
  hid: { position: 'absolute', left: '50%', top: '1px', width: '1px', height: '1px', overflow: 'hidden', whiteSpace: 'nowrap', pointerEvents: 'none' },
  hidMid: { top: '50%' },
  sbtn: {
    display: 'flex',
    flexDirection: 'row',
    alignItems: 'center',
    justifyContent: 'flex-start',
    height: '32px',
    paddingTop: 0,
    paddingBottom: 0,
    fontSize: '14px',
    lineHeight: '20px',
    whiteSpace: 'nowrap',
    '& > svg': { width: '20px', height: '20px' },
  },
  sprimary: { backgroundColor: tokens.colorBrandBackground, color: tokens.colorNeutralForegroundOnBrand, ':hover': { backgroundColor: tokens.colorBrandBackgroundHover, color: tokens.colorNeutralForegroundOnBrand }, '& svg': { color: tokens.colorNeutralForegroundOnBrand } },
  zero: { position: 'absolute', left: 0, top: 0, width: 0, height: 0, overflow: 'hidden', whiteSpace: 'nowrap', pointerEvents: 'none' },
  ghost: { position: 'absolute', opacity: 0, pointerEvents: 'none', display: 'flex' },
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
  gallery: { display: 'flex', flexDirection: 'row', alignItems: 'stretch', height: '60px', border: `1px solid ${tokens.colorNeutralStroke2}`, borderRadius: '4px', boxSizing: 'border-box', marginTop: '2px' },
  radio: { display: 'flex', alignItems: 'flex-start', width: '100px', height: '30px', border: 'none', background: 'transparent', padding: 0, fontFamily: 'inherit', fontSize: '14px', textAlign: 'left', cursor: 'pointer', color: 'inherit', position: 'relative' },
  radioLabel: { position: 'absolute', left: '27px', top: '7px', width: '61px', height: '16px', fontSize: '12px', lineHeight: '16px', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' },
  radioIcon: { position: 'absolute', left: '8px', top: '7px' },
  more: { width: '24px', minWidth: '24px', height: '60px', padding: 0, fontSize: '12px', fontWeight: tokens.fontWeightSemibold, display: 'flex', alignItems: 'flex-start', justifyContent: 'flex-start' },
  combo: { height: '22px', minWidth: 0, padding: '0 4px', fontSize: '12px', lineHeight: '16px', justifyContent: 'flex-start', border: `1px solid ${tokens.colorNeutralStroke1}`, borderRadius: '2px 0 0 2px', fontWeight: tokens.fontWeightRegular, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', boxSizing: 'border-box' },
  comboOpen: { width: '24px', minWidth: '24px', height: '22px', padding: 0, justifyContent: 'flex-start', fontSize: '16px', border: `1px solid ${tokens.colorNeutralStroke1}`, borderLeft: 'none', borderRadius: '0 2px 2px 0', boxSizing: 'border-box', '& > svg': { width: '16px', height: '16px', margin: '3px 0 0 5px' } },
});

/** One command of the Classic ribbon. */
export interface CItem {
  id: string;
  /** The accessible name (365's `aria-label`). */
  name: string;
  /** The visible label (default: the name). */
  label?: string;
  /** The icon, already of the size of the button (32px large, 16px small). */
  icon: ReactElement;
  size: 'large' | 'small';
  /** Small buttons: draw the label next to the icon (default) or the icon alone. */
  iconOnly?: boolean;
  /** The button opens a menu (a chevron after the label unless `noChevron`). */
  noChevron?: boolean;
  menu?: MenuEntry[] | ReactNode;
  /** A split button: the command, and its "Expand to see ..." half with the menu. */
  split?: { name: string; menu: MenuEntry[] | ReactNode; disabled?: boolean; minWidth?: number };
  onClick?: () => void;
  onDoubleClick?: () => void;
  disabled?: boolean;
  pressed?: boolean;
  blue?: boolean;
  /** The icon exists in a filled and a regular variant (365 draws both, one hidden): shown as a second, invisible layer. */
  ghost?: boolean;
  /** Small icon-only button: no 1px hidden label span (365 has none on Strikethrough, Subscript, Align...): a zero-size one. */
  noHid?: boolean;
  /** Width of the button when the text does not decide it. */
  width?: number;
  tip?: string;
  /** Instead of the button: any element. */
  custom?: ReactElement;
  /** Simplified layout: the brand-coloured command (New mail). */
  primary?: boolean;
  /** The leading command (New event): brand-coloured in the Simplified layout. */
  lead?: boolean;
  /** Height of a split's command half when it is not 36px (Paste: 40px). */
  topHeight?: number;
  /** The icon of the Simplified layout (20px); `icon` is the Classic one (32px). */
  iconSm?: ReactElement;
  /** Simplified layout: the group the command belongs to (a divider between groups). */
  group?: string;
  /** Simplified layout: only in the "More options" menu, never a button. */
  overflowOnly?: boolean;
}

export interface CGroup {
  id: string;
  label: string;
  /** A column: one large command, small commands stacked, or rows of small commands (365's Basic text: three rows). */
  cols: (CItem | CItem[] | { rows: CItem[][] })[];
}

type HasMenu = CItem['menu'];
function menuBody(m: NonNullable<HasMenu>): ReactNode {
  return Array.isArray(m) ? <MenuEntries entries={m} /> : m;
}

function Chevron({ small, className, style }: { small?: boolean; className?: string; style?: CSSProperties }) {
  return <ChevronDown12Regular className={className} style={{ ...(small ? { width: 8, height: 8 } : { width: 12, height: 12 }), ...style }} aria-hidden />;
}

function Ghost({ icon, x, y }: { icon: ReactElement; x: number | string; y: number }) {
  const styles = useStyles();
  return (
    <span aria-hidden className={styles.ghost} style={{ left: x, top: y }}>
      {icon}
    </span>
  );
}

/** A button wrapped in its menu (when it has one). */
function Popup({ menu, children, minWidth }: { menu?: HasMenu; children: ReactElement; minWidth?: number }) {
  if (!menu) return children;
  return (
    <Menu>
      <MenuTrigger disableButtonEnhancement>{children}</MenuTrigger>
      <MenuPopover>
        <MenuList style={minWidth ? { minWidth } : undefined}>{menuBody(menu)}</MenuList>
      </MenuPopover>
    </Menu>
  );
}

function menuEmpty(m: HasMenu): boolean {
  return Array.isArray(m) && m.length === 0;
}

function withTip(tip: string | undefined, el: ReactElement): ReactElement {
  return tip ? (
    <Tooltip content={tip} relationship="description">
      {el}
    </Tooltip>
  ) : (
    el
  );
}

/** Re-renders once the web fonts are in (label widths are measured with them). */
function useFontsReady(): void {
  const [, set] = useState(0);
  useEffect(() => {
    let live = true;
    void document.fonts?.ready.then(() => live && set((n) => n + 1));
    return () => {
      live = false;
    };
  }, []);
}

let measureCtx: CanvasRenderingContext2D | null | undefined;
/** The narrowest width at which `text` (12px) fits in two lines: 365 wraps a large button's label to at most two lines. */
export function twoLineWidth(text: string): number | undefined {
  const words = text.split(' ');
  if (words.length < 3 || typeof document === 'undefined') return undefined;
  if (measureCtx === undefined) measureCtx = document.createElement('canvas').getContext('2d');
  const ctx = measureCtx;
  if (!ctx) return undefined;
  const ref = document.querySelector('[aria-label="Ribbon"] button') ?? document.body;
  ctx.font = `400 12px ${getComputedStyle(ref).fontFamily}`;
  let best = Infinity;
  for (let i = 1; i < words.length; i++) best = Math.min(best, Math.max(ctx.measureText(words.slice(0, i).join(' ')).width, ctx.measureText(words.slice(i).join(' ')).width));
  return Math.ceil(best);
}

/** 365's rule: a label of several words, with a chevron, or of a split button is drawn as content (not text). */
function LargeLabel({ c, chevron, ghost }: { c: CItem; chevron: boolean; ghost?: boolean }) {
  const styles = useStyles();
  useFontsReady();
  const text = c.label ?? c.name;
  const words = text.split(' ');
  const wide = twoLineWidth(text);
  if (!chevron && words.length === 1) return <span className={styles.lab}>{text}</span>;
  if (!chevron) return <span className={mergeClasses(styles.lab, styles.pseudo)} style={wide ? { width: wide } : undefined} data-label={text} aria-hidden />;
  if (words.length === 1) {
    return (
      <>
        <span className={mergeClasses(styles.lab, styles.pseudo)} data-label={text} aria-hidden />
        <Chevron style={{ display: 'block', marginTop: 4 }} />
      </>
    );
  }
  return (
    <span className={styles.lab} style={wide ? { width: wide } : undefined} aria-hidden>
      {words.slice(0, -1).map((w, i) => (
        <span key={i} className={styles.pseudo} data-label={`${w} `} />
      ))}
      <span className={styles.nowrap}>
        <span className={styles.pseudo} data-label={words[words.length - 1]} />
        {ghost && (
          <span aria-hidden style={{ position: 'absolute', opacity: 0, display: 'inline-flex', marginTop: 3 }}>
            <ChevronDown12Regular style={{ width: 12, height: 13 }} />
          </span>
        )}
        <Chevron style={{ display: 'inline-block', verticalAlign: 'top', marginTop: 4 }} />
      </span>
    </span>
  );
}

function LargeButton({ c }: { c: CItem }) {
  const styles = useStyles();
  const chevron = !!c.menu && !c.noChevron;
  const words = (c.label ?? c.name).split(' ').length;
  const real = !chevron && words === 1;
  const className = mergeClasses(styles.base, styles.large, c.blue && styles.blue, c.pressed && styles.pressed);
  const style: CSSProperties | undefined = c.width ? { width: c.width } : undefined;
  const button = (
    <ToolbarButton
      appearance="subtle"
      className={className}
      style={style}
      aria-label={real ? undefined : c.name}
      aria-pressed={c.pressed}
      aria-haspopup={c.menu && !c.noChevron ? 'true' : undefined}
      disabled={c.disabled || menuEmpty(c.menu)}
      onClick={c.onClick}
      onMouseDown={c.menu ? undefined : (e) => e.preventDefault()}
    >
      {!real && <span className={styles.hid}>{c.name}</span>}
      {c.icon}
      <LargeLabel c={c} chevron={chevron} />
    </ToolbarButton>
  );
  return withTip(c.tip, <Popup menu={c.menu}>{button}</Popup>);
}

/** A large split: the icon over the "Expand to see ..." half, which carries the label and the chevron. */
function LargeSplit({ c }: { c: CItem }) {
  const styles = useStyles();
  const split = c.split!;
  const style: CSSProperties | undefined = c.width ? { width: c.width } : undefined;
  const top = (
    <ToolbarButton
      appearance="subtle"
      className={mergeClasses(styles.base, styles.large, styles.top, c.blue && styles.blue, c.pressed && styles.pressed)}
      style={c.topHeight ? { height: c.topHeight } : undefined}
      aria-label={c.name}
      aria-pressed={c.pressed}
      disabled={c.disabled}
      onClick={c.onClick}
      onMouseDown={(e) => e.preventDefault()}
    >
      <span className={styles.hid}>{c.name}</span>
      {c.icon}
    </ToolbarButton>
  );
  return (
    <div className={styles.col} style={{ alignItems: 'stretch', rowGap: 0, ...style }}>
      {withTip(c.tip, top)}
      <Popup menu={split.menu} minWidth={split.minWidth}>
        <ToolbarButton
          appearance="subtle"
          className={mergeClasses(styles.base, styles.large, styles.bottom)}
          aria-label={split.name}
          aria-haspopup="true"
          disabled={split.disabled ?? (c.disabled || menuEmpty(split.menu))}
          style={{ justifyContent: 'flex-start' }}
        >
          <span className={styles.zero}>{split.name}</span>
          {(c.label ?? c.name).includes(' ') ? (
            <span style={{ marginTop: -2 }}>
              <LargeLabel c={c} chevron ghost />
            </span>
          ) : (
            <>
              <Ghost icon={<ChevronDown12Regular style={{ width: 12, height: 13 }} />} x="calc(50% - 6px)" y={19} />
              <span className={mergeClasses(styles.lab, styles.pseudo)} style={{ marginTop: 0 }} data-label={c.label ?? c.name} aria-hidden />
              <Chevron style={{ display: 'block', marginTop: 4 }} />
            </>
          )}
        </ToolbarButton>
      </Popup>
    </div>
  );
}

function SmallButton({ c, split }: { c: CItem; split?: boolean }) {
  const styles = useStyles();
  const text = c.label ?? c.name;
  const showLabel = !c.iconOnly;
  const chevron = !!c.menu && !c.noChevron;
  const padL = split ? 5 : 6;
  const padR = chevron ? 2 : split ? (showLabel ? 3 : 5) : 4;
  const style: CSSProperties = { paddingLeft: padL, paddingRight: padR, ...(c.width ? { width: c.width } : null) };
  const iconMr = showLabel ? 2 : chevron ? 6 : split ? 0 : 2;
  const className = mergeClasses(styles.base, styles.small, c.blue && styles.blue, c.pressed && styles.pressed);
  const button = (
    <ToolbarButton
      appearance="subtle"
      className={className}
      style={style}
      aria-label={showLabel ? undefined : c.name}
      aria-pressed={c.pressed}
      aria-haspopup={c.menu && !c.noChevron ? 'true' : undefined}
      disabled={c.disabled || menuEmpty(c.menu)}
      onClick={c.onClick}
      onDoubleClick={c.onDoubleClick}
      onMouseDown={c.menu ? undefined : (e) => e.preventDefault()}
    >
      {!showLabel && <span className={c.noHid ? styles.zero : mergeClasses(styles.hid, styles.hidMid)}>{c.name}</span>}
      {c.ghost && <Ghost icon={c.icon} x={padL} y={4} />}
      <span style={{ display: 'flex', marginRight: iconMr }}>{c.icon}</span>
      {showLabel && (
        <span className={styles.labSmall} style={{ marginRight: chevron ? 4 : 0, lineHeight: '16px' }}>
          {text}
        </span>
      )}
      {chevron && <Chevron small />}
    </ToolbarButton>
  );
  return withTip(c.tip, <Popup menu={c.menu}>{button}</Popup>);
}

function SmallSplit({ c }: { c: CItem }) {
  const styles = useStyles();
  const split = c.split!;
  return (
    <div className={styles.row}>
      <SmallButton c={{ ...c, split: undefined }} split />
      <Popup menu={split.menu} minWidth={split.minWidth}>
        <ToolbarButton
          appearance="subtle"
          className={mergeClasses(styles.base, styles.small, styles.chev)}
          aria-label={split.name}
          aria-haspopup="true"
          disabled={split.disabled ?? (c.disabled || menuEmpty(split.menu))}
        >
          <span className={styles.zero}>{split.name}</span>
          <Ghost icon={<ChevronDown12Regular style={{ width: 8, height: 8 }} />} x={8} y={8} />
          <Chevron small />
        </ToolbarButton>
      </Popup>
    </div>
  );
}

/** A button of the Simplified ribbon (live 365, capture ribbon-simplified-*): 32px high, a 20px icon 6px from the left, the
 *  14px label if the command has room for it (else a hidden one), a 12px chevron for a menu, split into its command and a
 *  24px "Expand to see ..." button. */
export function SimpleButton({ c }: { c: CItem }) {
  const styles = useStyles();
  const labeled = !c.iconOnly;
  const chevron = !!c.menu && !c.noChevron;
  const split = c.split;
  const padL = c.primary ? 12 : 6;
  const padR = c.width ? 0 : split ? 2 : chevron ? 4 : 6;
  const style: CSSProperties = { paddingLeft: padL, paddingRight: padR, ...(c.width ? { width: c.width } : null), ...(c.primary ? { borderRadius: split ? '4px 0 0 4px' : undefined } : null) };
  const cls = mergeClasses(styles.base, styles.sbtn, c.primary && styles.sprimary, c.pressed && styles.pressed);
  const main = (
    <ToolbarButton
      appearance={c.primary ? 'primary' : 'subtle'}
      className={cls}
      style={style}
      aria-label={labeled ? undefined : c.name}
      aria-pressed={c.pressed}
      aria-haspopup={c.menu && !c.noChevron ? 'true' : undefined}
      disabled={c.disabled || menuEmpty(c.menu)}
      onClick={c.onClick}
      onMouseDown={c.menu ? undefined : (e) => e.preventDefault()}
    >
      {!labeled && <span className={mergeClasses(styles.hid, styles.hidMid)} style={{ top: 16 }}>{c.name}</span>}
      {c.ghost && <Ghost icon={c.icon} x={padL} y={6} />}
      <span style={{ display: 'flex', marginRight: labeled ? 0 : chevron ? 4 : 0 }}>{c.icon}</span>
      {labeled && <span className={styles.labSmall} style={{ lineHeight: '20px', marginRight: chevron ? 4 : 0 }}>{c.label ?? c.name}</span>}
      {chevron && <Chevron />}
    </ToolbarButton>
  );
  const body = withTip(c.tip, <Popup menu={c.menu}>{main}</Popup>);
  if (!split) return body;
  return (
    <div className={styles.row} style={{ alignItems: 'center' }}>
      {body}
      <Popup menu={split.menu} minWidth={split.minWidth}>
        <ToolbarButton
          appearance={c.primary ? 'primary' : 'subtle'}
          className={mergeClasses(styles.base, styles.sbtn, c.primary && styles.sprimary)}
          style={{ width: 24, minWidth: 24, padding: 0, justifyContent: 'center', ...(c.primary ? { borderRadius: '0 4px 4px 0', borderLeft: `1px solid ${tokens.colorNeutralForegroundOnBrand}` } : null) }}
          aria-label={split.name}
          aria-haspopup="true"
          disabled={split.disabled ?? c.disabled}
        >
          <span className={styles.zero}>{split.name}</span>
          <Ghost icon={<ChevronDown12Regular style={{ width: 12, height: 12 }} />} x={6} y={10} />
          <Chevron />
        </ToolbarButton>
      </Popup>
    </div>
  );
}

export function CButton({ c }: { c: CItem }) {
  if (c.custom) return c.custom;
  if (c.size === 'large') return c.split ? <LargeSplit c={c} /> : <LargeButton c={c} />;
  return c.split ? <SmallSplit c={c} /> : <SmallButton c={c} />;
}

/** The quick steps gallery: one radio per quick step (365's empty state shows a hint, cut off), and "More quick steps". */
export function QuickStepGallery({ steps, onRun, disabled, more, simple }: { steps: { id: string; name: string }[]; onRun: (id: string) => void; disabled?: boolean; more: NonNullable<CItem['menu']>; simple?: boolean }) {
  const styles = useStyles();
  const hint = 'With quick steps, you can take multiple actions on a message in a single click.  ';
  return (
    <div className={styles.gallery} role="radiogroup" aria-label="Quick steps" style={simple ? { height: 30, marginTop: 0 } : undefined}>
      {(steps.length ? steps : [{ id: '', name: hint }]).slice(0, 3).map((s) => (
        <button key={s.id} type="button" role="radio" aria-checked={false} aria-label={s.name} className={styles.radio} style={simple ? { width: 105 } : undefined} disabled={disabled && !!s.id} onClick={() => s.id && onRun(s.id)}>
          <span className={styles.radioIcon} style={simple ? { display: 'flex', left: 4, top: 5 } : { display: 'flex' }}>
            <Ghost icon={<ChevronDown12Regular style={{ width: simple ? 20 : 16, height: simple ? 20 : 16 }} />} x={0} y={0} />
            <FlashPlay20Regular style={{ width: simple ? 20 : 16, height: simple ? 20 : 16 }} />
          </span>
          <span className={styles.radioLabel} style={simple ? { top: 6, height: 19, width: 71, fontSize: 14, lineHeight: '19px' } : undefined}>
            {s.name}
          </span>
        </button>
      ))}
      <Popup menu={more}>
        <ToolbarButton appearance="subtle" className={mergeClasses(styles.base, styles.more)} style={simple ? { height: 30 } : undefined} aria-label="More quick steps" aria-haspopup="true">
          <span className={styles.zero}>More quick steps</span>
          <Ghost icon={<ChevronDown12Regular style={{ width: simple ? 12 : 8, height: simple ? 12 : 8 }} />} x={7} y={simple ? 9 : 26} />
          <Chevron style={{ marginTop: simple ? 9 : 26, marginLeft: 7 }} />
        </ToolbarButton>
      </Popup>
    </div>
  );
}

export interface ClassicRowProps {
  groups: CGroup[];
  label: string;
}

export function ClassicRow({ groups, label }: ClassicRowProps) {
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
  }, [measure, groups.length]);
  return (
    <div className={styles.wrap}>
      {edges.left && (
        <button type="button" id="LeftPaddle" className={mergeClasses(styles.paddle, styles.left)} aria-label="Scroll ribbon left" onClick={() => scroller.current?.scrollBy({ left: -300, behavior: 'smooth' })}>
          <ChevronLeft16Regular />
        </button>
      )}
      <Toolbar className={styles.scroller} aria-label={label} ref={scroller} onScroll={measure}>
        {groups.map((g) => (
          <div key={g.id} role="group" aria-label={g.label} className={styles.group}>
            <div className={styles.body}>
              {g.cols.map((col, i) =>
                'rows' in col ? (
                  <div key={`rows${i}`} className={styles.col}>
                    {col.rows.map((row, ri) => (
                      <div key={ri} className={styles.row}>
                        {row.map((c) => (
                          <CButton key={c.id} c={c} />
                        ))}
                      </div>
                    ))}
                  </div>
                ) : Array.isArray(col) ? (
                  <div key={`col${i}`} className={styles.col}>
                    {col.map((c) => (
                      <CButton key={c.id} c={c} />
                    ))}
                  </div>
                ) : (
                  <CButton key={col.id} c={col} />
                ),
              )}
            </div>
            <div className={styles.label}>{g.label}</div>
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

/** 365's Font / Font size box: a combobox showing the value and its "Open ..." button, both opening the choices. */
export function ComboBox({ name, value, width, entries, disabled }: { name: string; value: string; width: number; entries: MenuEntry[]; disabled?: boolean }) {
  const styles = useStyles();
  return (
    <div className={styles.row}>
      <Popup menu={entries}>
        <ToolbarButton appearance="subtle" role="combobox" aria-label={name} aria-expanded={false} aria-haspopup={undefined} className={mergeClasses(styles.base, styles.combo)} style={{ width }} disabled={disabled}>
          {value}
        </ToolbarButton>
      </Popup>
      <Popup menu={entries}>
        <ToolbarButton appearance="subtle" aria-label={`Open ${name}`} aria-haspopup={undefined} className={mergeClasses(styles.base, styles.comboOpen)} disabled={disabled}>
          <span className={styles.zero}>{`Open ${name}`}</span>
          <Ghost icon={<ChevronDown12Regular style={{ width: 19, height: 16 }} />} x={3} y={3} />
          <ChevronDown20Regular />
        </ToolbarButton>
      </Popup>
    </div>
  );
}

/** Adapter: the Simplified `Command` as a small Classic button (used while a ribbon has no own Classic layout). */
export function smallOf(c: Command, icon: ReactElement): CItem {
  return { id: c.id, name: c.label, icon, size: 'small', disabled: c.disabled, onClick: c.onClick, pressed: c.pressed, menu: c.menu, ghost: true };
}

/** The ribbon's "Switch layouts" button (`#RibbonModeToggle`). 365 switches Classic <-> Simplified directly on click, no
 *  menu; the chevron points up while the Classic ribbon is open. The explicit choice stays in View > Ribbon. */
export function LayoutSwitcher({ classic }: { classic: boolean }) {
  const Icon = classic ? ChevronUp12Regular : ChevronDown12Regular;
  return (
    <Tooltip content="Switch layouts" relationship="label">
      <ToolbarButton
        id="RibbonModeToggle"
        appearance="subtle"
        aria-label="Switch layouts"
        aria-expanded={classic}
        style={{ width: 26, minWidth: 26, height: 24, padding: 0, fontWeight: 400, fontSize: 14, position: 'relative', justifyContent: 'flex-start' }}
        onClick={() => saveLocalPrefs({ ribbon: classic ? 'simplified' : 'classic' })}
      >
        <span style={{ position: 'absolute', width: 0, height: 0, overflow: 'hidden' }}>Switch layouts</span>
        <span aria-hidden style={{ position: 'absolute', left: 7, top: 6, opacity: 0, display: 'flex' }}>
          <Icon style={{ width: 12, height: 12 }} />
        </span>
        <Icon style={{ width: 12, height: 12, marginLeft: 7, marginTop: 0 }} />
      </ToolbarButton>
    </Tooltip>
  );
}


function MoreItem({ c }: { c: CItem }) {
  const visible = useIsOverflowItemVisible(c.id);
  if (visible && !c.overflowOnly) return null;
  const item = (
    <MenuItem icon={c.icon} disabled={c.disabled || menuEmpty(c.menu)} onClick={c.menu ? undefined : c.onClick}>
      {c.name}
    </MenuItem>
  );
  if (!c.menu) return item;
  return (
    <Menu>
      <MenuTrigger disableButtonEnhancement>{item}</MenuTrigger>
      <MenuPopover>
        <MenuList>{menuBody(c.menu)}</MenuList>
      </MenuPopover>
    </Menu>
  );
}

function SimpleMore({ items }: { items: CItem[] }) {
  const styles = useStyles();
  const { ref, isOverflowing } = useOverflowMenu<HTMLButtonElement>();
  const any = isOverflowing || items.some((c) => c.overflowOnly);
  return (
    <Menu>
      <MenuTrigger disableButtonEnhancement>
        <Tooltip content="More options" relationship="label">
          <ToolbarButton ref={ref} appearance="subtle" className={mergeClasses(styles.base, styles.sbtn)} style={{ width: 32, minWidth: 32, padding: 0, justifyContent: 'flex-start', paddingLeft: 6 }} aria-label="More options" aria-haspopup="true" disabled={!any}>
            <span className={styles.zero}>More options</span>
            <MoreHorizontal20Regular />
          </ToolbarButton>
        </Tooltip>
      </MenuTrigger>
      <MenuPopover>
        <MenuList>
          {items.map((c) => (
            <MoreItem key={c.id} c={c} />
          ))}
        </MenuList>
      </MenuPopover>
    </Menu>
  );
}

function SimpleDivider({ group }: { group: string }) {
  const visible = useIsOverflowGroupVisible(group);
  if (visible === 'hidden') return null;
  return <ToolbarDivider style={{ flexShrink: 0 }} />;
}

/** The command row of the Simplified ribbon: the buttons in a line, those that do not fit in "More options". */
export function SimpleRow({ items, label }: { items: CItem[]; label: string }) {
  const buttons = items.filter((c) => !c.overflowOnly);
  const groups: string[] = [];
  for (const c of buttons) if (!groups.includes(c.group ?? '')) groups.push(c.group ?? '');
  return (
    <Overflow padding={40}>
      <Toolbar style={{ flex: 1, minWidth: 0, padding: 0, overflow: 'hidden', flexWrap: 'nowrap', alignItems: 'center' }} aria-label={label}>
        {groups.map((g, gi) => [
          ...buttons
            .filter((c) => (c.group ?? '') === g)
            .map((c) => (
              <OverflowItem key={c.id} id={c.id} groupId={g}>
                <div style={{ display: 'inline-flex', flexShrink: 0 }}>
                  <CButtonSimple c={c} />
                </div>
              </OverflowItem>
            )),
          gi < groups.length - 1 ? <SimpleDivider key={`d:${g}`} group={g} /> : null,
        ])}
        <SimpleMore items={items} />
      </Toolbar>
    </Overflow>
  );
}

function CButtonSimple({ c }: { c: CItem }) {
  return c.custom ?? <SimpleButton c={c} />;
}
