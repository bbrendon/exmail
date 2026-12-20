// The settings API (crates/ex-webmail/src/settings.rs, rules.rs): Graph's mailboxSettings and messageRules, and the
// client's own pages under /me/settings/. Every value is stored where Exchange keeps it (OWA, EWS and Outlook see it).

import type { ApiClient } from '../api/client';
import type { EmailAddress } from '../api/types';

export interface DateTimeTimeZone {
  dateTime: string;
  timeZone: string;
}

export type OofStatus = 'disabled' | 'alwaysEnabled' | 'scheduled';
export type ExternalAudience = 'none' | 'contactsOnly' | 'all';

export interface AutomaticRepliesSetting {
  status: OofStatus;
  externalAudience: ExternalAudience;
  internalReplyMessage: string;
  externalReplyMessage: string;
  scheduledStartDateTime: DateTimeTimeZone;
  scheduledEndDateTime: DateTimeTimeZone;
}

export type DayName = 'sunday' | 'monday' | 'tuesday' | 'wednesday' | 'thursday' | 'friday' | 'saturday';
export const DAY_NAMES: DayName[] = ['sunday', 'monday', 'tuesday', 'wednesday', 'thursday', 'friday', 'saturday'];

export interface WorkingHours {
  daysOfWeek: DayName[];
  /** `HH:MM:SS.fffffff` */
  startTime: string;
  endTime: string;
  timeZone: { name: string };
}

export interface MailboxSettings {
  automaticRepliesSetting: AutomaticRepliesSetting;
  /** Windows time zone name. */
  timeZone: string;
  language: { locale: string; displayName: string };
  dateFormat: string;
  timeFormat: string;
  workingHours: WorkingHours;
}

export type MailboxSettingsPatch = Partial<Omit<MailboxSettings, 'automaticRepliesSetting' | 'language'>> & {
  automaticRepliesSetting?: Partial<AutomaticRepliesSetting>;
  language?: { locale: string };
};

export interface TimeZoneInfo {
  alias: string;
  displayName: string;
}

export interface LanguageInfo {
  locale: string;
  displayName: string;
}

export interface RegionalFormats {
  locale: string;
  defaultDateFormat: string;
  defaultTimeFormat: string;
  dateFormats: string[];
  timeFormats: string[];
}

export interface SignatureSettings {
  html: string;
  autoAddOnNew: boolean;
  autoAddOnReply: boolean;
}

/** `DefaultFontSize` is an HTML font size (1..7), as OWA's options page stores it. */
export interface ComposeSettings {
  fontName: string;
  fontSize: number;
  fontColor: string;
  /** Exchange's `FontFlags`: Bold 1, Italic 2, Underline 4. */
  fontFlags: number;
  /** `MailFormat`: the format of a new message (`DefaultFormat`). */
  format: 'html' | 'plainText';
}

export interface MessageHandlingSettings {
  markAsRead: 'delayed' | 'onSelectionChange' | 'never';
  markAsReadDelaySeconds: number;
  /** What to do when the sender asked for a read receipt (Exchange: ReadReceiptResponse). */
  readReceipts: 'ask' | 'always' | 'never';
  /** What shows after a message is moved or deleted (Exchange: `AfterMoveOrDeleteBehavior`). */
  afterMoveOrDelete: 'previous' | 'next' | 'returnToView';
}

export interface JunkEmailSettings {
  enabled: boolean;
  contactsTrusted: boolean;
  trustedListsOnly: boolean;
  trustedSendersAndDomains: string[];
  blockedSendersAndDomains: string[];
  /** OWA's `blockexternalcontent`: pictures from the web are not downloaded (default on). */
  blockExternalContent: boolean;
}

export interface LayoutSettings {
  readingPanePosition: 'right' | 'bottom' | 'off';
  /** Focused Inbox: sort the Inbox into Focused and Other (per mailbox, Exchange's `Inference.FocusedInbox`). */
  focusedInbox: boolean;
}

export interface CalendarSettings {
  firstDayOfWeek: DayName;
  timeScale: 15 | 30;
  showWeekNumbers?: boolean;
  remindersEnabled?: boolean;
  reminderSoundEnabled?: boolean;
  /** The reminder of a new event (minutes before). */
  defaultReminderMinutes?: number;
  /** The length of a new event (minutes). */
  defaultMeetingDuration?: number;
}

export interface AccessibilitySettings {
  keyboardShortcuts: 'outlook' | 'off' | 'hotmail' | 'yahoo' | 'gmail';
  /** "Ask senders to write accessible content" (Exchange: `PreferAccessibleContent`). */
  preferAccessibleContent: boolean;
}

