import { type ReactNode, useState } from 'react';
import {
  type Change,
  type ChangeSet,
  type Gap,
  type Since,
  type Source,
  type Tag,
  describeGap,
  diffRows,
  formatClock,
  groupChangeSets,
  isLate,
  placeOf,
  sourceLabels,
  sources,
  tagsOf,
  useChanges,
} from './changes.ts';
import { PageTools, Variable } from './page-tools.tsx';
import { WarningIcon } from './Panel.tsx';
import type { ReplayStart } from './ReplayScreen.tsx';
import { type SourceRow, useSources } from './sources.ts';

type Filter = 'all' | Source;

const plural = (n: number, one: string, many: string) => `${String(n)} ${n === 1 ? one : many}`;

const SINCE_WORDS: Record<Since, string> = { '2h': 'last 2 hours', '24h': 'last 24 hours' };

export function ChangesScreen({
  query = '',
  onReplay,
}: {
  /** A search to start with, from the top bar. */
  query?: string;
  onReplay: (start: ReplayStart) => void;
}) {
  const [since, setSince] = useState<Since>('2h');
  const changes = useChanges(since);
  const known = useSources();

  switch (changes.state) {
    case 'loading':
      return <Message>Loading changes</Message>;
    case 'failed':
      return (
        <Message>
          <span role="status" className="text-failing">
            Could not load changes: {changes.reason}
          </span>
        </Message>
      );
    case 'loaded':
      return changes.changes.length === 0 ? (
        <Message>
          <div className="text-center">
            <p className="m-0">No changes in the {SINCE_WORDS[since]}.</p>
            <Gaps gaps={changes.gaps} />
          </div>
        </Message>
      ) : (
        <ChangeList
          changes={changes.changes}
          gaps={changes.gaps}
          since={since}
          onSince={setSince}
          query={query}
          sourceRows={known.state === 'loaded' ? known.sources : []}
          onReplay={onReplay}
        />
      );
  }
}

function Message({ children }: { children: ReactNode }) {
  return <div className="text-t3 flex h-full items-center justify-center p-6">{children}</div>;
}

/** Times an agent was offline, when changes may be missing. */
function Gaps({ gaps }: { gaps: Gap[] }) {
  return gaps.map((gap) => (
    <p
      key={gap.cluster + gap.from}
      role="status"
      className="bg-affected-bg text-t1 border-lane-affected m-0 flex gap-2.5 rounded-md border-l-4 px-3 py-2"
    >
      <WarningIcon className="text-affected" />
      <span>
        <strong className="font-semibold">{describeGap(gap)}</strong> Changes made then may be
        missing, or found late when it came back.
      </span>
    </p>
  ));
}

/** Every text a search can match: summaries, resources and actors. */
const haystack = (set: ChangeSet) =>
  set.events
    .flatMap((e) => [e.summary, e.actor, e.target?.name ?? '', e.service ?? ''])
    .join('\n')
    .toLowerCase();

const clusterOf = (set: ChangeSet) =>
  set.events.flatMap((e) => (e.target?.cluster === undefined ? [] : [e.target.cluster]));

