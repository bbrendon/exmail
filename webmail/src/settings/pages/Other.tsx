// Settings > People (display order). The Calendar pages are in Calendar.tsx.

import { Radio, RadioGroup } from '@fluentui/react-components';
import { saveLocalPrefs, useLocalPrefs, type NameOrder } from '../local';
import { Page, SectionHeading, usePageState } from '../parts';

export function PeoplePage() {
  const local = useLocalPrefs();
  const state = usePageState<{ order: NameOrder }>(
    async () => ({ order: local.peopleOrder }),
    async (v) => {
      saveLocalPrefs({ peopleOrder: v.order });
      return v;
    },
  );
  return (
    <Page title="Display" state={state}>
      {state.value && (
        <>
          <SectionHeading id="name-order">Show names by</SectionHeading>
          <RadioGroup aria-labelledby="name-order" value={state.value.order} onChange={(_, d) => state.set({ order: d.value as NameOrder })}>
            <Radio value="firstLast" label="First name" />
            <Radio value="lastFirst" label="Last name" />
          </RadioGroup>
        </>
      )}
    </Page>
  );
}
