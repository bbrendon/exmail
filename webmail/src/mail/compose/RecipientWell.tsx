// A To / Cc / Bcc well of the compose form (analysis/95-webmail.md §2.7): the label button, the chosen recipients as
// pills and a text field that suggests people from GET /me/people (contacts, recent recipients, the directory) as you
// type, debounced. Enter, Tab, ";" or "," take the highlighted suggestion or the typed address; pasted lists are
// split; Backspace in the empty field removes the last pill; leaving the field takes a typed address.

import { Avatar, Button, Tag, TagGroup, Text, makeStyles, mergeClasses, tokens } from '@fluentui/react-components';
import { useEffect, useId, useMemo, useRef, useState, type ClipboardEvent, type KeyboardEvent, type ReactNode } from 'react';
import { useApi } from '../../api/context';
import type { EmailAddress } from '../../api/types';
import { PeopleApi, personAddress, type Person } from '../../people/api';
import { expandList, isListPerson, searchLists } from '../../people/lists/composeLists';
import { useLocalPrefs } from '../../settings/local';
import { addRecipients, parseRecipients, pillLabel, sameAddress } from './recipients';

/** Wait after the last keystroke before asking the server (ms). */
export const SEARCH_DEBOUNCE = 200;

const useStyles = makeStyles({
  row: {
    position: 'relative',
    display: 'flex',
    alignItems: 'flex-start',
    gap: tokens.spacingHorizontalS,
    minHeight: '32px',
    borderBottom: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}`,
  },
  bare: { border: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke1}`, borderRadius: tokens.borderRadiusMedium, padding: '0 8px', minHeight: '30px', alignItems: 'center' },
  label: { minWidth: '44px', height: '28px', marginTop: '2px', padding: '0 6px', fontWeight: tokens.fontWeightRegular },
  well: { flex: 1, minWidth: 0, display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: '4px', padding: '3px 0' },
  tags: { display: 'contents' },
  pill: { maxWidth: '240px' },
  invalid: { color: tokens.colorPaletteRedForeground1, textDecorationLine: 'underline', textDecorationStyle: 'wavy' },
  input: {
    flex: 1,
    minWidth: '120px',
    height: '24px',
    border: 'none',
    outline: 'none',
    background: 'transparent',
    color: tokens.colorNeutralForeground1,
    fontFamily: tokens.fontFamilyBase,
    fontSize: tokens.fontSizeBase300,
    lineHeight: tokens.lineHeightBase300,
    padding: 0,
  },
  extra: { display: 'flex', alignItems: 'center', height: '32px', flexShrink: 0 },
  list: {
    position: 'absolute',
    top: '100%',
    left: '52px',
    zIndex: 10,
    width: '360px',
    maxHeight: '320px',
    overflowY: 'auto',
    padding: '4px 0',
    margin: 0,
    listStyle: 'none',
    backgroundColor: tokens.colorNeutralBackground1,
    borderRadius: tokens.borderRadiusMedium,
    boxShadow: tokens.shadow16,
  },
  listBare: { left: 0 },
  option: { display: 'flex', alignItems: 'center', gap: tokens.spacingHorizontalS, padding: '6px 12px', cursor: 'pointer' },
  active: { backgroundColor: tokens.colorNeutralBackground1Hover },
  lines: { display: 'flex', flexDirection: 'column', minWidth: 0 },
  sub: { color: tokens.colorNeutralForeground3 },
});

export interface RecipientWellProps {
  label: string;
  /** No label button (a picker on its own, as 365's search folder "Add people"); `label` is then its accessible name. */
  hideLabel?: boolean;
  value: EmailAddress[];
  onChange: (v: EmailAddress[]) => void;
  /** Typed text not turned into a pill yet (kept by the form so Send can take it). */
  text: string;
  onText: (t: string) => void;
  /** Right of the field (the To row's Cc / Bcc toggles). */
  extra?: ReactNode;
  autoFocus?: boolean;
  /** Only distribution groups of the directory can be picked (365's search folder "Add public groups"): a typed address that is no suggestion is not taken. */
  groupsOnly?: boolean;
}

