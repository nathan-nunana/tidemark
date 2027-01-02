import { Panel } from './Panel.tsx';
import { type ReactNode, useEffect, useState } from 'react';
import { type Gap, fetchGaps, formatClock } from './changes.ts';
import {
  type SourceRow,
  describeExtraPermissions,
  describeNamesWho,
  formatWhen,
  sourceTitle,
  useSources,
} from './sources.ts';

export function SourcesScreen() {
  const sources = useSources();

  switch (sources.state) {
    case 'loading':
      return <Message>Loading sources</Message>;
    case 'failed':
      return (
        <Message>
          <span role="status" className="text-failing">
            Could not load sources: {sources.reason}
          </span>
        </Message>
      );
    case 'loaded':
      return sources.sources.length === 0 ? (
        <Message>
          No sources yet. Connect a Kubernetes agent, the CloudTrail queue or GitLab webhooks, and
          they show up here.
        </Message>
      ) : (
        <SourceTable rows={sources.sources} />
      );
  }
}

function Message({ children }: { children: ReactNode }) {
  return (
    <div className="text-t3 flex h-full items-center justify-center p-6 text-center">
      {children}
    </div>
  );
}

function useGaps(): Gap[] {
  const [gaps, setGaps] = useState<Gap[]>([]);
  useEffect(() => {
    const controller = new AbortController();
    fetchGaps('since=2h', { signal: controller.signal }).then(
      (found) => {
        if (!controller.signal.aborted) setGaps(found);
      },
      () => undefined,
    );
    return () => {
      controller.abort();
    };
  }, []);
  return gaps;
}

const th = 'px-3 py-2 font-medium';
const td = 'border-line border-t px-3 py-2.5';

function SourceTable({ rows }: { rows: SourceRow[] }) {
  const gaps = useGaps();
  const agents = rows.filter((row) => row.source === 'kubernetes' && row.name !== undefined);
  return (
    <div className="flex flex-col gap-2 px-3 pb-3">
      <Panel
        title="Sources"
        info="Where changes come from, whether each can say who made them, and how long they are kept"
        body="min-h-0 overflow-x-auto"
      >
        <table aria-label="Sources" className="w-full border-separate border-spacing-0 text-left">
          <thead className="text-accent">
            <tr>
              <th scope="col" className={th}>
                Source
              </th>
              <th scope="col" className={th}>
                Says who made a change
              </th>
              <th scope="col" className={th}>
                Status
              </th>
              <th scope="col" className={`${th} text-right whitespace-nowrap`}>
                Last change
              </th>
              <th scope="col" className={`${th} text-right whitespace-nowrap`}>
                Kept for
              </th>
            </tr>
          </thead>
          <tbody>
            {rows.map((row) => {
              const says = describeNamesWho(row);
              return (
                <tr key={row.source + (row.name ?? '')} className="align-top">
                  <td className={`${td} font-semibold`}>{sourceTitle(row)}</td>
                  <td className={td}>
                    <span
                      className={`font-semibold ${says === 'No' || says === 'Not reported' ? 'text-t3' : ''}`}
                    >
                      {says}
                    </span>
                    <span className="text-t3 block">{row.how}</span>
                  </td>
                  <td className={td}>
                    <Status row={row} gaps={gaps} />
                  </td>
                  <td className={`${td} text-right whitespace-nowrap tabular-nums`}>
                    {row.last_event === null ? (
                      <span className="text-t3">None yet</span>
                    ) : (
                      formatWhen(row.last_event)
                    )}
                  </td>
                  <td className={`${td} text-right whitespace-nowrap`}>
                    {String(row.retention_days)} {row.retention_days === 1 ? 'day' : 'days'}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </Panel>

      {agents.length > 0 && (
        <Panel
          title="Agents"
          info="What each cluster's agent reads, and when it was last heard"
          body="min-h-0 overflow-x-auto"
        >
          <table aria-label="Agents" className="w-full border-separate border-spacing-0 text-left">
            <thead className="text-accent">
              <tr>
                <th scope="col" className={th}>
                  Cluster
                </th>
                <th scope="col" className={th}>
                  Reads who made changes from
                </th>
                <th scope="col" className={th}>
                  Can do beyond reading
                </th>
                <th scope="col" className={`${th} text-right whitespace-nowrap`}>
                  Last heard
                </th>
              </tr>
            </thead>
            <tbody>
              {agents.map((row) => {
                const extra = describeExtraPermissions(row);
                const gap = gaps.filter((g) => g.cluster === row.name).at(-1);
                return (
                  <tr key={row.name} className="align-top">
                    <td className={`${td} font-semibold`}>{row.name}</td>
                    <td className={td}>{row.how}</td>
                    <td className={td}>
                      {extra === null ? (
                        'Nothing'
                      ) : (
                        <span className="text-affected max-w-[48ch]">{extra}</span>
                      )}
                    </td>
                    <td className={`${td} text-right whitespace-nowrap tabular-nums`}>
                      {row.last_heard === undefined ? (
                        <span className="text-affected">Never</span>
                      ) : (
                        formatWhen(row.last_heard)
                      )}
                      {gap?.to !== undefined && (
                        <span className="text-t3 block">
                          Offline {formatClock(gap.from)} to {formatClock(gap.to)}
                        </span>
                      )}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </Panel>
      )}
    </div>
  );
}

/**
 * How a source is doing, in words. Only an agent sends heartbeats; the
 * others are known by the changes they send.
 */
function Status({ row, gaps }: { row: SourceRow; gaps: Gap[] }) {
  if (row.source !== 'kubernetes') {
    return row.last_event === null ? (
      <span className="text-t3">Nothing received yet</span>
    ) : (
      <span className="text-healthy">Receiving</span>
    );
  }
  if (row.last_heard === undefined) {
    return <span className="text-affected">No agent heartbeat, so changes may be missing</span>;
  }
  if (row.offline) {
    return <span className="text-failing">Offline since {formatWhen(row.last_heard)}</span>;
  }
  const gap = gaps.filter((g) => g.cluster === row.name && g.to !== undefined).at(-1);
  return gap?.to !== undefined ? (
    <span className="text-affected">
      Online, after being offline {formatClock(gap.from)} to {formatClock(gap.to)}
    </span>
  ) : (
    <span className="text-healthy">Online</span>
  );
}
