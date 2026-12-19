// The new / edit contact dialog: names, e-mail addresses (up to three), phones, work, the business and home
// addresses, the birthday and notes. Only changed fields are sent on edit; the server makes the display name
// from the names when it is left empty (EWS's autofill).

import {
  Button,
  Dialog,
  DialogActions,
  DialogBody,
  DialogContent,
  DialogSurface,
  DialogTitle,
  Field,
  Input,
  MessageBar,
  MessageBarBody,
  Textarea,
  makeStyles,
  tokens,
} from '@fluentui/react-components';
import { useState } from 'react';
import { looksLikeAddress, type Contact, type ContactInput, type PhysicalAddress } from './api';

const useStyles = makeStyles({
  surface: { width: 'min(640px, calc(100vw - 32px))', maxWidth: 'none' },
  content: { display: 'flex', flexDirection: 'column', gap: tokens.spacingVerticalM, maxHeight: 'calc(100vh - 220px)', overflowY: 'auto', paddingRight: '4px' },
  row: { display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(180px, 1fr))', gap: tokens.spacingHorizontalM },
  heading: { fontWeight: tokens.fontWeightSemibold, marginTop: tokens.spacingVerticalS },
});

interface Fields {
  givenName: string;
  surname: string;
  displayName: string;
  companyName: string;
  jobTitle: string;
  department: string;
  email1: string;
  email2: string;
  email3: string;
  mobilePhone: string;
  businessPhone: string;
  homePhone: string;
  business: PhysicalAddress;
  home: PhysicalAddress;
  birthday: string;
  personalNotes: string;
}

const EMPTY_ADDRESS: PhysicalAddress = { street: '', city: '', state: '', postalCode: '', countryOrRegion: '' };

function fieldsOf(c: Contact | null): Fields {
  return {
    givenName: c?.givenName ?? '',
    surname: c?.surname ?? '',
    displayName: c?.displayName ?? '',
    companyName: c?.companyName ?? '',
    jobTitle: c?.jobTitle ?? '',
    department: c?.department ?? '',
    email1: c?.emailAddresses[0]?.address ?? '',
    email2: c?.emailAddresses[1]?.address ?? '',
    email3: c?.emailAddresses[2]?.address ?? '',
    mobilePhone: c?.mobilePhone ?? '',
    businessPhone: c?.businessPhones[0] ?? '',
    homePhone: c?.homePhones[0] ?? '',
    business: { ...EMPTY_ADDRESS, ...(c?.businessAddress ?? {}) },
    home: { ...EMPTY_ADDRESS, ...(c?.homeAddress ?? {}) },
    birthday: c?.birthday ? c.birthday.slice(0, 10) : '',
    personalNotes: c?.personalNotes ?? '',
  };
}

/** The request body of the form: every field on create, the changed ones on edit. */
export function contactInput(f: Fields, before: Fields | null): ContactInput {
  const out: ContactInput = {};
  const changed = <K extends keyof Fields>(k: K) => !before || JSON.stringify(before[k]) !== JSON.stringify(f[k]);
  for (const k of ['givenName', 'surname', 'displayName', 'companyName', 'jobTitle', 'department', 'personalNotes'] as const) {
    if (changed(k)) out[k] = f[k].trim();
  }
  if (changed('email1') || changed('email2') || changed('email3')) {
    out.emailAddresses = [f.email1, f.email2, f.email3].map((a) => a.trim()).filter(Boolean).map((address) => ({ address }));
  }
  if (changed('mobilePhone')) out.mobilePhone = f.mobilePhone.trim();
  if (changed('businessPhone')) out.businessPhones = f.businessPhone.trim() ? [f.businessPhone.trim()] : [];
  if (changed('homePhone')) out.homePhones = f.homePhone.trim() ? [f.homePhone.trim()] : [];
  if (changed('business')) out.businessAddress = f.business;
  if (changed('home')) out.homeAddress = f.home;
  if (changed('birthday')) out.birthday = f.birthday ? `${f.birthday}T00:00:00Z` : null;
  return out;
}

