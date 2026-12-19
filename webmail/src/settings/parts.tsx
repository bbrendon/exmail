// Building blocks of the settings pages (analysis/95-webmail.md §2.13): a page with its heading and the Save /
// Discard bar, section headings, the load-edit-save state of a page and a small rich text box (signature, automatic
// replies).

import {
  Button,
  MessageBar,
  MessageBarBody,
  Spinner,
  Text,
  Toolbar,
  ToolbarToggleButton,
  makeStyles,
  tokens,
} from '@fluentui/react-components';
import { TextBold20Regular, TextItalic20Regular, TextUnderline20Regular } from '@fluentui/react-icons';
import { useCallback, useEffect, useRef, useState, type ReactNode } from 'react';
import { ApiError } from '../api/client';

const useStyles = makeStyles({
  page: { display: 'flex', flexDirection: 'column', minHeight: 0, height: '100%' },
  body: { flex: 1, minHeight: 0, overflowY: 'auto', paddingRight: '24px', paddingBottom: '16px' },
  heading: { fontSize: tokens.fontSizeBase500, lineHeight: tokens.lineHeightBase500, fontWeight: tokens.fontWeightSemibold, color: tokens.colorNeutralForeground1, margin: '0 0 12px' },
  section: { fontSize: tokens.fontSizeBase400, lineHeight: tokens.lineHeightBase400, fontWeight: tokens.fontWeightSemibold, color: tokens.colorNeutralForeground1, margin: '20px 0 4px' },
  hint: { color: tokens.colorNeutralForeground3, display: 'block', marginBottom: '8px' },
  footer: { display: 'flex', gap: '8px', paddingTop: '12px', borderTop: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke2}`, flexShrink: 0 },
  editor: {
    minHeight: '120px',
    maxHeight: '260px',
    overflowY: 'auto',
    padding: '8px 10px',
    border: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke1}`,
    borderRadius: `0 0 ${tokens.borderRadiusMedium} ${tokens.borderRadiusMedium}`,
    backgroundColor: tokens.colorNeutralBackground1,
    color: tokens.colorNeutralForeground1,
    outlineStyle: 'none',
    ':focus-visible': { border: `${tokens.strokeWidthThin} solid ${tokens.colorBrandStroke1}` },
  },
  editorBar: {
    border: `${tokens.strokeWidthThin} solid ${tokens.colorNeutralStroke1}`,
    borderBottomStyle: 'none',
    borderRadius: `${tokens.borderRadiusMedium} ${tokens.borderRadiusMedium} 0 0`,
    padding: '0 4px',
  },
  wrap: { maxWidth: '640px' },
  disabled: { opacity: 0.5, pointerEvents: 'none' },
});

export function errorText(e: unknown): string {
  if (e instanceof ApiError) return e.message;
  return e instanceof Error ? e.message : 'Something went wrong. Try again later.';
}

export function SectionHeading({ children, id }: { children: ReactNode; id?: string }) {
  return (
    <h3 className={useStyles().section} id={id}>
      {children}
    </h3>
  );
}

export function Hint({ children }: { children: ReactNode }) {
  return <Text className={useStyles().hint}>{children}</Text>;
}

export interface PageState<T> {
  value: T | undefined;
  set: (patch: Partial<T>) => void;
  dirty: boolean;
  saving: boolean;
  error?: string;
  saved: boolean;
  /** Changes when the value is replaced from outside the editing (loaded, saved, discarded). */
  version: number;
  save: () => Promise<void>;
  discard: () => void;
}

/** Load once, edit a copy, save or discard it. `save` returns the stored value. */
export function usePageState<T>(load: () => Promise<T>, store: (value: T, original: T) => Promise<T>): PageState<T> {
  const [original, setOriginal] = useState<T>();
  const [value, setValue] = useState<T>();
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string>();
  const [saved, setSaved] = useState(false);
  const [version, setVersion] = useState(0);
  const loadRef = useRef(load);
  loadRef.current = load;
  useEffect(() => {
    let live = true;
    loadRef.current().then(
      (v) => {
        if (!live) return;
        setOriginal(v);
        setValue(v);
        setVersion((n) => n + 1);
      },
      (e: unknown) => live && setError(errorText(e)),
    );
    return () => {
      live = false;
    };
  }, []);
  const set = useCallback((patch: Partial<T>) => {
    setSaved(false);
    setValue((v) => (v === undefined ? v : { ...v, ...patch }));
  }, []);
  const dirty = value !== undefined && JSON.stringify(value) !== JSON.stringify(original);
  const save = useCallback(async () => {
    if (value === undefined || original === undefined) return;
    setSaving(true);
    setError(undefined);
    try {
      const v = await store(value, original);
      setOriginal(v);
      setValue(v);
      setVersion((n) => n + 1);
      setSaved(true);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setSaving(false);
    }
  }, [value, original, store]);
  const discard = useCallback(() => {
    setValue(original);
    setVersion((n) => n + 1);
    setError(undefined);
  }, [original]);
  return { value, set, dirty, saving, error, saved, version, save, discard };
}

