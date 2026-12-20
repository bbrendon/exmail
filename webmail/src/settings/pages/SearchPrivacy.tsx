// Settings > General > Search and Privacy and data. 365's two pages (live captures settings-general-search and
// settings-general-privacy-and-data) hold the search scope, the search results display, the search history and the
// Microsoft cloud privacy controls. exmail keeps the search history in this browser (search/history.ts), so what is built
// here is the scope, the history switch and Delete history / Export; the cloud parts (suggested people data, privacy
// settings, Microsoft's notice) have nothing to show on Exchange SE.

import { Button, Checkbox, Dialog, DialogActions, DialogBody, DialogContent, DialogSurface, DialogTitle, Radio, RadioGroup } from '@fluentui/react-components';
import { useState } from 'react';
import { HISTORY_KEY, loadHistory } from '../../mail/search/history';
import { saveLocalPrefs, useLocalPrefs, type LocalPrefs } from '../local';
import { Hint, Page, SectionHeading, usePageState } from '../parts';

export function SearchSettingsPage({ onGo }: { onGo: (page: string) => void }) {
  const local = useLocalPrefs();
  const state = usePageState<Pick<LocalPrefs, 'searchScope' | 'recentSearches'>>(
    async () => ({ searchScope: local.searchScope, recentSearches: local.recentSearches }),
    async (v) => {
      saveLocalPrefs(v);
      return v;
    },
  );
  return (
    <Page title="Search" state={state} auto>
      {state.value && (
        <>
          <SectionHeading id="search-scope">Search scope</SectionHeading>
          <RadioGroup aria-labelledby="search-scope" value={state.value.searchScope} onChange={(_, d) => state.set({ searchScope: d.value as LocalPrefs['searchScope'] })}>
            <Radio value="all" label="All folders" />
            <Radio value="folder" label="Current folder" />
            <Radio value="subfolders" label="Subfolders" />
          </RadioGroup>
          <SectionHeading id="search-results">Search results</SectionHeading>
          <Hint>Results appear in the message list, laid out as set in Message List.</Hint>
          <SectionHeading id="search-history">Search history and suggestions</SectionHeading>
          <Checkbox label="Show my recent searches in the search box" checked={state.value.recentSearches} onChange={(_, d) => state.set({ recentSearches: !!d.checked })} />
          <Button appearance="transparent" style={{ display: 'block', height: 20, minHeight: 20, padding: 0, fontWeight: 400, marginTop: 8 }} onClick={() => onGo('general/privacyAndData')}>
            Privacy and data settings
          </Button>
        </>
      )}
    </Page>
  );
}

/** The recent searches as a text file, one per line (365's Export). */
function exportHistory(): void {
  const blob = new Blob([loadHistory().join('\r\n') + '\r\n'], { type: 'text/plain' });
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = 'search-history.txt';
  a.click();
  URL.revokeObjectURL(url);
}

export function PrivacyDataPage() {
  const [confirm, setConfirm] = useState(false);
  const [done, setDone] = useState(false);
  return (
    <Page title="Privacy and data" noFooter>
      <SectionHeading id="privacy-history">Search history</SectionHeading>
      <Hint>Your recent searches are kept in this browser. You can delete or export them at any time.</Hint>
      <div style={{ display: 'flex', gap: 8 }}>
        <Button appearance="primary" onClick={() => setConfirm(true)}>
          Delete history
        </Button>
        <Button onClick={exportHistory}>Export</Button>
      </div>
      {done && <Hint>Your search history was deleted.</Hint>}
      <Dialog open={confirm} onOpenChange={(_, d) => !d.open && setConfirm(false)}>
        <DialogSurface>
          <DialogBody>
            <DialogTitle>Delete search history?</DialogTitle>
            <DialogContent>If you continue, your search history will be permanently deleted.</DialogContent>
            <DialogActions>
              <Button
                appearance="primary"
                onClick={() => {
                  try {
                    localStorage.removeItem(HISTORY_KEY);
                  } catch {
                    // Storage blocked: there is nothing stored to delete.
                  }
                  setConfirm(false);
                  setDone(true);
                }}
              >
                Delete
              </Button>
              <Button onClick={() => setConfirm(false)}>Cancel</Button>
            </DialogActions>
          </DialogBody>
        </DialogSurface>
      </Dialog>
    </Page>
  );
}