export interface ContactFormProps {
  contact: Contact | null;
  onSave: (input: ContactInput) => Promise<void>;
  onClose: () => void;
}

export function ContactForm({ contact, onSave, onClose }: ContactFormProps) {
  const styles = useStyles();
  const [before] = useState(() => (contact ? fieldsOf(contact) : null));
  const [f, setF] = useState<Fields>(() => fieldsOf(contact));
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const set = (patch: Partial<Fields>) => setF((x) => ({ ...x, ...patch }));

  const text = (label: string, k: Exclude<keyof Fields, 'business' | 'home'>, type: 'text' | 'email' | 'tel' | 'date' = 'text') => (
    <Field label={label}>
      <Input type={type} value={f[k]} maxLength={255} onChange={(_, v) => set({ [k]: v.value } as Partial<Fields>)} />
    </Field>
  );
  const address = (which: 'business' | 'home') => (
    <div className={styles.row}>
      {(
        [
          ['street', 'Street'],
          ['city', 'City'],
          ['state', 'State/Province'],
          ['postalCode', 'ZIP/Postal code'],
          ['countryOrRegion', 'Country/Region'],
        ] as const
      ).map(([k, label]) => (
        <Field key={k} label={label}>
          <Input value={f[which][k]} maxLength={255} onChange={(_, v) => set({ [which]: { ...f[which], [k]: v.value } } as Partial<Fields>)} />
        </Field>
      ))}
    </div>
  );

  const save = async () => {
    const bad = [f.email1, f.email2, f.email3].map((a) => a.trim()).find((a) => a && !looksLikeAddress(a));
    if (bad) {
      setError(`"${bad}" is not a valid e-mail address.`);
      return;
    }
    if (!contact && ![f.givenName, f.surname, f.displayName, f.companyName, f.email1].some((x) => x.trim())) {
      setError('Enter a name or an e-mail address.');
      return;
    }
    setSaving(true);
    setError(null);
    try {
      await onSave(contactInput(f, before));
    } catch (e) {
      setError(e instanceof Error ? e.message : 'The contact could not be saved.');
      setSaving(false);
    }
  };

  return (
    <Dialog open modalType="modal" onOpenChange={(_, d) => !d.open && onClose()}>
      <DialogSurface className={styles.surface}>
        <DialogBody>
          <DialogTitle>{contact ? 'Edit contact' : 'New contact'}</DialogTitle>
          <DialogContent className={styles.content}>
            {error && (
              <MessageBar intent="error">
                <MessageBarBody>{error}</MessageBarBody>
              </MessageBar>
            )}
            <div className={styles.row}>
              {text('First name', 'givenName')}
              {text('Last name', 'surname')}
            </div>
            {contact && text('Display name', 'displayName')}
            <div className={styles.row}>
              {text('Email', 'email1', 'email')}
              {text('Email 2', 'email2', 'email')}
              {text('Email 3', 'email3', 'email')}
            </div>
            <div className={styles.row}>
              {text('Mobile phone', 'mobilePhone', 'tel')}
              {text('Work phone', 'businessPhone', 'tel')}
              {text('Home phone', 'homePhone', 'tel')}
            </div>
            <div className={styles.row}>
              {text('Company', 'companyName')}
              {text('Job title', 'jobTitle')}
              {text('Department', 'department')}
            </div>
            <span className={styles.heading}>Work address</span>
            {address('business')}
            <span className={styles.heading}>Home address</span>
            {address('home')}
            <div className={styles.row}>{text('Birthday', 'birthday', 'date')}</div>
            <Field label="Notes">
              <Textarea value={f.personalNotes} onChange={(_, v) => set({ personalNotes: v.value })} resize="vertical" />
            </Field>
          </DialogContent>
          <DialogActions>
            <Button appearance="primary" onClick={save} disabled={saving}>
              Save
            </Button>
            <Button onClick={onClose} disabled={saving}>
              Cancel
            </Button>
          </DialogActions>
        </DialogBody>
      </DialogSurface>
    </Dialog>
  );
}
