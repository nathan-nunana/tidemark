import { describe, expect, it } from 'vitest';
import { formatClock } from './changes.ts';
import { clusterLines } from './sidebar.ts';

describe('clusterLines', () => {
  const heard = '2026-12-30T03:59:00Z';

  it('says connected, or names the latest gap', () => {
    const gap = { cluster: 'prod-us-1', from: '2026-12-30T03:34:00Z', to: '2026-12-30T03:46:00Z' };
    expect(
      clusterLines(
        [
          { name: 'prod-eu-1', offline: false, last_heard: heard },
          { name: 'prod-us-1', offline: false, last_heard: heard },
        ],
        [gap],
      ),
    ).toEqual([
      { name: 'prod-eu-1', status: 'Connected', offline: false, gap: false },
      {
        name: 'prod-us-1',
        status: `Gap ${formatClock(gap.from)} to ${formatClock(gap.to)}`,
        offline: false,
        gap: true,
      },
    ]);
  });

  it('marks an agent that is offline, or never sent a heartbeat', () => {
    expect(
      clusterLines(
        [
          { name: 'a', offline: true, last_heard: heard },
          { name: 'b', offline: false },
          { offline: false },
        ],
        [],
      ),
    ).toEqual([
      { name: 'a', status: `Offline since ${formatClock(heard)}`, offline: true, gap: false },
      { name: 'b', status: 'No heartbeat', offline: true, gap: false },
    ]);
  });
});
