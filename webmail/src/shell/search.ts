// The title-bar search, scoped to the active app (analysis/95-webmail.md §2.1): Calendar searches events, People
// searches contacts and the directory. The Shell keeps the query (cleared when the app changes); the Header edits it
// and the views read it.

import { createContext, useContext } from 'react';

export type SearchScope = 'mail' | 'calendar' | 'people' | 'todo';

export interface ShellSearch {
  /** The committed query of the active app ('' when none). */
  query: string;
  setQuery: (q: string) => void;
  /** Sets the query of another app (the search box's Events suggestions open Calendar with it). */
  setQueryFor: (scope: SearchScope, q: string) => void;
}

export const SearchContext = createContext<ShellSearch>({ query: '', setQuery: () => undefined, setQueryFor: () => undefined });

export const useShellSearch = () => useContext(SearchContext);

/** The app a path belongs to. */
export function scopeOf(pathname: string): SearchScope {
  if (/^\/calendar(\/|$)/.test(pathname)) return 'calendar';
  if (/^\/people(\/|$)/.test(pathname)) return 'people';
  if (/^\/todo(\/|$)/.test(pathname)) return 'todo';
  return 'mail';
}

/** The search box's label and placeholder per app (People: "Search contacts and directory", §2.12). */
export const SEARCH_LABEL: Record<SearchScope, { label: string; placeholder: string }> = {
  mail: { label: 'Search for email, meetings, files and more.', placeholder: 'Search' },
  calendar: { label: 'Search events', placeholder: 'Search' },
  people: { label: 'Search contacts and directory', placeholder: 'Search contacts and directory' },
  todo: { label: 'Search tasks', placeholder: 'Search tasks' },
};

/** The longest query the server takes. */
export const MAX_QUERY = 255;
