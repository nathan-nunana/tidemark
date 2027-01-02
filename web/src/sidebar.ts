import { useEffect, useState } from 'react';
import { type Gap, fetchChanges, formatClock, groupChangeSets } from './changes.ts';
import { fetchAlerts } from './replay.ts';
import { fetchSources } from './sources.ts';

/** A cluster an agent watches, and how it is in a few words. */
export interface ClusterLine {
  name: string;
  status: string;
  /** Not heard from now, so changes may be missing. */
  offline: boolean;
  /** Back now, after a gap in the last 2 hours whose changes may be missing. */
  gap: boolean;
}

/** What the sidebar counts, and the clusters it lists. Absent until known. */
export interface Sidebar {
  alerts?: number;
  changes?: number;
  sources?: number;
  clusters: ClusterLine[];
}

/**
 * Each cluster's line: offline since when, else the latest gap in the last
 * 2 hours, else connected.
 */
export function clusterLines(
  agents: readonly {
    name?: string | undefined;
    offline: boolean;
    last_heard?: string | undefined;
  }[],
  gaps: readonly Gap[],
): ClusterLine[] {
  return agents.flatMap((agent): ClusterLine[] => {
    if (agent.name === undefined) return [];
    const gap = gaps.filter((g) => g.cluster === agent.name).at(-1);
    if (agent.offline || (gap && gap.to === undefined)) {
      const since = agent.last_heard ?? gap?.from;
      return [
        {
          name: agent.name,
          status: since ? `Offline since ${formatClock(since)}` : 'Offline',
          offline: true,
          gap: false,
        },
      ];
    }
    if (agent.last_heard === undefined) {
      return [{ name: agent.name, status: 'No heartbeat', offline: true, gap: false }];
    }
    const status =
      gap?.to === undefined
        ? 'Connected'
        : `Gap ${formatClock(gap.from)} to ${formatClock(gap.to)}`;
    return [{ name: agent.name, status, offline: false, gap: gap?.to !== undefined }];
  });
}

export function useSidebar(): Sidebar {
  const [sidebar, setSidebar] = useState<Sidebar>({ clusters: [] });
  useEffect(() => {
    const controller = new AbortController();
    const init = { signal: controller.signal };
    void Promise.all([
      fetchChanges(controller.signal),
      fetchSources(controller.signal),
      fetchAlerts(init).catch(() => undefined),
    ]).then(([changes, sources, alerts]) => {
      if (controller.signal.aborted) return;
      const gaps = changes.state === 'loaded' ? changes.gaps : [];
      const agents =
        sources.state === 'loaded' ? sources.sources.filter((s) => s.source === 'kubernetes') : [];
      setSidebar({
        ...(alerts === undefined ? {} : { alerts: alerts.length }),
        ...(changes.state === 'loaded' ? { changes: groupChangeSets(changes.changes).length } : {}),
        ...(sources.state === 'loaded' ? { sources: sources.sources.length } : {}),
        clusters: clusterLines(agents, gaps),
      });
    });
    return () => {
      controller.abort();
    };
  }, []);
  return sidebar;
}
