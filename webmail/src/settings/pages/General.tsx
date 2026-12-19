// Settings > General: Language and time, Appearance, Accessibility.

import {
  Dropdown,
  Field,
  Link,
  Option,
  Radio,
  RadioGroup,
  makeStyles,
  mergeClasses,
  tokens,
} from '@fluentui/react-components';
import { Checkmark16Filled } from '@fluentui/react-icons';
import { useEffect, useMemo, useState } from 'react';
import type { ThemeMode } from '../../theme';
import type { LanguageInfo, RegionalFormats, SettingsApi, TimeZoneInfo } from '../api';
import { formatPattern } from '../format';
import { ShortcutsDialog } from '../../mail/ShortcutsDialog';
import { Hint, Page, SectionHeading, usePageState } from '../parts';

const useStyles = makeStyles({
  field: { maxWidth: '420px', marginBottom: '12px' },
  swatches: { display: 'flex', flexWrap: 'wrap', marginTop: '4px' },
  swatch: {
    width: '48px',
    height: '48px',
    margin: '0 8px 8px 0',
    borderRadius: tokens.borderRadiusMedium,
    display: 'flex',
    alignItems: 'center',
    justifyContent: 'center',
    cursor: 'pointer',
    border: `${tokens.strokeWidthThick} solid transparent`,
    color: '#FFFFFF',
  },
  swatchSelected: { border: `${tokens.strokeWidthThick} solid ${tokens.colorNeutralForeground1}` },
  table: { borderCollapse: 'collapse', '& td': { padding: '4px 16px 4px 0', verticalAlign: 'top' } },
  keys: { fontFamily: tokens.fontFamilyMonospace, whiteSpace: 'nowrap' },
});

interface Regional {
  locale: string;
  dateFormat: string;
  timeFormat: string;
  timeZone: string;
}

export function LanguagePage({ api }: { api: SettingsApi }) {
  const styles = useStyles();
  const [languages, setLanguages] = useState<LanguageInfo[]>([]);
  const [zones, setZones] = useState<TimeZoneInfo[]>([]);
  const [formats, setFormats] = useState<RegionalFormats>();
  const state = usePageState<Regional>(
    async () => {
      const s = await api.mailboxSettings();
      return { locale: s.language.locale, dateFormat: s.dateFormat, timeFormat: s.timeFormat, timeZone: s.timeZone };
    },
    async (v, o) => {
      const patch: Record<string, unknown> = { dateFormat: v.dateFormat, timeFormat: v.timeFormat };
      if (v.locale !== o.locale) patch.language = { locale: v.locale };
      if (v.timeZone !== o.timeZone) patch.timeZone = v.timeZone;
      const s = await api.updateMailboxSettings(patch);
      return { locale: s.language.locale, dateFormat: s.dateFormat, timeFormat: s.timeFormat, timeZone: s.timeZone };
    },
  );
  useEffect(() => {
    api.languages().then(setLanguages, () => undefined);
    api.timeZones().then(setZones, () => undefined);
  }, [api]);
  const locale = state.value?.locale;
  useEffect(() => {
    if (!locale) return;
    let live = true;
    api.regionalFormats(locale).then((f) => live && setFormats(f), () => undefined);
    return () => {
      live = false;
    };
  }, [api, locale]);
  const v = state.value;
  const sample = useMemo(() => new Date(new Date().getFullYear(), 0, 31, 13, 5), []);
  const dates = formats?.dateFormats ?? (v ? [v.dateFormat] : []);
  const times = formats?.timeFormats ?? (v ? [v.timeFormat] : []);
  const zoneName = zones.find((z) => z.alias === v?.timeZone)?.displayName ?? v?.timeZone ?? '';
  const languageName = languages.find((l) => l.locale === v?.locale)?.displayName ?? v?.locale ?? '';
  return (
    <Page title="Language and time" state={state}>
      {v && (
        <>
          <Field label="Language" className={styles.field}>
            <Dropdown
              value={languageName}
              selectedOptions={[v.locale]}
              onOptionSelect={async (_, d) => {
                if (!d.optionValue || d.optionValue === v.locale) return;
                // A new language comes with its own date and time formats (Outlook resets them).
                const f = await api.regionalFormats(d.optionValue).catch(() => undefined);
                state.set({ locale: d.optionValue, ...(f ? { dateFormat: f.defaultDateFormat, timeFormat: f.defaultTimeFormat } : {}) });
              }}
            >
              {languages.map((l) => (
                <Option key={l.locale} value={l.locale}>
                  {l.displayName}
                </Option>
              ))}
            </Dropdown>
          </Field>
          <Field label="Date format" className={styles.field}>
            <Dropdown value={formatPattern(v.dateFormat, sample)} selectedOptions={[v.dateFormat]} onOptionSelect={(_, d) => d.optionValue && state.set({ dateFormat: d.optionValue })}>
              {dates.map((f) => (
                <Option key={f} value={f} text={formatPattern(f, sample)}>
                  {formatPattern(f, sample)}
                </Option>
              ))}
            </Dropdown>
          </Field>
          <Field label="Time format" className={styles.field}>
            <Dropdown value={formatPattern(v.timeFormat, sample)} selectedOptions={[v.timeFormat]} onOptionSelect={(_, d) => d.optionValue && state.set({ timeFormat: d.optionValue })}>
              {times.map((f) => (
                <Option key={f} value={f} text={formatPattern(f, sample)}>
                  {formatPattern(f, sample)}
                </Option>
              ))}
            </Dropdown>
          </Field>
          <Field label="Current time zone" className={styles.field}>
            <Dropdown value={zoneName} selectedOptions={[v.timeZone]} onOptionSelect={(_, d) => d.optionValue && state.set({ timeZone: d.optionValue })} listbox={{ style: { maxHeight: 320 } }}>
              {zones.map((z) => (
                <Option key={z.alias} value={z.alias}>
                  {z.displayName}
                </Option>
              ))}
            </Dropdown>
          </Field>
        </>
      )}
    </Page>
  );
}

