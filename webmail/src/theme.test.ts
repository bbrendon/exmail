import { describe, expect, it } from 'vitest';
import { webDarkTheme, webLightTheme } from '@fluentui/react-components';
import { FONT_FAMILY, OWA_COLORS, THEME_KEY, initialTheme, saveTheme, shellVars, themes } from './theme';

function memory(): Storage {
  const m = new Map<string, string>();
  return {
    getItem: (k: string) => m.get(k) ?? null,
    setItem: (k: string, v: string) => void m.set(k, v),
  } as Storage;
}

describe('theme', () => {
  it('follows the system until the user chooses, then keeps the choice', () => {
    const s = memory();
    expect(initialTheme(s, false)).toBe('light');
    expect(initialTheme(s, true)).toBe('dark');
    saveTheme('light', s);
    expect(s.getItem(THEME_KEY)).toBe('light');
    expect(initialTheme(s, true)).toBe('light');
  });

  it('ignores junk and blocked storage', () => {
    const s = memory();
    s.setItem(THEME_KEY, 'purple');
    expect(initialTheme(s, true)).toBe('dark');
    const blocked = { getItem: () => { throw new Error('denied'); } } as unknown as Storage;
    expect(initialTheme(blocked, false)).toBe('light');
  });
});

describe('theme tokens (analysis/95-webmail.md §1.4)', () => {
  it('dark is webDarkTheme unchanged', () => {
    expect(themes.dark).toEqual(webDarkTheme);
  });

  it('light differs from webLightTheme only in the brand tokens of the OWA ramp', () => {
    const light = themes.light as unknown as Record<string, unknown>;
    const web = webLightTheme as unknown as Record<string, unknown>;
    const diff = Object.keys(web).filter((k) => light[k] !== web[k]);
    expect(diff.every((k) => /Brand|NeutralStrokeAccessibleSelected/.test(k))).toBe(true);
    expect(diff.length).toBe(49);
    expect(light.colorBrandBackground).toBe('#1E88DC');
    expect(light.colorBrandForegroundLink).toBe('#0078D7');
    expect(light.colorBrandBackgroundSelected).toBe('#006DC3');
    expect(light.colorBrandBackgroundPressed).toBe('#0062AF');
    expect(light.colorBrandBackground2).toBe('#F4F9FD');
    expect(light.colorBrandStroke2).toBe('#E8F3FB');
    expect(light.colorBrandForegroundInverted).toBe('#6DAEE2');
    // The capture's #F98845 was a theme-switch artifact: Fluent's value stays.
    expect(light.colorStatusWarningForeground3).toBe(web.colorStatusWarningForeground3);
    expect(light.fontFamilyBase).toBe(web.fontFamilyBase);
  });

  it('uses Fluent\'s default font stack (no Segoe UI Variable)', () => {
    expect(FONT_FAMILY).toBe(webLightTheme.fontFamilyBase);
    expect(FONT_FAMILY).not.toMatch(/Variable/);
  });

  it('exposes the OWA colours of each theme as CSS variables', () => {
    expect(shellVars('dark')['--wm-headerBackground']).toBe('#0A0A0A');
    expect(shellVars('light')['--wm-headerBackground']).toBe('#F0F0F0');
    expect(Object.keys(OWA_COLORS.dark).sort()).toEqual(Object.keys(OWA_COLORS.light).sort());
  });
});
