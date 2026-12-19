// Light/dark theme (analysis/95-webmail.md §1.4-1.6). Dark is Fluent's webDarkTheme unchanged; light is Fluent's light
// theme built on Outlook on the web's own brand ramp. The font stack stays Fluent's default, which is exactly OWA's
// (`'Segoe UI', 'Segoe UI Web (West European)', ...`); fonts.css maps the second name to the owner's files.
// The choice is kept in localStorage; without one the theme follows the system (prefers-color-scheme).

import { createLightTheme, webDarkTheme, webLightTheme, type BrandVariants, type Theme } from '@fluentui/react-components';

export type ThemeName = 'light' | 'dark';
/** The Appearance setting: a fixed theme, or the system's (Settings > General > Appearance). */
export type ThemeMode = ThemeName | 'system';

export const THEME_KEY = 'exmail.webmail.theme';

/** OWA's light brand ramp (§1.4). Steps 10, 20 and 90 are not used by any light token: Fluent's web ramp. */
export const OWA_LIGHT_BRAND: BrandVariants = {
  10: '#061724',
  20: '#082338',
  30: '#0062AF',
  40: '#0062AF',
  50: '#0062AF',
  60: '#006DC3',
  70: '#0078D7',
  80: '#1E88DC',
  90: '#2886DE',
  100: '#6DAEE2',
  110: '#9FC5E4',
  120: '#BED9EF',
  130: '#DCECF9',
  140: '#E8F3FB',
  150: '#F4F9FD',
  160: '#F4F9FD',
};

export const themes: Record<ThemeName, Theme> = {
  light: { ...createLightTheme(OWA_LIGHT_BRAND), fontFamilyBase: webLightTheme.fontFamilyBase },
  dark: webDarkTheme,
};

/** The font stack of the app (also used inside the message body frame). */
export const FONT_FAMILY = webLightTheme.fontFamilyBase;

/**
 * OWA's own colours that are not Fluent tokens (§1.5, §1.6), per theme. They are set as CSS variables on the app's
 * root (`var(--wm-...)`), see `shellVars`.
 */
export const OWA_COLORS: Record<ThemeName, Record<string, string>> = {
  dark: {
    headerBackground: '#0A0A0A',
    headerTextIcons: '#ADADAD',
    headerBrandText: '#479EF5',
    headerSearchBoxBackground: '#292929',
    headerSearchBoxIcon: '#ADADAD',
    headerButtonsHover: '#2E2E2E',
    rowHover: '#0C3B5E',
    rowSelected: '#0A2E4A',
    rowSelectedUnfocused: '#3D3D3D',
    folderSelected: '#333333',
    folderCount: '#77B7F7',
    themePrimary: '#479EF5',
    customBlueForeground1: '#3595DE',
    appBarHover: '#141414',
    // The calendar view switcher of the ribbon (§2.10): gray icons, the selected view on a neutral background.
    ribbonGray: '#ADADAD',
    ribbonPressed: '#3D3D3D',
    // Message rows' round check (§2.4) and the context menu's command colours (§2.6).
    checkIdle: '#858585',
    menuReply: '#BB68C6',
    menuMove: '#3595DE',
  },
  light: {
    headerBackground: '#F0F0F0',
    headerTextIcons: '#616161',
    headerBrandText: '#0F6CBD',
    headerSearchBoxBackground: '#FAFAFA',
    headerSearchBoxIcon: '#616161',
    headerButtonsHover: '#FAFAFA',
    rowHover: '#EBF3FC',
    rowSelected: '#CFE4FA',
    rowSelectedUnfocused: '#E0E0E0',
    folderSelected: '#E6E6E6',
    folderCount: '#0062AF',
    themePrimary: '#0078D7',
    customBlueForeground1: '#0078D4',
    appBarHover: '#F5F5F5',
    ribbonGray: '#616161',
    ribbonPressed: '#F5F5F5',
    checkIdle: '#808080',
    menuReply: '#881798',
    menuMove: '#0078D4',
  },
};

/** `var(--wm-<name>)` for a key of OWA_COLORS. */
export function owa(name: keyof (typeof OWA_COLORS)['dark']): string {
  return `var(--wm-${name})`;
}

/** The CSS variables of OWA_COLORS for one theme (an inline style object). */
export function shellVars(theme: ThemeName): Record<string, string> {
  return Object.fromEntries(Object.entries(OWA_COLORS[theme]).map(([k, v]) => [`--wm-${k}`, v]));
}

export function initialTheme(
  storage: Pick<Storage, 'getItem'> | undefined = globalThis.localStorage,
  prefersDark: boolean = globalThis.matchMedia?.('(prefers-color-scheme: dark)').matches ?? false,
): ThemeName {
  let saved: string | null = null;
  try {
    saved = storage?.getItem(THEME_KEY) ?? null;
  } catch {
    // Storage blocked: follow the system.
  }
  if (saved === 'light' || saved === 'dark') return saved;
  return prefersDark ? 'dark' : 'light';
}

export function saveTheme(name: ThemeName, storage: Pick<Storage, 'setItem'> | undefined = globalThis.localStorage): void {
  try {
    storage?.setItem(THEME_KEY, name);
  } catch {
    // Storage blocked: the choice lasts for this page only.
  }
}

/** The saved Appearance mode; without one (or with junk) the system decides. */
export function initialMode(storage: Pick<Storage, 'getItem'> | undefined = globalThis.localStorage): ThemeMode {
  try {
    const saved = storage?.getItem(THEME_KEY);
    if (saved === 'light' || saved === 'dark' || saved === 'system') return saved;
  } catch {
    // Storage blocked: follow the system.
  }
  return 'system';
}

export function saveMode(mode: ThemeMode, storage: Pick<Storage, 'setItem'> | undefined = globalThis.localStorage): void {
  try {
    storage?.setItem(THEME_KEY, mode);
  } catch {
    // Storage blocked: the choice lasts for this page only.
  }
}

export function resolveTheme(mode: ThemeMode, prefersDark: boolean): ThemeName {
  return mode === 'system' ? (prefersDark ? 'dark' : 'light') : mode;
}
