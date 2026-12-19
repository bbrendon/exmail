import { describe, expect, it } from 'vitest';
import { LEVELS, LEVEL_LABELS, entryName } from './FolderPermissions';
import type { FolderPermission } from './api';

describe('folder permission levels', () => {
  it('lists the levels in Outlook order with 365 labels', () => {
    expect(LEVELS.map((l) => LEVEL_LABELS[l])).toEqual(['Owner', 'Publishing editor', 'Editor', 'Publishing author', 'Author', 'Nonediting author', 'Reviewer', 'Contributor', 'None', 'Custom']);
  });
  it('names an entry', () => {
    const p = { id: 'default', emailAddress: { name: 'Default', address: null } } as FolderPermission;
    expect(entryName(p)).toBe('Default');
  });
});