export interface Recipient {
  emailAddress: EmailAddress;
}

/** Graph's messageRulePredicates (the members exmail reads and writes). */
export interface RulePredicates {
  bodyContains?: string[];
  bodyOrSubjectContains?: string[];
  headerContains?: string[];
  recipientContains?: string[];
  senderContains?: string[];
  subjectContains?: string[];
  categories?: string[];
  fromAddresses?: Recipient[];
  sentToAddresses?: Recipient[];
  hasAttachments?: boolean;
  sentToMe?: boolean;
  sentCcMe?: boolean;
  sentOnlyToMe?: boolean;
  sentToOrCcMe?: boolean;
  notSentToMe?: boolean;
  importance?: 'low' | 'normal' | 'high';
  [other: string]: unknown;
}

export interface RuleActions {
  moveToFolder?: string;
  copyToFolder?: string;
  delete?: boolean;
  permanentDelete?: boolean;
  markAsRead?: boolean;
  markImportance?: 'low' | 'normal' | 'high';
  forwardTo?: Recipient[];
  redirectTo?: Recipient[];
  forwardAsAttachmentTo?: Recipient[];
  assignCategories?: string[];
  stopProcessingRules?: boolean;
  [other: string]: unknown;
}

export interface MessageRule {
  id: string;
  displayName: string;
  sequence: number;
  isEnabled: boolean;
  hasError: boolean;
  /** A rule this client cannot edit (made in Outlook with conditions it does not know): on/off and delete only. */
  isReadOnly: boolean;
  conditions: RulePredicates;
  exceptions: RulePredicates;
  actions: RuleActions;
}

export type RuleInput = Pick<MessageRule, 'displayName' | 'conditions' | 'exceptions' | 'actions'> & { isEnabled?: boolean };

export interface AccountInfo {
  displayName: string;
  mail: string;
  recipientTypeDetails: string;
  aliases: string[];
}

export interface StorageFolder {
  id: string;
  displayName: string;
  parentFolderId: string | null;
  wellKnownName: string | null;
  totalItemCount: number;
  sizeInBytes: number;
}

/** `Get-MailboxStatistics`, the quotas (bytes; null is unlimited) and the folder sizes. */
export interface StorageInfo {
  sizeInBytes: number;
  itemCount: number;
  recoverableItemsSizeInBytes: number;
  recoverableItemCount: number;
  issueWarningQuota: number | null;
  prohibitSendQuota: number | null;
  prohibitSendReceiveQuota: number | null;
  status: string;
  folders: StorageFolder[];
}

export interface SharedMailbox {
  displayName: string;
  mail: string;
  recipientTypeDetails: string;
  fullAccess: boolean;
  sendAs: boolean;
  sendOnBehalf: boolean;
}

export interface DistributionGroup {
  id: string;
  displayName: string;
  mail: string | null;
  isOwner: boolean;
  isMember: boolean;
  memberJoinRestriction: string;
  memberDepartRestriction: string;
  canLeave: boolean;
}

export interface ForwardingSettings {
  enabled: boolean;
  address: string | null;
  keepCopy: boolean;
}

export interface NotificationSettings {
  sound: boolean;
  desktop: boolean;
}

export interface MessageListSettings {
  conversationSortOrder: 'newestOnTop' | 'newestOnBottom';
  showConversationAsTree: boolean;
  showDeletedItems: boolean;
}

export interface RetentionTag {
  id: string;
  name: string;
  description: string;
  /** Exchange's `ElcFolderType`: `All` is the default policy, `Personal` a tag the user may apply, else a folder's policy. */
  type: string;
  isArchive: boolean;
  retentionDays: number;
  action: string;
}

export type SettingsPage = 'signature' | 'compose' | 'messageHandling' | 'junkEmail' | 'layout' | 'calendar' | 'accessibility' | 'forwarding' | 'notifications' | 'messageList';

export interface PageTypes {
  signature: SignatureSettings;
  compose: ComposeSettings;
  messageHandling: MessageHandlingSettings;
  junkEmail: JunkEmailSettings;
  layout: LayoutSettings;
  calendar: CalendarSettings;
  accessibility: AccessibilitySettings;
  forwarding: ForwardingSettings;
  notifications: NotificationSettings;
  messageList: MessageListSettings;
}

export interface MailService {
  name: 'POP' | 'IMAP' | 'SMTP';
  server: string;
  port: number;
  encryption: string;
}

const RULES = '/me/mailFolders/inbox/messageRules';

