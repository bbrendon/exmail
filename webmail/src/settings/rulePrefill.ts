// "Create rule" of a message opens the Rules page's editor with the sender and subject filled in (365: Rules > Create
// rule). A one-shot hand-over from the mail view to the page, which reads it when it opens.

import type { RulePredicates } from './api';

let pending: { name: string; conditions: RulePredicates } | undefined;

export function prefillRule(p: { name: string; conditions: RulePredicates }): void {
  pending = p;
}

/** The prefill waiting for the page, once. */
export function takeRulePrefill(): { name: string; conditions: RulePredicates } | undefined {
  const p = pending;
  pending = undefined;
  return p;
}
