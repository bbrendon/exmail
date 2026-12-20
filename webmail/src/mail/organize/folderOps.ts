// Pure helpers of the folder menu (FolderPane): which commands a folder offers and Outlook's texts for them.

import type { MailFolder } from '../../api/types';

/** A folder the user made: it can be renamed, moved and deleted (the server refuses the well-known ones). */
export function isUserFolder(f: Pick<MailFolder, 'wellKnownName'>): boolean {
  return !f.wellKnownName;
}

/** Folders whose menu offers "Empty folder" (Outlook: Deleted Items and Junk Email). */
export function canEmpty(f: Pick<MailFolder, 'wellKnownName'>): boolean {
  return f.wellKnownName === 'deleteditems' || f.wellKnownName === 'junkemail';
}

/** True when `f` is Deleted Items or inside it (`known`: the folders loaded so far). */
export function inDeletedItems(f: MailFolder, known: readonly MailFolder[]): boolean {
  const seen = new Set<string>();
  let cur: MailFolder | undefined = f;
  while (cur && !seen.has(cur.id)) {
    if (cur.wellKnownName === 'deleteditems') return true;
    seen.add(cur.id);
    const parent: string | null = cur.parentFolderId;
    cur = parent ? known.find((k) => k.id === parent) : undefined;
  }
  return false;
}

/** 365's question before deleting a folder (locale OTfoab permanently, IsdT7b into Deleted Items). */
export function deleteQuestion(f: MailFolder, known: readonly MailFolder[]): string {
  return inDeletedItems(f, known)
    ? `Are you sure you want to permanently delete the folder ${f.displayName} and all its contents?`
    : `Do you want to delete folder "${f.displayName}" and its contents?`; // 365 locale IsdT7b
}

/** Outlook's question before emptying a folder. */
export function emptyQuestion(f: MailFolder): string {
  // Another folder's items go to Deleted Items (POST /me/mailFolders/{id}/empty).
  if (!canEmpty(f)) return `Are you sure you want to move all the items from ${f.displayName} to Deleted Items?`;
  return f.childFolderCount > 0 && f.wellKnownName === 'deleteditems'
    ? `Are you sure you want to permanently delete all the items and subfolders from ${f.displayName}?`
    : `Are you sure you want to permanently delete all the items from ${f.displayName}?`;
}

/** The longest folder name (Outlook: "Folder names cannot have more than 256 characters."). */
export const MAX_FOLDER_NAME = 256;

/** A name typed for a folder: trimmed; null when empty (the edit is dropped). */
export function cleanFolderName(name: string): string | null {
  const n = name.trim().slice(0, MAX_FOLDER_NAME);
  return n ? n : null;
}

/** Message ids of a drop, from the drag data (bounded; anything else is ignored). */
export function parseDragIds(data: string): string[] {
  try {
    const v: unknown = JSON.parse(data);
    if (!Array.isArray(v)) return [];
    return v.filter((x): x is string => typeof x === 'string' && /^\d{1,19}$/.test(x)).slice(0, 1000);
  } catch {
    return [];
  }
}

/** Folders `f` can be moved into: user and well-known folders that are not `f`, below `f` or its current parent. */
export function moveTargets(f: MailFolder, all: readonly MailFolder[]): MailFolder[] {
  const below = new Set<string>([f.id]);
  for (let grew = true; grew; ) {
    grew = false;
    for (const k of all) if (k.parentFolderId && below.has(k.parentFolderId) && !below.has(k.id)) (below.add(k.id), (grew = true));
  }
  return all.filter((k) => !below.has(k.id) && k.id !== f.parentFolderId);
}
