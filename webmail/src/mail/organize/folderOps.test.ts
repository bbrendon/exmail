import { describe, expect, it } from 'vitest';
import type { MailFolder } from '../../api/types';
import { canEmpty, cleanFolderName, deleteQuestion, emptyQuestion, inDeletedItems, isUserFolder, moveTargets, parseDragIds } from './folderOps';

const f = (id: string, parent: string | null, name: string, wk: string | null = null, kids = 0): MailFolder => ({
  id,
  displayName: name,
  parentFolderId: parent,
  childFolderCount: kids,
  unreadItemCount: 0,
  totalItemCount: 0,
  sizeInBytes: 0,
  isHidden: false,
  wellKnownName: wk,
});

const DELETED = f('2', '1', 'Deleted Items', 'deleteditems', 1);
const OLD = f('3', '2', 'Old');
const DEEP = f('4', '3', 'Deeper');
const PROJECTS = f('5', '1', 'Projects');
const KNOWN = [DELETED, OLD, DEEP, PROJECTS, f('6', '1', 'Junk Email', 'junkemail')];

describe('folder menu', () => {
  it('offers rename and delete for user folders only, empty for Deleted Items and Junk', () => {
    expect(isUserFolder(PROJECTS)).toBe(true);
    expect(isUserFolder(DELETED)).toBe(false);
    expect(canEmpty(DELETED)).toBe(true);
    expect(canEmpty(KNOWN[4])).toBe(true);
    expect(canEmpty(PROJECTS)).toBe(false);
  });

  it('knows what is inside Deleted Items', () => {
    expect(inDeletedItems(DEEP, KNOWN)).toBe(true);
    expect(inDeletedItems(PROJECTS, KNOWN)).toBe(false);
    // A loop in bad data ends.
    const a = f('a', 'b', 'A');
    const b = f('b', 'a', 'B');
    expect(inDeletedItems(a, [a, b])).toBe(false);
  });

  it("asks Outlook's questions", () => {
    expect(deleteQuestion(PROJECTS, KNOWN)).toBe('Do you want to delete folder "Projects" and its contents?');
    expect(deleteQuestion(OLD, KNOWN)).toBe('Are you sure you want to permanently delete the folder Old and all its contents?');
    expect(emptyQuestion(DELETED)).toBe('Are you sure you want to permanently delete all the items and subfolders from Deleted Items?');
    expect(emptyQuestion(KNOWN[4])).toBe('Are you sure you want to permanently delete all the items from Junk Email?');
  });

  it('cleans names and drag data', () => {
    expect(cleanFolderName('  x ')).toBe('x');
    expect(cleanFolderName('   ')).toBeNull();
    expect(cleanFolderName('n'.repeat(300))?.length).toBe(256);
    expect(parseDragIds('["1","22",3,"x","<b>"]')).toEqual(['1', '22']);
    expect(parseDragIds('nope')).toEqual([]);
    expect(parseDragIds('{"a":1}')).toEqual([]);
  });
});

describe('moveTargets', () => {
  const mk = (id: string, parentFolderId: string | null) => ({ ...PROJECTS, id, parentFolderId, displayName: id });
  it('leaves out the folder, its descendants and its current parent', () => {
    const all = [mk('a', '1'), mk('b', 'a'), mk('c', 'b'), mk('d', '1'), mk('e', 'd')];
    expect(moveTargets(all[0], all).map((x) => x.id)).toEqual(['d', 'e']);
    expect(moveTargets(all[4], all).map((x) => x.id)).toEqual(['a', 'b', 'c']);
  });
});
