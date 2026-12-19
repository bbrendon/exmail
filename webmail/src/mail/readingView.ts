// View > Zoom and Light Reading Pane (365 strings "Zoom", "Zoom in", "Zoom out", "Light Reading Pane", "View with a light
// background"): how the reading pane shows a message body. Kept in the browser like the other view choices
// (settings/local.ts); Exchange has no mailbox setting for them.

import { useSyncExternalStore } from 'react';

export const ZOOM_STEPS = [50, 75, 90, 100, 110, 125, 150, 175, 200] as const;
export const READING_VIEW_KEY = 'exmail.webmail.readingView';

export interface ReadingView {
  /** Percent of the body's size. */
  zoom: number;
  /** In the dark theme: the body on a light background. */
  light: boolean;
}

export const DEFAULT_READING_VIEW: ReadingView = { zoom: 100, light: false };

export function parseReadingView(raw: string | null | undefined): ReadingView {
  let o: Record<string, unknown> = {};
  try {
    const v: unknown = JSON.parse(raw ?? 'null');
    if (v && typeof v === 'object') o = v as Record<string, unknown>;
  } catch {
    // Not JSON: the defaults.
  }
  const zoom = typeof o.zoom === 'number' && (ZOOM_STEPS as readonly number[]).includes(o.zoom) ? o.zoom : DEFAULT_READING_VIEW.zoom;
  return { zoom, light: o.light === true };
}

/** The next step up (`+1`) or down (`-1`) from `zoom`, staying within the steps. */
export function stepZoom(zoom: number, dir: 1 | -1): number {
  const i = ZOOM_STEPS.findIndex((z) => z >= zoom);
  const at = i < 0 ? ZOOM_STEPS.length - 1 : i;
  return ZOOM_STEPS[Math.min(ZOOM_STEPS.length - 1, Math.max(0, at + dir))];
}

const listeners = new Set<() => void>();
let current: ReadingView | null = null;
let raw = '';

function read(): ReadingView {
  let s: string | null = null;
  try {
    s = globalThis.localStorage?.getItem(READING_VIEW_KEY) ?? null;
  } catch {
    s = null;
  }
  if (current && (s ?? '') === raw) return current;
  raw = s ?? '';
  current = parseReadingView(s);
  return current;
}

export function saveReadingView(patch: Partial<ReadingView>): void {
  const next = { ...read(), ...patch };
  const text = JSON.stringify(next);
  try {
    globalThis.localStorage?.setItem(READING_VIEW_KEY, text);
  } catch {
    // Blocked: this page only.
  }
  raw = text;
  current = parseReadingView(text);
  listeners.forEach((l) => l());
}

export function useReadingView(): ReadingView {
  return useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    read,
    () => DEFAULT_READING_VIEW,
  );
}
