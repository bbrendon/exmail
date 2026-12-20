// Keytips of the ribbon (Settings > General > Accessibility > "Show keytips when you press the Alt key").
// 365: owa.AppBoot.m.16955bf4.js `RibbonKeytipLayer` (module near offset 558000) for the keys, module 258754 for the letters.
//   Keys: tapping Alt (keyup with no other key pressed in between) enters keytip mode and tapping it again leaves it; holding
//   Alt for 2 seconds enters it too; Alt with another key is a shortcut and does not. Escape and any key that is not a
//   keytip letter leave it; on macOS the mode is Ctrl+. (`altForKeytips` adds F10 and is a flight, not built).
//   Letters (`ribbonIdKeytipStringMap`): a keytip is the sequence of its parents' letters and its own, lower-cased:
//   tabs Home "H" (id 1), View "V" (3), Help "E" (11000); compose Message "M" (10), Insert "N" (5), Format text "P" (11),
//   Options "O" (4); then the commands of the tab typed after the tab's letter (Home: Delete "D", Archive "O", Ignore "X",
//   Sweep "SP", Report "RJ", Block "J", Reply "RP", Reply all "RA", Forward "FW", Meeting "E", Move to "MV", Quick steps "Q",
//   Mark as read "W", Categorize "G", Flag "U", Pin "Y", Rules "RL", Print "P"; View: View settings "V", Conversations "C",
//   Message preview "MP", Zoom "Z", Ribbon "RB", Folder pane "F", Layout "RP", Density "D"; Help: Help "H"; compose: Attach
//   file "AF", Link "LU", Pictures "PC", Table "TB", Emoji "EX"). The controls are found by their accessible name (365's
//   names, which the ribbon uses); the control id to name pairing is from the control definitions (`keytipProps:E([tab], id)`
//   next to `label:`) and the Classic ribbon capture of 2026-12-19. A badge sits under its control.

import { makeStyles, tokens } from '@fluentui/react-components';
import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { useLocalPrefs } from '../settings/local';

/** Tab name -> keytip. */
export const TAB_KEYTIPS: Record<string, string> = { Home: 'H', View: 'V', Help: 'E', Message: 'M', Insert: 'N', 'Format text': 'P', Options: 'O' };

/** Command name -> keytip (typed after the tab's letter), per tab. */
export const COMMAND_KEYTIPS: Record<string, Record<string, string>> = {
  Home: {
    Delete: 'D',
    Archive: 'O',
    Ignore: 'X',
    Sweep: 'SP',
    'Report junk': 'RJ',
    'Not junk': 'RJ',
    Block: 'J',
    Reply: 'RP',
    'Reply all': 'RA',
    Forward: 'FW',
    Meeting: 'E',
    'Move to': 'MV',
    'Quick steps': 'Q',
    'Mark as read': 'W',
    'Mark as unread': 'W',
    Flag: 'U',
    Unflag: 'U',
    Categorize: 'G',
    Pin: 'Y',
    Unpin: 'Y',
    Rules: 'RL',
    Print: 'P',
  },
  View: { 'View settings': 'V', Messages: 'C', Conversations: 'C', 'Message preview': 'MP', Zoom: 'Z', Ribbon: 'RB', 'Folder pane': 'F', Layout: 'RP', 'Reading pane': 'RP', Density: 'D' },
  Help: { Help: 'H' },
  Message: { 'Attach file': 'AF', Link: 'LU', Pictures: 'PC', Table: 'TB', Emoji: 'EX' },
  Insert: { 'Attach file': 'AF', Link: 'LU', Pictures: 'PC', Table: 'TB', Emoji: 'EX' },
  'Format text': {},
  Options: {},
};

const useStyles = makeStyles({
  badge: {
    position: 'fixed',
    zIndex: 1000000,
    minWidth: '16px',
    height: '16px',
    boxSizing: 'border-box',
    padding: '0 3px',
    display: 'flex',
    alignItems: 'center',
    justifyContent: 'center',
    fontSize: '12px',
    lineHeight: '16px',
    fontWeight: 600,
    textTransform: 'uppercase',
    color: tokens.colorNeutralBackground1,
    backgroundColor: tokens.colorNeutralForeground1,
    border: `1px solid ${tokens.colorNeutralStroke1}`,
    borderRadius: '2px',
    pointerEvents: 'none',
  },
  typed: { opacity: 0.5 },
});

interface Tip {
  keys: string;
  el: HTMLElement;
}

// A Fluent tab draws its text twice (the second copy reserves the bold width): read the content span.
const accessibleName = (el: HTMLElement) => (el.getAttribute('aria-label') ?? el.querySelector('.fui-Tab__content')?.textContent ?? el.textContent ?? '').trim();
const ribbon = () => document.querySelector<HTMLElement>('[role=region][aria-label="Ribbon"]');
const shown = (el: HTMLElement) => {
  const r = el.getBoundingClientRect();
  return r.width > 0 && r.height > 0 && getComputedStyle(el).visibility !== 'hidden';
};

