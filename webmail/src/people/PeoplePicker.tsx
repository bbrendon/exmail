// A recipient well: chosen people as dismissible tags, and a text field that suggests people from GET /me/people
// (contacts, then the directory) as you type. Enter, Tab, "," or ";" take the highlighted suggestion, or the typed
// text when it is an e-mail address.

import { Avatar, Input, Tag, TagGroup, Text, makeStyles, mergeClasses, tokens } from '@fluentui/react-components';
import { useEffect, useId, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { useApi } from '../api/context';
import type { EmailAddress } from '../api/types';
import { PeopleApi, looksLikeAddress, personAddress, type Person } from './api';

const useStyles = makeStyles({
  root: {
    position: 'relative',
    display: 'flex',
    flexWrap: 'wrap',
    alignItems: 'center',
    gap: tokens.spacingHorizontalXS,
    minHeight: '32px',
    padding: '2px 4px',
    borderBottom: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke1}`,
  },
  input: { flex: 1, minWidth: '160px', border: 'none', '::after': { display: 'none' } },
  list: {
    position: 'absolute',
    top: '100%',
    left: 0,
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
  option: { display: 'flex', alignItems: 'center', gap: tokens.spacingHorizontalS, padding: '6px 12px', cursor: 'pointer' },
  active: { backgroundColor: tokens.colorNeutralBackground1Hover },
  lines: { display: 'flex', flexDirection: 'column', minWidth: 0 },
  sub: { color: tokens.colorNeutralForeground3 },
});

export interface PeoplePickerProps {
  value: EmailAddress[];
  onChange: (v: EmailAddress[]) => void;
  label: string;
  placeholder?: string;
}

export function PeoplePicker({ value, onChange, label, placeholder }: PeoplePickerProps) {
  const styles = useStyles();
  const client = useApi();
  const api = useMemo(() => new PeopleApi(client), [client]);
  const [text, setText] = useState('');
  const [found, setFound] = useState<Person[]>([]);
  const [active, setActive] = useState(0);
  const [open, setOpen] = useState(false);
  const listId = useId();
  const seq = useRef(0);

  useEffect(() => {
    const q = text.trim();
    if (!q) {
      setFound([]);
      return;
    }
    const n = ++seq.current;
    const t = setTimeout(() => {
      api.search(q, 10).then(
        (people) => {
          if (n !== seq.current) return;
          const taken = new Set(value.map((v) => v.address.toLowerCase()));
          setFound(people.filter((p) => personAddress(p) && !taken.has(personAddress(p).toLowerCase())));
          setActive(0);
        },
        () => n === seq.current && setFound([]),
      );
    }, 200);
    return () => clearTimeout(t);
  }, [text, api, value]);

  const add = (e: EmailAddress) => {
    if (!value.some((v) => v.address.toLowerCase() === e.address.toLowerCase())) onChange([...value, e]);
    setText('');
    setFound([]);
  };

  const commit = (): boolean => {
    if (open && found[active]) {
      add({ name: found[active].displayName, address: personAddress(found[active]) });
      return true;
    }
    const t = text.trim().replace(/[,;]$/, '');
    if (looksLikeAddress(t)) {
      add({ name: t, address: t });
      return true;
    }
    return false;
  };

  const onKey = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'ArrowDown' && found.length) {
      e.preventDefault();
      setOpen(true);
      setActive((a) => Math.min(found.length - 1, a + 1));
    } else if (e.key === 'ArrowUp' && found.length) {
      e.preventDefault();
      setActive((a) => Math.max(0, a - 1));
    } else if (e.key === 'Enter' || e.key === ',' || e.key === ';' || (e.key === 'Tab' && text.trim())) {
      if (commit()) e.preventDefault();
    } else if (e.key === 'Backspace' && !text && value.length) {
      onChange(value.slice(0, -1));
    } else if (e.key === 'Escape' && open && found.length) {
      e.stopPropagation();
      setOpen(false);
    }
  };

  const showList = open && found.length > 0;
  return (
    <div className={styles.root}>
      {value.length > 0 && (
        <TagGroup
          aria-label={label}
          onDismiss={(_, d) => onChange(value.filter((v) => v.address !== d.value))}
        >
          {value.map((v) => (
            <Tag key={v.address} value={v.address} dismissible size="small" shape="circular" media={<Avatar name={v.name || v.address} size={20} />} title={v.address}>
              {v.name || v.address}
            </Tag>
          ))}
        </TagGroup>
      )}
      <Input
        className={styles.input}
        appearance="underline"
        aria-label={label}
        placeholder={value.length ? undefined : placeholder}
        value={text}
        role="combobox"
        aria-expanded={showList}
        aria-controls={listId}
        aria-autocomplete="list"
        aria-activedescendant={showList ? `${listId}-${active}` : undefined}
        onChange={(_, d) => {
          setText(d.value);
          setOpen(true);
        }}
        onKeyDown={onKey}
        onBlur={() => {
          // Let a click on a suggestion land first.
          setTimeout(() => {
            setOpen(false);
            if (looksLikeAddress(text)) add({ name: text.trim(), address: text.trim() });
          }, 150);
        }}
      />
      {showList && (
        <ul className={styles.list} id={listId} role="listbox" aria-label="Suggested people">
          {found.map((p, i) => (
            <li
              key={`${p.id}:${personAddress(p)}`}
              id={`${listId}-${i}`}
              role="option"
              aria-selected={i === active}
              className={mergeClasses(styles.option, i === active && styles.active)}
              onMouseDown={(e) => {
                e.preventDefault();
                add({ name: p.displayName, address: personAddress(p) });
              }}
              onMouseEnter={() => setActive(i)}
            >
              <Avatar name={p.displayName} size={32} />
              <span className={styles.lines}>
                <Text truncate wrap={false}>
                  {p.displayName}
                </Text>
                <Text size={200} className={styles.sub} truncate wrap={false}>
                  {personAddress(p)}
                </Text>
              </span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