function blobQuery(removeOutlookRuleBlob: boolean): string {
  return removeOutlookRuleBlob ? '?removeOutlookRuleBlob=true' : '';
}

export class SettingsApi {
  constructor(private readonly client: ApiClient) {}

  /** Times of the schedule come back in the browser's zone. */
  private zoneHeader(): Record<string, string> {
    const zone = Intl.DateTimeFormat().resolvedOptions().timeZone;
    return zone ? { Prefer: `outlook.timezone="${zone}"` } : {};
  }

  mailboxSettings(): Promise<MailboxSettings> {
    return this.client.request<MailboxSettings>('/me/mailboxSettings', { headers: this.zoneHeader() });
  }

  updateMailboxSettings(patch: MailboxSettingsPatch): Promise<MailboxSettings> {
    return this.client.request<MailboxSettings>('/me/mailboxSettings', { method: 'PATCH', body: patch, headers: this.zoneHeader() });
  }

  async timeZones(): Promise<TimeZoneInfo[]> {
    return (await this.client.request<{ value: TimeZoneInfo[] }>('/me/outlook/supportedTimeZones')).value;
  }

  async languages(): Promise<LanguageInfo[]> {
    return (await this.client.request<{ value: LanguageInfo[] }>('/me/outlook/supportedLanguages')).value;
  }

  regionalFormats(locale: string): Promise<RegionalFormats> {
    return this.client.request<RegionalFormats>(`/me/settings/regionalFormats?locale=${encodeURIComponent(locale)}`);
  }

  page<P extends SettingsPage>(page: P): Promise<PageTypes[P]> {
    return this.client.request<PageTypes[P]>(`/me/settings/${page}`);
  }

  updatePage<P extends SettingsPage>(page: P, patch: Partial<PageTypes[P]>): Promise<PageTypes[P]> {
    return this.client.request<PageTypes[P]>(`/me/settings/${page}`, { method: 'PATCH', body: patch });
  }

  /** The tags of the mailbox's retention policy (Exchange's GetUserRetentionPolicyTags), read-only. */
  async retentionPolicies(): Promise<RetentionTag[]> {
    return (await this.client.request<{ value: RetentionTag[] }>('/me/settings/retentionPolicies')).value;
  }

  /** POP, IMAP and SMTP as a mail app is set up (Sync email). */
  async syncEmail(): Promise<MailService[]> {
    return (await this.client.request<{ value: MailService[] }>('/me/settings/syncEmail')).value;
  }

  accountInfo(): Promise<AccountInfo> {
    return this.client.request<AccountInfo>('/me/settings/account');
  }

  storage(): Promise<StorageInfo> {
    return this.client.request<StorageInfo>('/me/settings/storage');
  }

  async sharedWithMe(): Promise<SharedMailbox[]> {
    return (await this.client.request<{ value: SharedMailbox[] }>('/me/settings/sharedWithMe')).value;
  }

  async distributionGroups(): Promise<DistributionGroup[]> {
    return (await this.client.request<{ value: DistributionGroup[] }>('/me/settings/distributionGroups')).value;
  }

  async joinGroup(id: string, join: boolean): Promise<DistributionGroup[]> {
    return (await this.client.request<{ value: DistributionGroup[] }>(`/me/settings/distributionGroups/${encodeURIComponent(id)}/${join ? 'join' : 'leave'}`, { method: 'POST' })).value;
  }

  /** Empties Deleted Items or Junk Email (`POST .../empty`). */
  emptyFolder(id: string): Promise<void> {
    return this.client.request<void>(`/me/mailFolders/${encodeURIComponent(id)}/empty`, { method: 'POST' });
  }

  async rules(): Promise<MessageRule[]> {
    return (await this.client.request<{ value: MessageRule[] }>(RULES)).value;
  }

  createRule(rule: RuleInput, removeOutlookRuleBlob = false): Promise<MessageRule> {
    return this.client.request<MessageRule>(RULES + blobQuery(removeOutlookRuleBlob), { method: 'POST', body: rule });
  }

  updateRule(id: string, patch: Partial<RuleInput>, removeOutlookRuleBlob = false): Promise<MessageRule> {
    return this.client.request<MessageRule>(`${RULES}/${encodeURIComponent(id)}${blobQuery(removeOutlookRuleBlob)}`, { method: 'PATCH', body: patch });
  }

  deleteRule(id: string, removeOutlookRuleBlob = false): Promise<void> {
    return this.client.request<void>(`${RULES}/${encodeURIComponent(id)}${blobQuery(removeOutlookRuleBlob)}`, { method: 'DELETE' });
  }
}
