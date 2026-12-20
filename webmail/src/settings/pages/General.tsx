// Settings > General: Language and time, Appearance, Accessibility.

import {
  Checkbox,
  Dropdown,
  Field,
  Link,
  Option,
  Radio,
  RadioGroup,
  Text,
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
import { saveLocalPrefs, useLocalPrefs } from '../local';
import { Hint, InfoTip, Page, SectionHeading, usePageState } from '../parts';

const useStyles = makeStyles({
  field: { maxWidth: '420px', marginBottom: '12px' },
  wide: { maxWidth: 'none', marginBottom: '12px' },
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
  /** The mailbox's language as the server names it (shown while the list of languages is not loaded or has another spelling). */
  languageName: string;
}

export function LanguagePage({ api }: { api: SettingsApi }) {
  const styles = useStyles();
  const [languages, setLanguages] = useState<LanguageInfo[]>([]);
  const [zones, setZones] = useState<TimeZoneInfo[]>([]);
  const [formats, setFormats] = useState<RegionalFormats>();
  const state = usePageState<Regional>(
    async () => {
      const s = await api.mailboxSettings();
      return { locale: s.language.locale, languageName: s.language.displayName ?? '', dateFormat: s.dateFormat, timeFormat: s.timeFormat, timeZone: s.timeZone };
    },
    async (v, o) => {
      const patch: Record<string, unknown> = { dateFormat: v.dateFormat, timeFormat: v.timeFormat };
      if (v.locale !== o.locale) patch.language = { locale: v.locale };
      if (v.timeZone !== o.timeZone) patch.timeZone = v.timeZone;
      const s = await api.updateMailboxSettings(patch);
      return { locale: s.language.locale, languageName: s.language.displayName ?? '', dateFormat: s.dateFormat, timeFormat: s.timeFormat, timeZone: s.timeZone };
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
  // 365 (locale key `TvRwCb`: "Date format (for example, September 1, {0}, is displayed as follows)"; live capture settings-general-language-and-time:
  // "9/1/2027" taken on 2026-12-19, so {0} is the next year): the date sample is September 1; the time sample is a range from
  // 1:01 AM to 11:59 PM ("1:01 AM - 11:59 PM").
  const year = useMemo(() => new Date().getFullYear() + 1, []);
  const sample = useMemo(() => new Date(year, 8, 1, 1, 1), [year]);
  const sampleEnd = useMemo(() => new Date(year, 8, 1, 23, 59), [year]);
  const timeSample = (f: string) => `${formatPattern(f, sample)} - ${formatPattern(f, sampleEnd)}`;
  const [zoneOpen, setZoneOpen] = useState(false);
  const dates = formats?.dateFormats ?? (v ? [v.dateFormat] : []);
  const times = formats?.timeFormats ?? (v ? [v.timeFormat] : []);
  const zoneName = zones.find((z) => z.alias === v?.timeZone)?.displayName ?? v?.timeZone ?? '';
  const languageName = languages.find((l) => l.locale.toLowerCase() === v?.locale.toLowerCase())?.displayName ?? v?.languageName ?? v?.locale ?? '';
  return (
    <Page title="Language and time" state={state} auto>
      {v && (
        <>
          <Field label="Language (Country/Region)" className={styles.field}>
            <Dropdown
              style={{ width: 358, minWidth: 358 }}
              value={languageName}
              selectedOptions={[languages.find((l) => l.locale.toLowerCase() === v.locale.toLowerCase())?.locale ?? v.locale]}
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
          <Field label={`Date format (for example, September 1, ${year}, is displayed as follows)`} className={styles.wide}>
            <Dropdown style={{ width: 248, minWidth: 248 }} value={formatPattern(v.dateFormat, sample)} selectedOptions={[v.dateFormat]} onOptionSelect={(_, d) => d.optionValue && state.set({ dateFormat: d.optionValue })}>
              {dates.map((f) => (
                <Option key={f} value={f} text={formatPattern(f, sample)}>
                  {formatPattern(f, sample)}
                </Option>
              ))}
            </Dropdown>
          </Field>
          <Field label="Time format" className={styles.field}>
            <Dropdown style={{ width: 248, minWidth: 248 }} value={timeSample(v.timeFormat)} selectedOptions={[v.timeFormat]} onOptionSelect={(_, d) => d.optionValue && state.set({ timeFormat: d.optionValue })}>
              {times.map((f) => (
                <Option key={f} value={f} text={timeSample(f)}>
                  {timeSample(f)}
                </Option>
              ))}
            </Dropdown>
          </Field>
          {/* 365 (`Vr$ELb` "Time zone", `Change`): its own label, then the zone's text and the Change button on one line; the list opens from it. */}
          <Field label="Time zone" className={styles.wide}>
            <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
              <Text>{zoneName}</Text>
              <Link as="button" style={{ height: 20, lineHeight: '20px' }} onClick={() => setZoneOpen((o) => !o)} aria-expanded={zoneOpen}>
                Change
              </Link>
            </div>
          </Field>
          {zoneOpen && (
            <Field className={styles.field}>
              <Dropdown aria-label="Current time zone" value={zoneName} selectedOptions={[v.timeZone]} onOptionSelect={(_, d) => d.optionValue && state.set({ timeZone: d.optionValue })} listbox={{ style: { maxHeight: 320 } }}>
                {zones.map((z) => (
                  <Option key={z.alias} value={z.alias}>
                    {z.displayName}
                  </Option>
                ))}
              </Dropdown>
            </Field>
          )}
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
  const local = useLocalPrefs();
  type V = { keyboardShortcuts: 'outlook' | 'off' | 'hotmail' | 'yahoo' | 'gmail'; preferAccessibleContent: boolean; keytips: boolean; noticesStay: boolean };
  const state = usePageState<V>(
    async () => {
      const a = await api.page('accessibility');
      return { keyboardShortcuts: a.keyboardShortcuts, preferAccessibleContent: a.preferAccessibleContent, keytips: local.keytips, noticesStay: local.noticesStay };
    },
    async (v) => {
      saveLocalPrefs({ keytips: v.keytips, noticesStay: v.noticesStay });
      const a = await api.updatePage('accessibility', { keyboardShortcuts: v.keyboardShortcuts, preferAccessibleContent: v.preferAccessibleContent });
      return { keyboardShortcuts: a.keyboardShortcuts, preferAccessibleContent: a.preferAccessibleContent, keytips: v.keytips, noticesStay: v.noticesStay };
    },
  );
  return (
    <Page title="Accessibility" state={state} auto>
      {state.value && (
        <>
          <SectionHeading id="shortcuts">Keyboard shortcuts</SectionHeading>
          <Hint>
            {/* 365 (live capture settings-general-accessibility): the sentence holds "supported shortcuts" as an inline button named "View supported shortcuts", then the information button. */}
            You can perform many common tasks using the keyboard. You can choose which version of shortcuts you'd like to use, or turn them off. View{' '}
            <Link as="button" aria-label="View supported shortcuts" style={{ height: 20, lineHeight: '20px', verticalAlign: 'baseline' }} onClick={() => setList(true)}>
              supported shortcuts
            </Link>
            . <InfoTip content="The shortcuts work in the mail list, the reading pane and the compose form." />
          </Hint>
          <Text block style={{ marginBottom: 4 }}>Select which option you'd like to use:</Text>
          <RadioGroup aria-labelledby="shortcuts" value={state.value.keyboardShortcuts} onChange={(_, d) => state.set({ keyboardShortcuts: d.value as 'outlook' | 'off' })}>
            <Radio value="outlook" label="Outlook" />
            <Radio value="hotmail" label="Outlook.com" disabled />
            <Radio value="yahoo" label="Yahoo Mail" disabled />
            <Radio value="gmail" label="Gmail" disabled />
            <Radio value="off" label="Turn off keyboard shortcuts" />
          </RadioGroup>
          {/* 365 (live capture settings-general-accessibility): Keyboard shortcuts, Keytips `w85Vkb`, Accessible content `YG$Ql`, Adjust timing
              `ljK_u`. Keytips: mail/keytips.tsx shows the ribbon badges on Alt; the accessible content request is Exchange's `PreferAccessibleContent`. */}
          <SectionHeading id="keytips">Keytips</SectionHeading>
          <Checkbox label="Show keytips when you press the Alt key" checked={state.value.keytips} onChange={(_, d) => state.set({ keytips: d.checked === true })} />
          <SectionHeading id="accessible">Accessible content</SectionHeading>
          <Checkbox label="Ask senders to write accessible content" checked={state.value.preferAccessibleContent} onChange={(_, d) => state.set({ preferAccessibleContent: d.checked === true })} />
          <SectionHeading id="timing">Adjust timing</SectionHeading>
          <Checkbox label="Show error notifications and action confirmations until I dismiss them" checked={state.value.noticesStay} onChange={(_, d) => state.set({ noticesStay: d.checked === true })} />
          <ShortcutsDialog open={list} onClose={() => setList(false)} />
        </>
      )}
    </Page>
  );
}