/** A page: its heading, the content, and Save / Discard (enabled while something changed). */
export function Page<T>({ title, state, children, noFooter, skeleton }: { title: string; state?: PageState<T>; children: ReactNode; noFooter?: boolean; skeleton?: ReactNode }) {
  const styles = useStyles();
  return (
    <div className={styles.page}>
      <div className={styles.body}>
        <h2 className={styles.heading}>{title}</h2>
        {state?.error && (
          <MessageBar intent="error" style={{ marginBottom: 12 }}>
            <MessageBarBody>{state.error}</MessageBarBody>
          </MessageBar>
        )}
        {state?.saved && !state.dirty && (
          <MessageBar intent="success" style={{ marginBottom: 12 }}>
            <MessageBarBody>Your changes have been saved.</MessageBarBody>
          </MessageBar>
        )}
        {state && state.value === undefined && !state.error ? (skeleton ?? <Spinner size="small" label="Loading..." />) : children}
      </div>
      {state && !noFooter && (
        <div className={styles.footer}>
          <Button appearance="primary" disabled={!state.dirty || state.saving} onClick={() => void state.save()}>
            {state.saving ? 'Saving...' : 'Save'}
          </Button>
          <Button disabled={!state.dirty || state.saving} onClick={state.discard}>
            Discard
          </Button>
        </div>
      )}
    </div>
  );
}

/**
 * A small HTML editor (bold, italic, underline) for a signature or an automatic reply. The HTML is set when `resetKey`
 * changes and reported on every edit; it never re-renders from `value`.
 */
export function RichText({ value, resetKey, label, disabled, onChange }: { value: string; resetKey: unknown; label: string; disabled?: boolean; onChange: (html: string) => void }) {
  const styles = useStyles();
  const ref = useRef<HTMLDivElement>(null);
  const valueRef = useRef(value);
  valueRef.current = value;
  const [states, setStates] = useState<Record<string, boolean>>({});
  useEffect(() => {
    if (ref.current) ref.current.innerHTML = valueRef.current;
  }, [resetKey]);
  const refresh = () => {
    setStates({
      bold: document.queryCommandState('bold'),
      italic: document.queryCommandState('italic'),
      underline: document.queryCommandState('underline'),
    });
  };
  const run = (cmd: string) => {
    ref.current?.focus();
    document.execCommand(cmd);
    if (ref.current) onChange(ref.current.innerHTML);
    refresh();
  };
  const checked = Object.entries(states).filter(([, on]) => on).map(([k]) => k);
  return (
    <div className={disabled ? `${styles.wrap} ${styles.disabled}` : styles.wrap}>
      <Toolbar aria-label={`Format ${label}`} size="small" className={styles.editorBar} checkedValues={{ fmt: checked }}>
        <ToolbarToggleButton aria-label="Bold" icon={<TextBold20Regular />} name="fmt" value="bold" appearance="subtle" onMouseDown={(e) => e.preventDefault()} onClick={() => run('bold')} />
        <ToolbarToggleButton aria-label="Italic" icon={<TextItalic20Regular />} name="fmt" value="italic" appearance="subtle" onMouseDown={(e) => e.preventDefault()} onClick={() => run('italic')} />
        <ToolbarToggleButton aria-label="Underline" icon={<TextUnderline20Regular />} name="fmt" value="underline" appearance="subtle" onMouseDown={(e) => e.preventDefault()} onClick={() => run('underline')} />
      </Toolbar>
      <div
        ref={ref}
        className={styles.editor}
        contentEditable={!disabled}
        suppressContentEditableWarning
        role="textbox"
        aria-multiline="true"
        aria-label={label}
        tabIndex={disabled ? -1 : 0}
        onInput={() => ref.current && onChange(ref.current.innerHTML)}
        onKeyUp={refresh}
        onMouseUp={refresh}
      />
    </div>
  );
}
