import { describe, expect, it } from 'vitest';
import type { MessageSummary } from '../../api/types';
import { runQuickStep, stepComplete, stepForHotkey, type QuickStepHost } from './quickSteps';
import type { QuickStep } from './types';

const m = { id: '7', flag: { flagStatus: 'notFlagged' } } as unknown as MessageSummary;

function host() {
  const calls: string[] = [];
  const h: QuickStepHost = {
    update: (ids, p) => calls.push(`update ${ids.join()} ${JSON.stringify(p).slice(0, 80)}`),
    move: (ids, f) => calls.push(`move ${ids.join()} ${f}`),
    copy: (ids, f) => calls.push(`copy ${ids.join()} ${f}`),
    remove: (ids) => calls.push(`remove ${ids.join()}`),
    categorize: (ids, n) => calls.push(`cat ${ids.join()} ${n}`),
    answer: (x, k) => calls.push(`answer ${x.id} ${k}`),
  };
  return { calls, h };
}

describe('quick steps', () => {
  it('runs the actions in order and the move last', () => {
    const { calls, h } = host();
    const s: QuickStep = { id: 'a', name: 'Done', actions: [{ type: 'moveTo', extraInfo: { folderId: '5' } }, { type: 'markRead' }, { type: 'category', extraInfo: { categoryId: 'Red' } }] };
    runQuickStep(s, [m], h);
    expect(calls).toEqual(['update 7 {"isRead":true}', 'cat 7 Red', 'move 7 5']);
  });
  it('flags with the start and due date of today', () => {
    const { calls, h } = host();
    runQuickStep({ id: 'a', name: 'F', actions: [{ type: 'flag' }] }, [m], h, new Date(2026, 11, 19, 15));
    expect(calls[0]).toContain('"flagStatus":"flagged"');
    expect(calls[0]).toContain('startDateTime');
  });
  it('answers once, on the first message', () => {
    const { calls, h } = host();
    runQuickStep({ id: 'a', name: 'R', actions: [{ type: 'reply' }, { type: 'forward' }] }, [m, { ...m, id: '8' }], h);
    expect(calls).toEqual(['answer 7 reply']);
  });
  it('needs a name, an action and its values', () => {
    expect(stepComplete({ id: 'a', name: ' ', actions: [{ type: 'markRead' }] })).toBe(false);
    expect(stepComplete({ id: 'a', name: 'x', actions: [{ type: 'moveTo' }] })).toBe(false);
    expect(stepComplete({ id: 'a', name: 'x', actions: [{ type: 'moveTo', extraInfo: { folderId: '1' } }] })).toBe(true);
  });
  it('finds the step of a shortcut', () => {
    const steps: QuickStep[] = [{ id: 'a', name: 'a', hotkey: 2, actions: [] }];
    expect(stepForHotkey(steps, 2)?.id).toBe('a');
    expect(stepForHotkey(steps, 3)).toBeUndefined();
  });
});