function ChangeList({
  changes,
  gaps,
  since,
  onSince,
  query: initialQuery,
  sourceRows,
  onReplay,
}: {
  changes: Change[];
  gaps: Gap[];
  since: Since;
  onSince: (since: Since) => void;
  query: string;
  sourceRows: SourceRow[];
  onReplay: (start: ReplayStart) => void;
}) {
  const [filter, setFilter] = useState<Filter>('all');
  const [query, setQuery] = useState(initialQuery);
  const [cluster, setCluster] = useState('');
  const sets = groupChangeSets(changes);
  const clusters = [...new Set(sets.flatMap(clusterOf))].sort();
  const words = query.trim().toLowerCase();
  const matching = sets.filter(
    (set) =>
      (words === '' || haystack(set).includes(words)) &&
      (cluster === '' || clusterOf(set).includes(cluster)),
  );
  const present = sources.filter((s) => matching.some((set) => set.sources.includes(s)));
  const shown =
    filter === 'all' ? matching : matching.filter((set) => set.sources.includes(filter));
  const filters: { id: Filter; label: string; count: number }[] = [
    { id: 'all', label: 'All', count: matching.length },
    ...present.map((s) => ({
      id: s,
      label: sourceLabels[s],
      count: matching.filter((set) => set.sources.includes(s)).length,
    })),
  ];
  const [pickedId, setPicked] = useState<string>();
  const picked = shown.find((set) => set.id === pickedId) ?? shown[0];

  // A gap sits in the list where it began, between the changes either side.
  type Row = { set: ChangeSet } | { gap: Gap };
  const rows = [...shown.map((set): Row => ({ set })), ...gaps.map((gap): Row => ({ gap }))].sort(
    (a, b) => at(b) - at(a),
  );

  return (
    <div className="grid h-full min-h-0 grid-cols-1 gap-2 px-3 pb-3 lg:grid-cols-[minmax(0,1fr)_400px]">
      <div className="flex min-h-0 flex-col gap-2 overflow-auto">
        <PageTools>
          <input
            type="search"
            aria-label="Search changes"
            placeholder="Search summary, resource or who"
            value={query}
            onChange={(e) => {
              setQuery(e.target.value);
            }}
            className="bg-page border-card-line placeholder:text-t3 min-h-8 w-[280px] min-w-0 rounded-sm border px-3"
          />
          {clusters.length > 0 && (
            <Variable label="Cluster" value={cluster} onChange={setCluster}>
              <option value="">All</option>
              {clusters.map((c) => (
                <option key={c} value={c}>
                  {c}
                </option>
              ))}
            </Variable>
          )}
          <Variable
            label="Source"
            value={filter}
            onChange={(v) => {
              setFilter(filters.find((f) => f.id === v)?.id ?? 'all');
            }}
          >
            {filters.map((f) => (
              <option key={f.id} value={f.id}>
                {f.label} ({f.count})
              </option>
            ))}
          </Variable>
          <TimeRange value={since} onChange={onSince} />
        </PageTools>

        <Gaps gaps={gaps} />

        <section className="bg-panel border-line rounded-md border">
          <header className="flex min-h-8 flex-wrap items-center gap-x-2 px-3 py-1">
            <h2 className="m-0 text-[13px] font-semibold">
              {plural(changes.length, 'event', 'events')} in{' '}
              {plural(sets.length, 'change', 'changes')}, {SINCE_WORDS[since]}
            </h2>
            <span className="text-secondary text-t3">
              Events that share a commit, image or pipeline show as one change.
            </span>
          </header>
          <table aria-label="Changes" className="w-full border-separate border-spacing-0 text-left">
            <thead className="text-accent">
              <tr>
                <th scope="col" className="w-16 px-3 py-2 font-medium">
                  Time
                </th>
                <th scope="col" className="px-3 py-2 font-medium">
                  Change
                </th>
                <th scope="col" className="w-[15%] px-3 py-2 font-medium">
                  Source
                </th>
                <th scope="col" className="w-[20%] px-3 py-2 font-medium">
                  Where
                </th>
              </tr>
            </thead>
            <tbody>
              {rows.map((row) =>
                'gap' in row ? (
                  <tr key={`gap-${row.gap.cluster}-${row.gap.from}`}>
                    <td
                      colSpan={4}
                      className="border-line bg-affected-bg/60 text-t2 border-t px-3 py-2"
                    >
                      {describeGap(row.gap)} Changes made then may be missing.
                    </td>
                  </tr>
                ) : (
                  <ChangeRow
                    key={row.set.id}
                    set={row.set}
                    picked={row.set === picked}
                    onPick={() => {
                      setPicked(row.set.id);
                    }}
                  />
                ),
              )}
            </tbody>
          </table>
          {shown.length === 0 && (
            <p className="text-t3 m-0 px-3 py-3">
              No changes match. Clear the search or pick another source.
            </p>
          )}
        </section>
      </div>
      {picked && <Drawer set={picked} sourceRows={sourceRows} onReplay={onReplay} />}
    </div>
  );
}

const at = (row: { set: ChangeSet } | { gap: Gap }) =>
  Date.parse('gap' in row ? row.gap.from : row.set.startedAt);

