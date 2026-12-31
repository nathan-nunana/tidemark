import type { ReactNode } from 'react';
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

function SourceTable({ rows }: { rows: SourceRow[] }) {
  return (
    <div className="max-w-[1080px] px-6 pt-6 pb-10">
      <p className="text-t2 mt-0 mb-4 max-w-[64ch]">
        Where changes come from, whether they say who made them, and how long they are kept.
      </p>
      <table className="bg-surface w-full border-separate border-spacing-0 overflow-hidden rounded-2xl text-left">
        <thead className="text-t3">
          <tr>
            <th className="px-4 py-3 font-medium">Source</th>
            <th className="px-4 py-3 font-medium">Names who</th>
            <th className="px-4 py-3 font-medium whitespace-nowrap">Last event</th>
            <th className="px-4 py-3 font-medium whitespace-nowrap">Kept for</th>
          </tr>
        </thead>
        <tbody>
          {rows.map((row) => (
            <tr key={row.source + (row.name ?? '')} className="border-line align-top">
              <td className="border-line border-t px-4 py-3">
                <div className="font-medium">{sourceTitle(row)}</div>
                <Status row={row} />
              </td>
              <td className="border-line border-t px-4 py-3">
                <div>{describeNamesWho(row)}</div>
                <div className="text-t3">{row.how}</div>
              </td>
              <td className="border-line border-t px-4 py-3 whitespace-nowrap">
                {row.last_event === null ? (
                  <span className="text-t3">None yet</span>
                ) : (
                  formatWhen(row.last_event)
                )}
              </td>
              <td className="border-line border-t px-4 py-3 whitespace-nowrap">
                {String(row.retention_days)} {row.retention_days === 1 ? 'day' : 'days'}
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

/** An offline agent, or one that can do more than read, in words. */
function Status({ row }: { row: SourceRow }) {
  if (row.source !== 'kubernetes') return null;
  if (row.last_heard === undefined) {
    return <div className="text-affected">No agent heartbeat, so changes may be missing</div>;
  }
  const extra = describeExtraPermissions(row);
  return (
    <>
      {row.offline && (
        <div className="text-failing">Agent offline since {formatWhen(row.last_heard)}</div>
      )}
      {extra !== null && <div className="text-affected max-w-[48ch]">{extra}</div>}
    </>
  );
}