/** The keytips of the ribbon as it is drawn now: the tabs, or (after a tab's letter) that tab's commands. */
export function collectTips(tab: string | null): Tip[] {
  const root = ribbon();
  if (!root) return [];
  const tips: Tip[] = [];
  if (tab === null) {
    for (const el of root.querySelectorAll<HTMLElement>('[role=tab]')) {
      const k = TAB_KEYTIPS[accessibleName(el)];
      if (k && shown(el)) tips.push({ keys: k, el });
    }
    return tips;
  }
  const table = COMMAND_KEYTIPS[tab] ?? {};
  const seen = new Set<string>();
  for (const el of root.querySelectorAll<HTMLElement>('button, [role=button], [role=menuitem]')) {
    if (el.getAttribute('role') === 'tab' || !shown(el)) continue;
    const k = table[accessibleName(el)];
    if (!k || seen.has(k)) continue;
    seen.add(k);
    tips.push({ keys: k, el });
  }
  return tips;
}

/** The badges and the key handling; renders nothing while the mode is off. */
export function RibbonKeytips() {
  const enabled = useLocalPrefs().keytips;
  const styles = useStyles();
  // null: off; tab null: the tabs; else the tab chosen (its commands show).
  const [mode, setMode] = useState<{ tab: string | null; typed: string } | null>(null);
  const modeRef = useRef(mode);
  modeRef.current = mode;
  const [tick, setTick] = useState(0);
  const [tips, setTips] = useState<Tip[]>([]);


  useEffect(() => {
    if (!enabled) {
      setMode(null);
      return;
    }
    let used = false;
    let timer: number | undefined;
    const enter = () => setMode({ tab: null, typed: '' });
    const mac = /Mac/i.test(navigator.platform);
    const down = (e: KeyboardEvent) => {
      const m = modeRef.current;
      if (mac && e.ctrlKey && e.key === '.' && !e.shiftKey && !e.altKey) {
        e.preventDefault();
        if (m) setMode(null);
        else enter();
        return;
      }
      if (e.key === 'Alt') {
        if (!e.shiftKey && !e.ctrlKey && timer === undefined && !e.repeat) {
          timer = window.setTimeout(() => {
            timer = undefined;
            enter();
            used = true;
          }, 2000);
        }
        return;
      }
      if (e.altKey) {
        // Alt with another key is a shortcut.
        used = true;
        window.clearTimeout(timer);
        timer = undefined;
        return;
      }
      if (!m || e.key === 'Shift' || e.key === 'Control' || e.key === 'Meta') return;
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        setMode(m.tab !== null ? { tab: null, typed: '' } : null);
        return;
      }
      if (e.key.length === 1 && /[a-z0-9]/i.test(e.key) && !e.ctrlKey && !e.metaKey) {
        e.preventDefault();
        e.stopPropagation();
        const typed = (m.typed + e.key).toLowerCase();
        const all = collectTips(m.tab);
        const exact = all.find((t) => t.keys.toLowerCase() === typed);
        const longer = all.some((t) => t.keys.toLowerCase().startsWith(typed) && t.keys.length > typed.length);
        if (exact && !longer) {
          if (m.tab === null) {
            const name = Object.entries(TAB_KEYTIPS).find(([, k]) => k === exact.keys)?.[0];
            exact.el.click();
            exact.el.focus();
            setMode(name ? { tab: name, typed: '' } : null);
          } else {
            setMode(null);
            exact.el.focus();
            exact.el.click();
          }
        } else if (all.some((t) => t.keys.toLowerCase().startsWith(typed))) setMode({ tab: m.tab, typed });
        else setMode(null);
        return;
      }
      // Anything else (arrows, Tab, Enter...) leaves keytip mode (365 `onExitKeytipMode`).
      setMode(null);
    };
    const up = (e: KeyboardEvent) => {
      if (e.key !== 'Alt') return;
      e.preventDefault();
      window.clearTimeout(timer);
      timer = undefined;
      if (used) {
        used = false;
        return;
      }
      if (modeRef.current) setMode(null);
      else enter();
    };
    const away = () => {
      window.clearTimeout(timer);
      timer = undefined;
      used = false;
      setMode(null);
    };
    window.addEventListener('keydown', down, true);
    window.addEventListener('keyup', up, true);
    window.addEventListener('blur', away);
    window.addEventListener('pointerdown', away, true);
    return () => {
      window.clearTimeout(timer);
      window.removeEventListener('keydown', down, true);
      window.removeEventListener('keyup', up, true);
      window.removeEventListener('blur', away);
      window.removeEventListener('pointerdown', away, true);
    };
  }, [enabled]);

  // The badges follow the ribbon (a tab switch redraws it).
  useEffect(() => {
    if (!mode) return;
    const root = ribbon();
    const mo = root ? new MutationObserver(() => setTick((t) => t + 1)) : null;
    if (root) mo?.observe(root, { childList: true, subtree: true, attributes: true });
    const r = () => setTick((t) => t + 1);
    window.addEventListener('resize', r);
    return () => {
      mo?.disconnect();
      window.removeEventListener('resize', r);
    };
  }, [mode]);
  useLayoutEffect(() => {
    setTips(mode ? collectTips(mode.tab).filter((t) => t.keys.toLowerCase().startsWith(mode.typed)) : []);
  }, [mode, tick]);

  if (!mode) return null;
  return createPortal(
    <>
      {tips.map((t) => {
        const r = t.el.getBoundingClientRect();
        return (
          <span key={t.keys + ':' + accessibleName(t.el)} data-testid="keytip" data-keytip={t.keys} className={styles.badge} style={{ left: r.left + r.width / 2 - 8, top: r.bottom - 8 }}>
            {mode.typed ? <span className={styles.typed}>{t.keys.slice(0, mode.typed.length)}</span> : null}
            {t.keys.slice(mode.typed.length)}
          </span>
        );
      })}
    </>,
    document.body,
  );
}
