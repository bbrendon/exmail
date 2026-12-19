// Calls of Sweep, Quick steps, Conditional formatting and Customize actions (crates/ex-webmail/src/{sweep,viewconfig}.rs).

import type { ApiClient } from '../../api/client';
import type { CustomizeActionsDoc, FormatDoc, QuickStepsDoc, SweepRequest, SweepRule } from './types';

export const MAX_QUICK_STEPS = 30;
export const MAX_QUICK_ACTIONS = 4;
/** 365's quick steps document version (owa.AppBoot: a stored version above the client's is refused). */
export const QUICK_STEPS_VERSION = 1;

export class AutomationApi {
  constructor(private readonly api: ApiClient) {}

  async quickSteps(): Promise<QuickStepsDoc> {
    const d = await this.api.request<Partial<QuickStepsDoc>>('/me/settings/quickSteps');
    return { version: d.version ?? QUICK_STEPS_VERSION, quickSteps: d.quickSteps ?? [] };
  }

  saveQuickSteps(doc: QuickStepsDoc): Promise<QuickStepsDoc> {
    return this.api.request<QuickStepsDoc>('/me/settings/quickSteps', { method: 'PUT', body: doc });
  }

  async formatting(): Promise<FormatDoc> {
    const d = await this.api.request<Partial<FormatDoc>>('/me/settings/conditionalFormatting');
    return { rules: d.rules ?? [] };
  }

  saveFormatting(doc: FormatDoc): Promise<FormatDoc> {
    return this.api.request<FormatDoc>('/me/settings/conditionalFormatting', { method: 'PUT', body: doc });
  }

  async customizeActions(): Promise<CustomizeActionsDoc> {
    const d = await this.api.request<Partial<CustomizeActionsDoc>>('/me/settings/customizeActions');
    return { quickActions: d.quickActions ?? ['delete', 'flag', 'pin', 'read'] };
  }

  saveCustomizeActions(doc: CustomizeActionsDoc): Promise<CustomizeActionsDoc> {
    return this.api.request<CustomizeActionsDoc>('/me/settings/customizeActions', { method: 'PUT', body: doc });
  }

  sweep(req: SweepRequest): Promise<{ moved: number; rule: SweepRule | null }> {
    return this.api.request('/me/sweep', { method: 'POST', body: req });
  }

  async sweepRules(): Promise<SweepRule[]> {
    return (await this.api.request<{ value: SweepRule[] }>('/me/sweep/rules')).value;
  }

  deleteSweepRule(id: string): Promise<void> {
    return this.api.request<void>(`/me/sweep/rules/${encodeURIComponent(id)}`, { method: 'DELETE' });
  }

  runSweepRules(): Promise<{ moved: number }> {
    return this.api.request('/me/sweep/run', { method: 'POST' });
  }
}
