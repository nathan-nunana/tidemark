import type { Change } from './changes.ts';

/** A change with test defaults; each one is its own change set unless told otherwise. */
export function change(overrides: Partial<Change> & Pick<Change, 'id'>): Change {
  return {
    occurred_at: '2026-12-30T02:00:00Z',
    observed_at: '2026-12-30T02:00:05Z',
    source: 'kubernetes',
    kind: 'deploy',
    action: 'update',
    actor: 'dev@example.com',
    summary: `change ${overrides.id}`,
    change_set_id: overrides.id,
    ...overrides,
  };
}