const TAG_TONE: Record<Tag['tone'], string> = {
  plain: 'border-line text-t2 border',
  late: 'bg-affected-bg text-t1',
  failing: 'bg-failing-bg text-failing font-semibold',
};

function Tags({ tags }: { tags: Tag[] }) {
  return tags.map((tag) => (
    <span
      key={tag.text}
      className={`text-secondary mr-1.5 inline-block rounded-sm px-1.5 leading-5 ${TAG_TONE[tag.tone]}`}
    >
      {tag.text}
    </span>
  ));
}

function ChangeRow({
  set,
  picked,
  onPick,
}: {
  set: ChangeSet;
  picked: boolean;
  onPick: () => void;
}) {
  const first = set.events[0];
  const place = first ? placeOf(first) : '';
  const tags = tagsOf(set);
  return (
    <tr
      aria-selected={picked}
      className="hover:bg-hover aria-selected:bg-tint cursor-pointer align-top"
      onClick={onPick}
    >
      <td className="border-line text-t3 border-t px-3 py-2 tabular-nums">
        {formatClock(set.startedAt)}
      </td>
      <td className="border-line border-t px-3 py-2">
        {/* The title is the row's control, so keyboards and readers reach it. */}
        <button
          type="button"
          aria-pressed={picked}
          onClick={(e) => {
            e.stopPropagation();
            onPick();
          }}
          className="mr-2 text-left font-medium"
        >
          {set.title}
        </button>
        {tags.length > 0 && (
          <span className="mt-1 inline-block">
            <Tags tags={tags} />
          </span>
        )}
        <span className="text-t3 block break-all">{set.actor}</span>
      </td>
      <td className="border-line border-t px-3 py-2">
        {set.sources.map((s) => sourceLabels[s]).join(', ')}
        {set.events.length > 1 && (
          <span className="text-t3 block">{plural(set.events.length, 'event', 'events')}</span>
        )}
      </td>
      <td className="border-line text-t2 border-t px-3 py-2">{place}</td>
    </tr>
  );
}

/** How a source knows who made a change, from the Sources list. */
function whoSays(change: Change, rows: SourceRow[]): string | undefined {
  const mine = rows.filter((r) => r.source === change.source);
  const name = change.target?.cluster ?? change.target?.aws_account;
  return (mine.find((r) => r.name !== undefined && r.name === name) ?? mine[0])?.how;
}

/** Why a change looks the way it does, when something about it needs saying. */
function explain(set: ChangeSet): string | undefined {
  const found = set.events.find((e) => e.found_late === true);
  if (found)
    return `Found late: the agent wasn't watching then, so ${formatClock(found.occurred_at)} is when the change was found, not when it was made.`;
  const late = set.events.find(isLate);
  if (late) {
    const min = Math.round((Date.parse(late.observed_at) - Date.parse(late.occurred_at)) / 60000);
    return `${sourceLabels[late.source]} delivered this ${plural(min, 'minute', 'minutes')} after it happened. Ranking uses when it happened.`;
  }
  if (set.events.some((e) => e.summary.includes('[redacted]')))
    return 'A credential in it was masked as [redacted] before anything was stored.';
  if (set.events.length > 1) {
    const shared = set.events.flatMap((e) => e.revisions ?? [])[0];
    return shared
      ? `One change: these events share ${shared}.`
      : 'One change: these events share a commit, image or pipeline.';
  }
  return undefined;
}

