import { describe, expect, it } from 'vitest';
import {
  describeGap,
  formatClock,
  formatWhen,
  tickLabels,
  groupChangeSets,
  isLate,
  isOutsideCi,
  tagsOf,
} from './changes.ts';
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

  it('names a set by its merge, though a branch pipeline came first', () => {
    const [set] = groupChangeSets([
      change({
        id: 'branch',
        change_set_id: 's',
        source: 'gitlab',
        action: 'success',
        actor: 'alice',
        summary: 'Pipeline #9 on orders-db-primary succeeded',
        occurred_at: '2026-12-30T02:01:00Z',
      }),
      change({
        id: 'merge',
        change_set_id: 's',
        source: 'gitlab',
        action: 'merge',
        actor: 'bob',
        summary: 'Merged !1 into main: Point payments at orders-db-primary',
        occurred_at: '2026-12-30T02:02:00Z',
      }),
    ]);
    expect(set?.title).toBe('Merged !1 into main: Point payments at orders-db-primary');
    expect(set?.actor).toBe('bob');
    expect(set?.startedAt).toBe('2026-12-30T02:01:00Z');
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
    expect(isOutsideCi([change({ id: 'a', revisions: ['9f2c4e1'] })])).toBe(false);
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

describe('found late', () => {
  it('marks a change set found late when any of its events is', () => {
    const [late, onTime] = groupChangeSets([
      change({ id: 'a', found_late: true, occurred_at: '2026-12-30T02:05:00Z' }),
      change({ id: 'b', occurred_at: '2026-12-30T02:00:00Z' }),
    ]);
    expect(late?.foundLate).toBe(true);
    expect(onTime?.foundLate).toBe(false);
  });
});

describe('tagsOf', () => {
  it('says when nobody can tell who made a change', () => {
    const [set] = groupChangeSets([change({ id: 'a', actor: 'unknown' })]);
    if (set === undefined) throw new Error('one set');
    expect(tagsOf(set).map((t) => t.text)).toContain('Who is unknown');
    const [named] = groupChangeSets([change({ id: 'b' })]);
    if (named === undefined) throw new Error('one set');
    expect(tagsOf(named).map((t) => t.text)).not.toContain('Who is unknown');
  });
});

describe('describeGap', () => {
  const from = '2026-12-30T02:02:00Z';
  const to = '2026-12-30T02:09:00Z';

  it('names the cluster and both ends of a closed gap', () => {
    expect(describeGap({ cluster: 'kind', from, to })).toBe(
      `The agent for kind was offline from ${formatClock(from)} to ${formatClock(to)}.`,
    );
  });

  it('says an agent still offline has been since the gap began', () => {
    expect(describeGap({ cluster: 'kind', from })).toBe(
      `The agent for kind has been offline since ${formatClock(from)}.`,
    );
  });
});

describe('formatWhen', () => {
  const now = new Date(2027, 0, 1, 2, 0).getTime();

  it('gives only the time for today', () => {
    const today = new Date(2027, 0, 1, 1, 30).toISOString();
    expect(formatWhen(today, now)).toBe(formatClock(today));
  });

  it('adds the day for another day', () => {
    const before = new Date(2026, 11, 31, 14, 56).toISOString();
    const said = formatWhen(before, now);
    expect(said).not.toBe(formatClock(before));
    expect(said).toContain(formatClock(before));
    expect(said).toContain('31');
  });
});

describe('tickLabels', () => {
  const at = (iso: string) => new Date(iso).getTime();

  it('gives times alone when the window is within one day', () => {
    const ticks = [at('2026-12-30T02:00:00Z'), at('2026-12-30T02:30:00Z')];
    expect(tickLabels(ticks)).toEqual(ticks.map((t) => formatClock(new Date(t).toISOString())));
  });

  it('dates each tick when the window spans days', () => {
    const ticks = [at('2026-12-29T02:00:00Z'), at('2026-12-31T02:00:00Z')];
    expect(tickLabels(ticks)).toEqual(
      ticks.map((t) => formatWhen(new Date(t).toISOString(), at('2027-06-01T00:00:00Z'))),
    );
  });
});
