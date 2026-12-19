import { describe, expect, it } from 'vitest';
import type { MailFolder } from '../api/types';
import { DEFAULT_FAVORITES, FAVORITES_KEY, favoriteFolders, favoriteRef, loadFavorites, moveFavorite, saveFavorites, toggleFavorite } from './favorites';

function memory(): Storage {
  const m = new Map<string, string>();
  return { getItem: (k: string) => m.get(k) ?? null, setItem: (k: string, v: string) => void m.set(k, v) } as Storage;
}

function f(displayName: string, wellKnownName: string | null, id: string): MailFolder {
  return { id, displayName, parentFolderId: '1', childFolderCount: 0, unreadItemCount: 0, totalItemCount: 0, sizeInBytes: 0, isHidden: false, wellKnownName };
}

describe('favorites', () => {
  it('defaults to Inbox, Sent Items and Drafts, and keeps the user choice', () => {
    const s = memory();
    expect(loadFavorites(s)).toEqual(DEFAULT_FAVORITES);
    saveFavorites(toggleFavorite(loadFavorites(s), '42'), s);
    expect(loadFavorites(s)).toEqual(['inbox', 'sentitems', 'drafts', '42']);
    saveFavorites(toggleFavorite(loadFavorites(s), 'inbox'), s);
    expect(loadFavorites(s)).toEqual(['sentitems', 'drafts', '42']);
    saveFavorites([], s);
    expect(loadFavorites(s)).toEqual([]);
  });

  it('ignores junk and blocked storage', () => {
    const s = memory();
    s.setItem(FAVORITES_KEY, '{"a":1}');
    expect(loadFavorites(s)).toEqual(DEFAULT_FAVORITES);
    s.setItem(FAVORITES_KEY, '["x", 3, "", "x", null]');
    expect(loadFavorites(s)).toEqual(['x']);
    s.setItem(FAVORITES_KEY, 'not json');
    expect(loadFavorites(s)).toEqual(DEFAULT_FAVORITES);
    const blocked = { getItem: () => { throw new Error('denied'); }, setItem: () => { throw new Error('denied'); } } as unknown as Storage;
    expect(loadFavorites(blocked)).toEqual(DEFAULT_FAVORITES);
    expect(() => saveFavorites(['inbox'], blocked)).not.toThrow();
  });

  it('names folders by well-known name or id and resolves them in the user order', () => {
    const folders = [f('Inbox', 'inbox', '5'), f('Drafts', 'drafts', '6'), f('Projects', null, '9')];
    expect(favoriteRef(folders[0])).toBe('inbox');
    expect(favoriteRef(folders[2])).toBe('9');
    expect(favoriteFolders(['9', 'missing', 'inbox'], folders).map((x) => x.id)).toEqual(['9', '5']);
  });
});

describe('moveFavorite', () => {
  it('swaps with the neighbour and stops at the ends', () => {
    expect(moveFavorite(['a', 'b', 'c'], 'b', 'up')).toEqual(['b', 'a', 'c']);
    expect(moveFavorite(['a', 'b', 'c'], 'b', 'down')).toEqual(['a', 'c', 'b']);
    expect(moveFavorite(['a', 'b'], 'a', 'up')).toEqual(['a', 'b']);
    expect(moveFavorite(['a', 'b'], 'z', 'down')).toEqual(['a', 'b']);
  });
});