export function RecipientWell({ label, hideLabel, value, onChange, text, onText, extra, autoFocus, groupsOnly }: RecipientWellProps) {
  const styles = useStyles();
  const commas = useLocalPrefs().commaSeparators;
  const client = useApi();
  const people = useMemo(() => new PeopleApi(client), [client]);
  const [found, setFound] = useState<Person[]>([]);
  const [active, setActive] = useState(0);
  const [open, setOpen] = useState(false);
  const listId = useId();
  const input = useRef<HTMLInputElement>(null);
  const seq = useRef(0);

  // Suggestions for the typed text, debounced; only the latest answer counts.
  useEffect(() => {
    const q = text.trim();
    const n = ++seq.current;
    if (!q || /[;,]/.test(q)) {
      setFound([]);
      return;
    }
    const t = setTimeout(() => {
      people.search(q, 8, groupsOnly).then(
        (list) => {
          if (n !== seq.current) return;
          setFound(list.filter((p) => personAddress(p) && !value.some((v) => sameAddress(v.address, personAddress(p)))));
          setActive(0);
          // Contact lists (People > Your contact lists) are suggested after the people.
          if (!groupsOnly) void searchLists(client, q).then((lists) => n === seq.current && lists.length && setFound((f) => [...f, ...lists]));
        },
        () => n === seq.current && setFound([]),
      );
    }, SEARCH_DEBOUNCE);
    return () => clearTimeout(t);
  }, [people, client, text, value, groupsOnly]);

  const take = (more: EmailAddress[], rest = '') => {
    if (more.length) onChange(addRecipients(value, more));
    onText(rest);
    setFound([]);
    setOpen(false);
  };

  const choose = (p: Person) => (isListPerson(p) ? void expandList(client, p).then((m) => take(m)) : take([{ name: p.displayName || personAddress(p), address: personAddress(p) }]));

  /** The typed text into pills (what is not an address stays typed). */
  const commitText = (t: string) => {
    const parsed = parseRecipients(t, commas);
    // Groups only: what is typed counts when it is the address of a suggested group.
    const { valid, invalid } = groupsOnly
      ? { valid: parsed.valid.filter((a) => found.some((p) => sameAddress(a.address, personAddress(p)))), invalid: [...parsed.invalid, ...parsed.valid.filter((a) => !found.some((p) => sameAddress(a.address, personAddress(p)))).map((a) => a.address)] }
      : parsed;
    take(valid, invalid.join('; '));
  };

  const showList = open && found.length > 0;

  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'ArrowDown' && showList) {
      e.preventDefault();
      setActive((a) => Math.min(found.length - 1, a + 1));
    } else if (e.key === 'ArrowUp' && showList) {
      e.preventDefault();
      setActive((a) => Math.max(0, a - 1));
    } else if ((e.key === 'Enter' || e.key === 'Tab') && !e.ctrlKey && !e.metaKey && (showList || text.trim())) {
      if (showList && found[active]) {
        e.preventDefault();
        choose(found[active]);
      } else if (parseRecipients(text, commas).valid.length) {
        if (e.key === 'Enter') e.preventDefault();
        commitText(text);
      }
    } else if ((e.key === ';' || (commas && e.key === ',')) && text.trim()) {
      e.preventDefault();
      if (showList && found[active] && !parseRecipients(text, commas).valid.length) choose(found[active]);
      else commitText(text);
    } else if (e.key === 'Backspace' && !text && value.length) {
      onChange(value.slice(0, -1));
    } else if (e.key === 'Escape' && showList) {
      e.stopPropagation();
      setOpen(false);
    }
  };

  const onPaste = (e: ClipboardEvent<HTMLInputElement>) => {
    const pasted = e.clipboardData.getData('text');
    if (!/[;,\n]/.test(pasted)) return;
    e.preventDefault();
    commitText(text + pasted);
  };

  return (
    <div className={mergeClasses(styles.row, hideLabel && styles.bare)}>
      {!hideLabel && (
        <Button appearance="subtle" className={styles.label} onClick={() => input.current?.focus()} aria-label={label}>
          {label}
        </Button>
      )}
      <div className={styles.well} role="group" aria-label={`${label} recipients`}>
        {value.length > 0 && (
          <TagGroup className={styles.tags} size="small" onDismiss={(_, d) => onChange(value.filter((v) => v.address !== d.value))} aria-label={`${label} recipients`}>
            {value.map((r) => (
              <Tag key={r.address} value={r.address} className={styles.pill} shape="circular" appearance="filled" dismissible title={r.address} dismissIcon={{ 'aria-label': `Remove ${pillLabel(r)}` }}>
                {pillLabel(r)}
              </Tag>
            ))}
          </TagGroup>
        )}
        <input
          ref={input}
          className={mergeClasses(styles.input)}
          aria-label={label}
          role="combobox"
          aria-expanded={showList}
          aria-controls={showList ? listId : undefined}
          aria-autocomplete="list"
          aria-activedescendant={showList ? `${listId}-${active}` : undefined}
          autoComplete="off"
          spellCheck={false}
          autoFocus={autoFocus}
          value={text}
          onChange={(e) => {
            onText(e.target.value);
            setOpen(true);
          }}
          onKeyDown={onKeyDown}
          onPaste={onPaste}
          onBlur={() => {
            setTimeout(() => setOpen(false), 150);
            if (text.trim() && parseRecipients(text, commas).valid.length) commitText(text);
          }}
        />
      </div>
      {extra && <div className={styles.extra}>{extra}</div>}
      {showList && (
        <ul id={listId} role="listbox" className={mergeClasses(styles.list, hideLabel && styles.listBare)} aria-label="Suggested contacts">
          {found.map((p, i) => (
            <li
              key={p.id || personAddress(p)}
              id={`${listId}-${i}`}
              role="option"
              aria-selected={i === active}
              className={mergeClasses(styles.option, i === active && styles.active)}
              onMouseDown={(e) => {
                e.preventDefault();
                choose(p);
              }}
              onMouseEnter={() => setActive(i)}
            >
              <Avatar name={p.displayName} size={28} color="colorful" aria-hidden />
              <span className={styles.lines}>
                <Text>{p.displayName}</Text>
                <Text size={200} className={styles.sub}>
                  {isListPerson(p) ? 'Contact list' : personAddress(p)}
                </Text>
              </span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
