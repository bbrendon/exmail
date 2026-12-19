// Settings pages read ahead: the Calendar settings are fetched when the mail view loads its prefs, so opening
// Settings > Calendar draws the form at once (365 shows no skeleton). A warmed page is used once and only for a short
// time, so a form never shows stale values after a save.

import type { SettingsApi, SettingsPage, PageTypes } from './api';

const TTL_MS = 30_000;
const warm = new Map<string, { at: number; p: Promise<unknown> }>();

export function warmPage(api: SettingsApi, page: SettingsPage): void {
  const hit = warm.get(page);
  if (hit && Date.now() - hit.at < TTL_MS) return;
  const p = api.page(page);
  p.catch(() => warm.delete(page));
  warm.set(page, { at: Date.now(), p });
}

/** The page: the warmed read when there is a fresh one (taken once), else a new read. */
export function takePage<P extends SettingsPage>(api: SettingsApi, page: P): Promise<PageTypes[P]> {
  const hit = warm.get(page);
  warm.delete(page);
  if (hit && Date.now() - hit.at < TTL_MS) return hit.p as Promise<PageTypes[P]>;
  return api.page(page);
}
