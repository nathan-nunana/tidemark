import { type ReactNode, useState } from 'react';
import {
  type Change,
  type ChangeSet,
  type Gap,
  type Source,
  describeGap,
  formatClock,
  groupChangeSets,
  isLate,
  sourceLabels,
  sources,
  useChanges,
} from './changes.ts';
import type { ReplayStart } from './ReplayScreen.tsx';

type Filter = 'all' | Source;

const plural = (n: number, one: string, many: string) => `${String(n)} ${n === 1 ? one : many}`;

export function ChangesScreen({ onReplay }: { onReplay: (start: ReplayStart) => void }) {
  const changes = useChanges();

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
            <p className="m-0">No changes in the last 2 hours.</p>
            <Gaps gaps={changes.gaps} />
          </div>
        </Message>
      ) : (
        <ChangeList changes={changes.changes} gaps={changes.gaps} onReplay={onReplay} />
      );
  }
}

function Message({ children }: { children: ReactNode }) {
  return <div className="text-t3 flex h-full items-center justify-center p-6">{children}</div>;
}

/** Times an agent was offline, when changes may be missing. */
function Gaps({ gaps }: { gaps: Gap[] }) {
  return gaps.map((gap) => (
    <p key={gap.cluster + gap.from} className="text-t2 mt-1 mb-0">
      {describeGap(gap)} Changes made then may be missing or found late.
    </p>
  ));
}

function ChangeList({
  changes,
  gaps,
  onReplay,
}: {
  changes: Change[];
  gaps: Gap[];
  onReplay: (start: ReplayStart) => void;
}) {
  const [filter, setFilter] = useState<Filter>('all');
  const [open, setOpen] = useState<string | null>(null);
  const sets = groupChangeSets(changes);
  const present = sources.filter((s) => sets.some((set) => set.sources.includes(s)));
  const shown = filter === 'all' ? sets : sets.filter((set) => set.sources.includes(filter));
  const filters: { id: Filter; label: string; count: number }[] = [
    { id: 'all', label: 'All', count: sets.length },
    ...present.map((s) => ({
      id: s,
      label: sourceLabels[s],
      count: sets.filter((set) => set.sources.includes(s)).length,
    })),
  ];

  return (
    <div className="max-w-[1080px] px-6 pt-6 pb-10">
      <h2 className="text-heading m-0 font-semibold">
        {plural(changes.length, 'event', 'events')}, {plural(sets.length, 'change', 'changes')}
      </h2>
      <p className="text-t2 mt-1 mb-0 max-w-[64ch]">
        Events that share a commit, image or pipeline are shown as one change.
      </p>
      <Gaps gaps={gaps} />
      <div className="mb-4" />

      <div role="group" aria-label="Filter by source" className="mb-3.5 flex flex-wrap gap-2">
        {filters.map((f) => (
          <button
            key={f.id}
            type="button"
            aria-pressed={filter === f.id}
            onClick={() => {
              setFilter(f.id);
            }}
            className="hover:bg-hover aria-pressed:bg-tint aria-pressed:text-accent text-t2 min-h-[30px] rounded-full px-4 font-medium"
          >
            {f.label} <span className="ml-1 opacity-75">{f.count}</span>
          </button>
        ))}
      </div>

      <ul className="bg-surface m-0 list-none overflow-hidden rounded-2xl p-0">
        {shown.map((set) => (
          <ChangeSetRow
            key={set.id}
            set={set}
            open={open === set.id}
            onToggle={() => {
              setOpen(open === set.id ? null : set.id);
            }}
            onReplay={onReplay}
          />
        ))}
      </ul>
    </div>
  );
}

function ChangeSetRow({
  set,
  open,
  onToggle,
  onReplay,
}: {
  set: ChangeSet;
  open: boolean;
  onToggle: () => void;
  onReplay: (start: ReplayStart) => void;
}) {
  return (
    <li className="border-line border-b last:border-b-0">
      <button
        type="button"
        aria-expanded={open}
        onClick={onToggle}
        className="hover:bg-hover flex w-full flex-wrap items-center gap-x-4 gap-y-1.5 px-[18px] py-3 text-left"
      >
        <span className="text-t3 tabular-nums">{formatClock(set.startedAt)}</span>
        <span className="min-w-0 flex-[1_1_240px]">
          <span className="block font-semibold">{set.title}</span>
          <span className="text-t3 block break-all">{set.actor}</span>
        </span>
        {set.foundLate && <span className="text-secondary text-t3">Found late</span>}
        {set.outsideCi && (
          <span className="text-secondary text-t2 border-line rounded-full border px-2 leading-5">
            Made outside CI
          </span>
        )}
        <span className="text-t2 flex-[0_0_72px] text-right">
          {plural(set.events.length, 'event', 'events')}
        </span>
      </button>
      {open && (
        <ul className="m-0 flex list-none flex-col gap-1.5 px-[18px] pt-1 pb-4">
          {set.events.map((e) => (
            <li
              key={e.id}
              className="bg-well flex flex-wrap gap-x-4 gap-y-0.5 rounded-lg px-3.5 py-2.5"
            >
              <span className="text-t3 tabular-nums">{formatClock(e.occurred_at)}</span>
              <span className="flex-[0_0_86px] font-semibold">{sourceLabels[e.source]}</span>
              <span className="text-t2 flex-[1_1_260px]">
                {e.summary}
                {e.found_late === true ? (
                  <span className="text-t3">
                    {' '}
                    Found later: the agent wasn&apos;t watching then.
                  </span>
                ) : (
                  isLate(e) && (
                    <span className="text-t3"> Received at {formatClock(e.observed_at)}.</span>
                  )
                )}
              </span>
            </li>
          ))}
          <li>
            <button
              type="button"
              onClick={() => {
                const first = set.events[0];
                onReplay(first ? { at: set.startedAt, change: first } : { at: set.startedAt });
              }}
              className="bg-accent text-on-accent mt-1.5 min-h-[30px] rounded-full px-3.5 font-semibold"
            >
              Replay from here
            </button>
          </li>
        </ul>
      )}
    </li>
  );
}
