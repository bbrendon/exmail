// Calls of mail search and folder organizing (crates/ex-webmail/src/search.rs, folders.rs) on top of the API client.

import type { ApiClient } from '../../api/client';
import type { Collection, MailFolder, MessageSummary } from '../../api/types';
import { preferZone } from '../compose/api';

const enc = encodeURIComponent;

export class MailApi {
  constructor(private readonly api: ApiClient) {}

  /** One page of search results, newest first: every folder, or `folder` only. */
  search(query: string, folder: string | undefined, top = 50, subfolders = false): Promise<Collection<MessageSummary>> {
    const q = enc(`"${query}"`);
    const path = folder ? `/me/mailFolders/${enc(folder)}/messages` : '/me/messages';
    // Received dates are days in the user's time zone.
    return this.api.request<Collection<MessageSummary>>(`${path}?$search=${q}&$top=${top}${folder && subfolders ? '&scope=subfolders' : ''}`, { headers: preferZone() });
  }

  /** A new folder below `parent` (none: at the top of the mailbox). */
  createFolder(displayName: string, parent?: string): Promise<MailFolder> {
    const path = parent ? `/me/mailFolders/${enc(parent)}/childFolders` : '/me/mailFolders';
    return this.api.request<MailFolder>(path, { method: 'POST', body: { displayName } });
  }

  renameFolder(id: string, displayName: string): Promise<MailFolder> {
    return this.api.request<MailFolder>(`/me/mailFolders/${enc(id)}`, { method: 'PATCH', body: { displayName } });
  }

  /** Outlook's Delete folder: into Deleted Items, or for good from there. */
  deleteFolder(id: string): Promise<void> {
    return this.api.request<void>(`/me/mailFolders/${enc(id)}`, { method: 'DELETE' });
  }

  moveFolder(id: string, destinationId: string): Promise<MailFolder> {
    return this.api.request<MailFolder>(`/me/mailFolders/${enc(id)}/move`, { method: 'POST', body: { destinationId } });
  }

  markAllRead(id: string): Promise<void> {
    return this.api.request<void>(`/me/mailFolders/${enc(id)}/markAllAsRead`, { method: 'POST' });
  }

  /** Deleted Items and Junk Email: their items for good; another folder: its items to Deleted Items. */
  emptyFolder(id: string): Promise<void> {
    return this.api.request<void>(`/me/mailFolders/${enc(id)}/empty`, { method: 'POST' });
  }
}

// "Sharing and permissions" of a mail folder (crates/ex-webmail/src/sharing.rs, `/me/mailFolders/{id}/permissions`).
export type PermissionLevel = 'owner' | 'publishingEditor' | 'editor' | 'publishingAuthor' | 'author' | 'nonEditingAuthor' | 'reviewer' | 'contributor' | 'none' | 'custom';

export interface FolderRights {
  folderOwner: boolean;
  folderContact: boolean;
  folderVisible: boolean;
  createItems: boolean;
  createSubfolders: boolean;
  read: 'none' | 'fullDetails';
  edit: 'none' | 'own' | 'all';
  delete: 'none' | 'own' | 'all';
}

export interface FolderPermission {
  /** An address, `group:{id}`, `default` or `anonymous`. */
  id: string;
  kind: 'user' | 'group' | 'default' | 'anonymous';
  isRemovable: boolean;
  role: PermissionLevel;
  rights: FolderRights;
  emailAddress: { name: string; address: string | null };
}

export interface FolderPermissionBody {
  role: PermissionLevel;
  rights?: Partial<FolderRights>;
}

export class FolderPermissionsApi {
  constructor(private readonly api: ApiClient) {}

  list(folder: string): Promise<{ value: FolderPermission[]; allowedRoles: PermissionLevel[] }> {
    return this.api.request(`/me/mailFolders/${enc(folder)}/permissions`);
  }

  add(folder: string, address: string, body: FolderPermissionBody): Promise<FolderPermission> {
    return this.api.request(`/me/mailFolders/${enc(folder)}/permissions`, { method: 'POST', body: { emailAddress: { address }, ...body } });
  }

  change(folder: string, id: string, body: FolderPermissionBody): Promise<FolderPermission> {
    return this.api.request(`/me/mailFolders/${enc(folder)}/permissions/${enc(id)}`, { method: 'PATCH', body });
  }

  remove(folder: string, id: string): Promise<void> {
    return this.api.request<void>(`/me/mailFolders/${enc(folder)}/permissions/${enc(id)}`, { method: 'DELETE' });
  }
}