function Drawer({
  set,
  sourceRows,
  onReplay,
}: {
  set: ChangeSet;
  sourceRows: SourceRow[];
  onReplay: (start: ReplayStart) => void;
}) {
  const first = set.events[0];
  if (!first) return null;
  const how = whoSays(first, sourceRows);
  const place = placeOf(first);
  const revision = set.events.flatMap((e) => e.revisions ?? [])[0];
  const diff = set.events.flatMap((e) => diffRows(e.diff));
  const why = explain(set);
  return (
    <aside
      aria-label="Change detail"
      className="bg-panel border-line flex min-h-0 flex-col gap-3 overflow-auto rounded-md border px-4 py-3"
    >
      <p className="-mx-1 -mt-1 mb-0 font-semibold">Change details</p>
      <div>
        <span className="text-t3">
          {formatClock(set.startedAt)}, {set.sources.map((s) => sourceLabels[s]).join(', ')}
        </span>
        <h3 className="text-title m-0 mt-0.5 font-semibold break-words">{set.title}</h3>
        <div className="mt-1.5">
          <Tags tags={tagsOf(set)} />
        </div>
      </div>
      <dl className="m-0 grid grid-cols-[88px_minmax(0,1fr)] gap-x-3 gap-y-1.5">
        <dt className="text-t3">Who</dt>
        <dd className="m-0 break-words">
          <b className="font-semibold">{set.actor}</b>
          {set.actor === 'unknown' ? (
            <span className="text-t3 block">
              The source doesn&apos;t say who made it, so Tidemark doesn&apos;t guess.
            </span>
          ) : (
            how && <span className="text-t3 block">{how}</span>
          )}
        </dd>
        {place !== '' && (
          <>
            <dt className="text-t3">Where</dt>
            <dd className="m-0 break-words">{place}</dd>
          </>
        )}
        {revision !== undefined && (
          <>
            <dt className="text-t3">Revision</dt>
            <dd className="m-0 font-mono text-xs break-all">{revision}</dd>
          </>
        )}
      </dl>
      {diff.length > 0 && (
        <section aria-label="What changed">
          <h4 className="m-0 mb-1.5 font-semibold">What changed</h4>
          <div className="border-line bg-well overflow-hidden rounded-sm border font-mono text-xs">
            {diff.map((row, i) => (
              <div
                key={`${row.path}-${String(i)}`}
                className="border-line grid grid-cols-[auto_1fr] gap-x-3 gap-y-0.5 border-t px-3 py-2 first:border-t-0"
              >
                <span className="text-t1 col-span-2 break-all">{row.path}</span>
                <span className="text-t3 break-all line-through">{row.old ?? ''}</span>
                {row.new === undefined ? (
                  <span className="text-t3 font-sans italic">changed</span>
                ) : (
                  <span className="text-accent break-all">{row.new}</span>
                )}
              </div>
            ))}
          </div>
        </section>
      )}
      {why !== undefined && <p className="text-t2 m-0">{why}</p>}
      <section aria-label="Events">
        <h4 className="m-0 mb-1.5 font-semibold">{plural(set.events.length, 'event', 'events')}</h4>
        <ul className="m-0 grid list-none gap-1.5 p-0">
          {set.events.map((e) => (
            <li key={e.id} className="flex gap-3">
              <time className="text-t3 tabular-nums">{formatClock(e.occurred_at)}</time>
              <span className="text-t2 min-w-0 break-words">
                {e.summary}, {sourceLabels[e.source]}
              </span>
            </li>
          ))}
        </ul>
      </section>
      <button
        type="button"
        onClick={() => {
          onReplay({ at: set.startedAt, change: first });
        }}
        className="bg-accent text-on-accent min-h-8 self-start rounded-sm px-3.5 font-medium"
      >
        Replay from here
      </button>
    </aside>
  );
}

/** The time the list covers, drawn as a dashboard's time picker. */
function TimeRange({ value, onChange }: { value: Since; onChange: (since: Since) => void }) {
  return (
    <label className="bg-surface border-card-line hover:bg-hover ml-auto flex min-h-8 items-center gap-1.5 rounded-sm border pl-2.5">
      <svg
        aria-hidden="true"
        viewBox="0 0 16 16"
        className="stroke-t2 size-4 shrink-0 fill-none stroke-[1.5]"
        strokeLinecap="round"
      >
        <path d="M8 2a6 6 0 1 0 0 12A6 6 0 1 0 8 2M8 4.5V8l2.5 1.5" />
      </svg>
      <select
        aria-label="Time"
        value={value}
        onChange={(e) => {
          onChange(e.target.value === '24h' ? '24h' : '2h');
        }}
        className="min-h-8 bg-transparent pr-2 font-medium"
      >
        <option value="2h">Last 2 hours</option>
        <option value="24h">Last 24 hours</option>
      </select>
    </label>
  );
}
