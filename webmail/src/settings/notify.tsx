// Settings > General > Notifications, applied: a desktop notification and a sound for new mail in the Inbox while this
// page is open. Exchange keeps the choices in `NewItemNotification` (Sound, EMailToast; crates/ex-webmail/src/account.rs);
// the browser needs its own permission for the notification (asked on the Notifications page, never on load).

import { useContext, useEffect, useRef } from 'react';
import { useApi } from '../api/context';
import { LiveContext } from '../api/live';
import type { MessageSummary } from '../api/types';
import { SettingsApi, type NotificationSettings } from './api';

const listeners = new Set<() => void>();

/** After the Notifications page saved: the notifier reads the choices again. */
export function invalidateNotifications(): void {
  listeners.forEach((l) => l());
}

/** The unread messages that arrived after `since`, oldest first. */
export function freshMessages(list: readonly MessageSummary[], since: number): MessageSummary[] {
  return list
    .filter((m) => !m.isRead && !m.isDraft && Date.parse(m.receivedDateTime) > since)
    .sort((a, b) => Date.parse(a.receivedDateTime) - Date.parse(b.receivedDateTime));
}

/** The title and text of one message's notification. */
export function notificationText(m: MessageSummary): { title: string; body: string } {
  const from = m.from?.emailAddress;
  return { title: from?.name || from?.address || 'New message', body: m.subject || '(No subject)' };
}

let audio: AudioContext | undefined;

/** A short two-tone chime (no audio file is shipped); a browser that blocks sound before a click stays silent. */
export function playChime(): void {
  try {
    audio ??= new AudioContext();
    void audio.resume();
    const t = audio.currentTime;
    [660, 880].forEach((hz, i) => {
      const o = audio!.createOscillator();
      const g = audio!.createGain();
      o.frequency.value = hz;
      g.gain.setValueAtTime(0.0001, t + i * 0.14);
      g.gain.exponentialRampToValueAtTime(0.15, t + i * 0.14 + 0.02);
      g.gain.exponentialRampToValueAtTime(0.0001, t + i * 0.14 + 0.2);
      o.connect(g).connect(audio!.destination);
      o.start(t + i * 0.14);
      o.stop(t + i * 0.14 + 0.22);
    });
  } catch {
    // No audio: the notification alone.
  }
}

export function NewMailNotifier() {
  const client = useApi();
  const live = useContext(LiveContext);
  const prefs = useRef<NotificationSettings>({ sound: false, desktop: false });
  const since = useRef(Date.now());
  const inbox = useRef<string>();
  useEffect(() => {
    const api = new SettingsApi(client);
    const load = () => void api.page('notifications').then((p) => (prefs.current = p), () => undefined);
    load();
    listeners.add(load);
    let busy = false;
    const off = live?.subscribe((e) => {
      if (e.type !== 'change' || busy || (!prefs.current.sound && !prefs.current.desktop)) return;
      busy = true;
      void (async () => {
        try {
          inbox.current ??= (await client.request<{ id: string }>('/me/mailFolders/inbox')).id;
          if (!e.folderIds.includes(inbox.current)) return;
          const page = await client.request<{ value: MessageSummary[] }>('/me/mailFolders/inbox/messages?$top=10&$orderby=receivedDateTime desc');
          const fresh = freshMessages(page.value, since.current);
          if (!fresh.length) return;
          since.current = Math.max(since.current, ...fresh.map((m) => Date.parse(m.receivedDateTime)));
          if (prefs.current.desktop && typeof Notification !== 'undefined' && Notification.permission === 'granted') {
            for (const m of fresh.slice(-3)) {
              const { title, body } = notificationText(m);
              new Notification(title, { body, tag: m.id });
            }
          }
          if (prefs.current.sound) playChime();
        } catch {
          // A failed look is not worth a message; the next change tries again.
        } finally {
          busy = false;
        }
      })();
    });
    return () => {
      listeners.delete(load);
      off?.();
    };
  }, [client, live]);
  return null;
}
