// The master category list (crates/ex-webmail/src/categories.rs: Exchange's CategoryList configuration, which OWA, EWS
// and Outlook share): read once per page, kept up to date by this page's own changes.

import { useCallback, useEffect, useState } from 'react';
import type { ApiClient } from '../../api/client';
import { useApi } from '../../api/context';
import type { MasterCategory } from '../../api/types';

const BASE = '/me/outlook/masterCategories';

export class CategoryApi {
  constructor(private readonly api: ApiClient) {}

  async list(): Promise<MasterCategory[]> {
    return (await this.api.request<{ value: MasterCategory[] }>(BASE)).value;
  }

  create(displayName: string, color: string): Promise<MasterCategory> {
    return this.api.request<MasterCategory>(BASE, { method: 'POST', body: { displayName, color } });
  }

  recolor(id: string, color: string): Promise<MasterCategory> {
    return this.api.request<MasterCategory>(`${BASE}/${encodeURIComponent(id)}`, { method: 'PATCH', body: { color } });
  }

  remove(id: string): Promise<void> {
    return this.api.request<void>(`${BASE}/${encodeURIComponent(id)}`, { method: 'DELETE' });
  }
}

let cache: { client: ApiClient; list: MasterCategory[] | null; loading: Promise<void> | null } | null = null;
const listeners = new Set<() => void>();
const notify = () => listeners.forEach((l) => l());

function ensure(client: ApiClient): void {
  if (cache && cache.client === client) return;
  const c: { client: ApiClient; list: MasterCategory[] | null; loading: Promise<void> | null } = { client, list: null, loading: null };
  cache = c;
  c.loading = new CategoryApi(client).list().then(
    (l) => {
      c.list = l;
      c.loading = null;
      notify();
    },
    () => {
      c.list = [];
      c.loading = null;
      notify();
    },
  );
}

/** The categories with name, colour and id, and the changes of the list (each saved on the server first). */
export interface MasterCategories {
  list: MasterCategory[];
  create: (name: string, color: string) => Promise<MasterCategory>;
  recolor: (id: string, color: string) => Promise<void>;
  remove: (id: string) => Promise<void>;
}

export function useMasterCategories(): MasterCategories {
  const client = useApi();
  const [, setTick] = useState(0);
  useEffect(() => {
    const l = () => setTick((t) => t + 1);
    listeners.add(l);
    ensure(client);
    return () => void listeners.delete(l);
  }, [client]);
  const set = (f: (l: MasterCategory[]) => MasterCategory[]) => {
    if (cache && cache.client === client) cache.list = f(cache.list ?? []);
    notify();
  };
  const create = useCallback(
    async (name: string, color: string) => {
      const c = await new CategoryApi(client).create(name, color);
      set((l) => [...l.filter((x) => x.id !== c.id), c]);
      return c;
    },
    [client],
  );
  const recolor = useCallback(
    async (id: string, color: string) => {
      const c = await new CategoryApi(client).recolor(id, color);
      set((l) => l.map((x) => (x.id === id ? c : x)));
    },
    [client],
  );
  const remove = useCallback(
    async (id: string) => {
      await new CategoryApi(client).remove(id);
      set((l) => l.filter((x) => x.id !== id));
    },
    [client],
  );
  const list = cache && cache.client === client ? (cache.list ?? []) : [];
  return { list, create, recolor, remove };
}

/** Categories after toggling `name` on a set of messages: added to all unless all have it, then removed from all. */
export function toggledCategories(current: readonly (readonly string[] | undefined)[], name: string): { on: boolean } {
  const has = (l: readonly string[] | undefined) => (l ?? []).some((c) => c.toLowerCase() === name.toLowerCase());
  return { on: !current.every(has) };
}

/** One message's categories with `name` added or removed (names compare ignoring case, as Exchange's do). */
export function withCategory(list: readonly string[] | undefined, name: string, on: boolean): string[] {
  const rest = (list ?? []).filter((c) => c.toLowerCase() !== name.toLowerCase());
  return on ? [...rest, name] : rest;
}
