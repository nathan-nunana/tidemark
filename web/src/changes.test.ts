import { describe, expect, it } from 'vitest';
import { groupChangeSets, isLate, isOutsideCi } from './changes.ts';
import { change } from './test-changes.ts';

describe('groupChangeSets', () => {
  it('groups events by change set, oldest event first', () => {
    const sets = groupChangeSets([
      change({ id: 'b', change_set_id: 's', occurred_at: '2026-12-30T02:04:00Z' }),
      change({ id: 'a', change_set_id: 's', occurred_at: '2026-12-30T02:02:00Z' }),
    ]);
    expect(sets).toHaveLength(1);
    expect(sets[0]?.events.map((e) => e.id)).toEqual(['a', 'b']);
    expect(sets[0]?.title).toBe('change a');
  });

  it('orders sets newest first by their first event', () => {
    const sets = groupChangeSets([
      change({ id: 'old', occurred_at: '2026-12-30T02:02:00Z' }),
      change({ id: 'new', occurred_at: '2026-12-30T02:11:00Z' }),
      change({ id: 'old-late', change_set_id: 'old', occurred_at: '2026-12-30T02:20:00Z' }),
    ]);
    expect(sets.map((s) => s.id)).toEqual(['new', 'old']);
  });

  it('lists each source in a set once', () => {
    const sets = groupChangeSets([
      change({ id: 'a', change_set_id: 's', source: 'gitlab' }),
      change({ id: 'b', change_set_id: 's', source: 'gitlab' }),
      change({ id: 'c', change_set_id: 's', source: 'argocd' }),
    ]);
    expect(sets[0]?.sources).toEqual(['gitlab', 'argocd']);
  });
});

describe('isOutsideCi', () => {
  it('marks outside CI only for named people without a revision', () => {
    expect(isOutsideCi([change({ id: 'a' })])).toBe(true);
    expect(isOutsideCi([change({ id: 'a', revision: '9f2c4e1' })])).toBe(false);
    expect(isOutsideCi([change({ id: 'a', actor: 'unknown' })])).toBe(false);
    expect(
      isOutsideCi([
        change({ id: 'a', actor: 'system:serviceaccount:kube-system:horizontal-pod-autoscaler' }),
      ]),
    ).toBe(false);
  });
});

describe('isLate', () => {
  it('flags events received two minutes or more after they happened', () => {
    expect(isLate(change({ id: 'a', observed_at: '2026-12-30T02:01:59Z' }))).toBe(false);
    expect(isLate(change({ id: 'a', observed_at: '2026-12-30T02:02:00Z' }))).toBe(true);
  });
});