/** The colour themes of the client: only Outlook's default blue (other themes are not built). */
const THEMES = [{ id: 'blue', name: 'Blue (default)', color: '#0F6CBD' }];

export function AppearancePage({ mode, onMode }: { mode: ThemeMode; onMode: (m: ThemeMode) => void }) {
  const styles = useStyles();
  const state = usePageState<{ mode: ThemeMode }>(
    async () => ({ mode }),
    async (v) => {
      onMode(v.mode);
      return v;
    },
  );
  return (
    <Page title="Appearance" state={state}>
      {state.value && (
        <>
          <SectionHeading id="appearance-mode">Dark mode</SectionHeading>
          <RadioGroup aria-labelledby="appearance-mode" value={state.value.mode} onChange={(_, d) => state.set({ mode: d.value as ThemeMode })}>
            <Radio value="light" label="Light" />
            <Radio value="dark" label="Dark" />
            <Radio value="system" label="Use system setting" />
          </RadioGroup>
          <SectionHeading id="appearance-theme">Theme</SectionHeading>
          <div className={styles.swatches} role="listbox" aria-labelledby="appearance-theme">
            {THEMES.map((t) => (
              <div key={t.id} role="option" aria-selected="true" aria-label={t.name} title={t.name} tabIndex={0} className={mergeClasses(styles.swatch, styles.swatchSelected)} style={{ backgroundColor: t.color }}>
                <Checkmark16Filled />
              </div>
            ))}
          </div>
          <Hint>Outlook's other colour themes are not available in this client.</Hint>
        </>
      )}
    </Page>
  );
}

export function AccessibilityPage({ api }: { api: SettingsApi }) {
  const [list, setList] = useState(false);
  const state = usePageState(
    () => api.page('accessibility'),
    (v) => api.updatePage('accessibility', { keyboardShortcuts: v.keyboardShortcuts }),
  );
  return (
    <Page title="Accessibility" state={state}>
      {state.value && (
        <>
          <SectionHeading id="shortcuts">Keyboard shortcuts</SectionHeading>
          <Hint>
            Choose a keyboard shortcut scheme.{' '}
            <Link as="button" onClick={() => setList(true)}>
              View supported shortcuts
            </Link>
          </Hint>
          <RadioGroup aria-labelledby="shortcuts" value={state.value.keyboardShortcuts} onChange={(_, d) => state.set({ keyboardShortcuts: d.value as 'outlook' | 'off' })}>
            <Radio value="outlook" label="Outlook" />
            <Radio value="hotmail" label="Outlook.com" disabled />
            <Radio value="yahoo" label="Yahoo Mail" disabled />
            <Radio value="gmail" label="Gmail" disabled />
            <Radio value="off" label="Turn off keyboard shortcuts" />
          </RadioGroup>
          <ShortcutsDialog open={list} onClose={() => setList(false)} />
        </>
      )}
    </Page>
  );
}
