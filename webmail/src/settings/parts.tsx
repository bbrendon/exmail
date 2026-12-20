// Building blocks of the settings pages (analysis/95-webmail.md §2.13): a page with its heading and the Save /
// Discard bar, section headings, the load-edit-save state of a page and a small rich text box (signature, automatic
// replies).

import {
  Button,
  InfoButton,
  Input,
  MessageBar,
  MessageBarBody,
  Spinner,
  Text,
  Toolbar,
  ToolbarToggleButton,
  makeStyles,
  tokens,
} from '@fluentui/react-components';
import { Search20Regular, TextBold20Regular, TextItalic20Regular, TextUnderline20Regular } from '@fluentui/react-icons';
import { useCallback, useEffect, useRef, useState, type ReactNode } from 'react';
import { ApiError } from '../api/client';

const useStyles = makeStyles({
  // 365's information buttons are 14px (a native button would take the browser's 13.33px).
  info: { fontSize: tokens.fontSizeBase300 },
  page: { display: 'flex', flexDirection: 'column', minHeight: 0, height: '100%' },
  body: { flex: 1, minHeight: 0, overflowY: 'auto', paddingRight: 0, paddingBottom: '16px' },
  // Live 365 (settings-* captures): the page heading is 20px / 600 on a 20px line and as wide as its text; a section
  // heading is a full-width 14px / 400 heading whose text is a 16px label.
  heading: { fontSize: tokens.fontSizeBase500, lineHeight: '20px', fontWeight: tokens.fontWeightSemibold, color: tokens.colorNeutralForeground1, margin: '0 0 12px', width: 'fit-content' },
  section: { fontSize: tokens.fontSizeBase300, lineHeight: '20px', fontWeight: tokens.fontWeightRegular, color: tokens.colorNeutralForeground1, margin: '20px 0 4px' },
  sectionLabel: { display: 'inline-block', fontSize: '16px', lineHeight: '20px', fontWeight: tokens.fontWeightSemibold },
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
  toolbar: { display: 'flex', alignItems: 'center', columnGap: '8px', margin: '12px 0' },
  srOnly: { position: 'absolute', width: '1px', height: '1px', overflow: 'hidden', clip: 'rect(0 0 0 0)', margin: 0, fontSize: tokens.fontSizeBase300, fontWeight: tokens.fontWeightRegular },
  disabled: { opacity: 0.5, pointerEvents: 'none' },
});

export function errorText(e: unknown): string {
  if (e instanceof ApiError) return e.message;
  return e instanceof Error ? e.message : 'Something went wrong. Try again later.';
}

export function SectionHeading({ children, id }: { children: ReactNode; id?: string }) {
  const styles = useStyles();
  return (
    <h3 className={styles.section} id={id}>
      <span className={styles.sectionLabel}>{children}</span>
    </h3>
  );
}

/** The "information" button beside a setting (Fluent InfoButton, 14px as in 365). */
export function InfoTip({ content }: { content: string }) {
  return <InfoButton className={useStyles().info} content={content} />;
}

/** A heading only a screen reader gets (365 names each list: "Inbox rules list"). */
export function SrHeading({ children }: { children: ReactNode }) {
  return <h3 className={useStyles().srOnly}>{children}</h3>;
}

/** 365's list header: the search box, then the buttons of the page (live captures settings-mail-rules, -quick-steps, ...). */
export function ListToolbar({ label, value, onChange, children }: { label: string; value: string; onChange: (v: string) => void; children?: ReactNode }) {
  return (
    <div className={useStyles().toolbar}>
      <Input type="search" style={{ flex: 1, minWidth: 0 }} contentBefore={<Search20Regular />} aria-label={label} placeholder={label} value={value} onChange={(_, d) => onChange(d.value)} />
      {children}
    </div>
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
    setError(undefined);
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

/** A page: its heading, the content, and Save / Discard (enabled while something changed; `saveAlwaysEnabled`: 365's Junk email page, where both are enabled at rest, live capture settings-mail-junk-email). */
/** `back`: above the heading (a "Back to list" button); `footer`: the page's own buttons in the pinned bar (a form with its own Save / Discard). */
export function Page<T>({ title, state, children, noFooter, skeleton, auto, saveAlwaysEnabled, back, footer }: { title: string; state?: PageState<T>; children: ReactNode; noFooter?: boolean; skeleton?: ReactNode; auto?: boolean; saveAlwaysEnabled?: boolean; back?: ReactNode; footer?: ReactNode }) {
  const styles = useStyles();
  // `auto`: 365's pages without a Save button store a change as soon as it is made (settings-* captures).
  const { dirty, saving, value, error, save } = state ?? { dirty: false, saving: false, value: undefined, error: undefined, save: async () => undefined };
  const saveRef = useRef(save);
  saveRef.current = save;
  useEffect(() => {
    if (!auto || !dirty || saving || error) return;
    const t = setTimeout(() => void saveRef.current(), 400);
    return () => clearTimeout(t);
  }, [auto, dirty, saving, value, error]);
  return (
    <div className={styles.page}>
      <div className={styles.body}>
        {back}
        <h2 className={styles.heading}>{title}</h2>
        {state?.error && (
          <MessageBar intent="error" style={{ marginBottom: 12 }}>
            <MessageBarBody>{state.error}</MessageBarBody>
          </MessageBar>
        )}
        {state?.saved && !state.dirty && !auto && (
          <MessageBar intent="success" style={{ marginBottom: 12 }}>
            <MessageBarBody>Your changes have been saved.</MessageBarBody>
          </MessageBar>
        )}
        {state && state.value === undefined && !state.error ? (skeleton ?? <Spinner size="small" label="Loading..." />) : children}
      </div>
      {footer && <div className={styles.footer}>{footer}</div>}
      {state && !noFooter && !auto && (
        <div className={styles.footer}>
          <Button appearance="primary" disabled={(!state.dirty && !saveAlwaysEnabled) || state.saving} onClick={() => void state.save()}>
            {state.saving ? 'Saving...' : 'Save'}
          </Button>
          <Button disabled={(!state.dirty && !saveAlwaysEnabled) || state.saving} onClick={state.discard}>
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
