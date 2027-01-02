import { type ReactNode, type Ref, useRef, useState } from 'react';
import {
  type Change,
  type Gap,
  groupChangeSets,
  headline,
  sourceLabels,
  tagsOf,
} from './changes.ts';
import { PageTools, Variable } from './page-tools.tsx';
import { Panel, WarningIcon } from './Panel.tsx';
import { Tags } from './Tags.tsx';
import {
  type Alert,
  type Cause,
  type Replay,
  diffLines,
  ms,
  useCauses,
  useReplay,
} from './replay.ts';
import type { ReplayStart } from './ReplayScreen.tsx';
import {
  type Column,
  type LogKind,
  type Pick,
  type Segment,
  type Span,
  MAX_COLUMNS,
  alertLines,
  columnsOf,
  foldedCount,
  gapsIn,
  logOf,
  offset,
  postmortemOf,
  rowsOf,
  samePick,
  stack,
  timelineSpan,
  troubleAfter,
} from './timeline.ts';

/** Pixels per minute down the rail. */
const PX = 28;
/** Room above the first minute and below the last. */
const PAD = 20;
/** A change row's height. */
const ROW = 24;

const clock = new Intl.DateTimeFormat(undefined, {
  hour: '2-digit',
  minute: '2-digit',
  hourCycle: 'h23',
});
const seconds = new Intl.DateTimeFormat(undefined, {
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
  hourCycle: 'h23',
});

const keyOf = (a: Alert) => `${a.service}@${a.fired_at}`;

/** How far before a health change the detail looks for changes. */
const BEFORE_MS = 10 * 60 * 1000;

/** How long from one time to a later one: 4m, 13m20s. */
const lasted = (from: number, to: number) => offset(to, from).replace('T+', '');

/**
 * The Timeline screen: one alert's minutes down a rail, with the changes
 * made on the left and each service's health on the right, then every event
 * in a log.
 */
export function TimelineScreen({
  start,
  onPick,
  onMap,
}: {
  /** The moment Replay is at, whose alert the timeline opens on. */
  start?: ReplayStart | undefined;
  /** Moves Replay to the alert picked here, so the map shows the same one. */
  onPick: (start: ReplayStart) => void;
  /** Switches to the map, for a window nothing alerted in. */
  onMap: () => void;
}) {
  const replay = useReplay(start ? ms(start.at) : undefined);
  switch (replay.state) {
    case 'loading':
      return <Message>Loading the timeline</Message>;
    case 'unavailable':
      return <Message>{replay.reason}.</Message>;
    case 'failed':
      return (
        <Message>
          <span className="text-failing">Could not load the timeline: {replay.reason}</span>
        </Message>
      );
    case 'loaded':
      return (
        <Loaded
          replay={replay.replay}
          changes={replay.changes}
          gaps={replay.gaps}
          start={start}
          onPick={onPick}
          onMap={onMap}
        />
      );
  }
}

/**
 * The alert Replay's moment points at: the one firing for its service then,
 * else the latest to fire by then.
 */
export function openingAlert(alerts: readonly Alert[], start: ReplayStart): Alert | undefined {
  const at = ms(start.at);
  const fired = alerts.filter((a) => ms(a.fired_at) <= at + 1000);
  return fired.find((a) => a.service === start.node) ?? fired[0];
}

function Message({ children }: { children: ReactNode }) {
  return (
    <p role="status" className="text-t3 m-0 p-6 text-center">
      {children}
    </p>
  );
}

function Loaded({
  replay,
  changes,
  gaps,
  start,
  onPick,
  onMap,
}: {
  replay: Replay;
  changes: Change[];
  gaps: Gap[];
  start: ReplayStart | undefined;
  onPick: (start: ReplayStart) => void;
  onMap: () => void;
}) {
  const alerts = [...replay.alerts].sort((a, b) => ms(b.fired_at) - ms(a.fired_at));
  const [picked, setPicked] = useState(() => {
    const opening = start && openingAlert(alerts, start);
    return opening ? keyOf(opening) : alerts[0] ? keyOf(alerts[0]) : '';
  });
  const alert = alerts.find((a) => keyOf(a) === picked) ?? alerts[0];

  if (alert === undefined) {
    return (
      <Message>
        Nothing alerted in this window. The timeline follows an alert, so it fills in when one
        fires. Until then,{' '}
        <button type="button" onClick={onMap} className="text-accent hover:underline">
          see the window on the map
        </button>
        .
      </Message>
    );
  }

  return (
    <div className="flex flex-col gap-3 px-3 pb-3">
      <PageTools>
        <Variable
          label="Alert"
          value={keyOf(alert)}
          onChange={(key) => {
            setPicked(key);
            const next = alerts.find((a) => keyOf(a) === key);
            if (next) onPick({ at: next.fired_at, node: next.service });
          }}
        >
          {alerts.map((a) => (
            <option key={keyOf(a)} value={keyOf(a)}>
              {clock.format(ms(a.fired_at))} {a.title}
            </option>
          ))}
        </Variable>
      </PageTools>
      <Story key={keyOf(alert)} replay={replay} changes={changes} gaps={gaps} alert={alert} />
    </div>
  );
}

/**
 * One alert's story. What's picked, on the rail, in the strip or in the log,
 * shows in the card under the strip; until something is, the top cause does.
 */
function Story({
  replay,
  changes,
  gaps,
  alert,
}: {
  replay: Replay;
  changes: Change[];
  gaps: Gap[];
  alert: Alert;
}) {
  const causesState = useCauses(alert.id);
  const causes = causesState.state === 'loaded' ? causesState.causes : [];
  const [chosen, setChosen] = useState<Pick | undefined>();
  const [unfolded, setUnfolded] = useState(false);
  const card = useRef<HTMLElement>(null);

  const top = causes[0];
  const first: Pick | undefined =
    top === undefined ? undefined : { kind: 'change', id: top.change_set_id };
  const pick = chosen ?? first;
  const choose = (next: Pick, reveal = false) => {
    // Picking what's already shown goes back to the top cause.
    setChosen(samePick(next, chosen) ? undefined : next);
    if (reveal) {
      requestAnimationFrame(() => {
        card.current?.scrollIntoView({ block: 'start', behavior: 'smooth' });
      });
    }
  };

  const t0 = ms(alert.fired_at);
  const tight = timelineSpan(replay, alert, causes);
  const span: Span = unfolded ? { ...tight, from: ms(replay.start) } : tight;
  const columns = columnsOf(replay, span);

  return (
    <>
      <Strip alert={alert} causes={causes} pick={pick} onPick={choose} />
      {pick !== undefined && (
        <Detail
          ref={card}
          pick={pick}
          picked={chosen !== undefined && !samePick(chosen, first)}
          causes={causes}
          changes={changes}
          columns={columns}
          replay={replay}
          t0={t0}
          onPick={choose}
          onReset={
            top === undefined
              ? undefined
              : () => {
                  setChosen(undefined);
                }
          }
        />
      )}
      <Rail
        replay={replay}
        changes={changes}
        gaps={gaps}
        alert={alert}
        causes={causes}
        span={span}
        columns={columns}
        unfolded={unfolded}
        onFold={() => {
          setUnfolded(!unfolded);
        }}
        pick={pick}
        onPick={choose}
      />
      <Log
        replay={replay}
        changes={changes}
        gaps={gaps}
        span={span}
        alert={alert}
        causes={causes}
        pick={pick}
        onPick={(p) => {
          choose(p, true);
        }}
      />
    </>
  );
}

/** The alert, how long it has fired or when it resolved, and its top 3 causes. */
function Strip({
  alert,
  causes,
  pick,
  onPick,
}: {
  alert: Alert;
  causes: readonly Cause[];
  pick: Pick | undefined;
  onPick: (pick: Pick) => void;
}) {
  const firing = alert.resolved_at === undefined;
  return (
    <section
      aria-label="Alert"
      className={`border-line flex flex-wrap items-center gap-x-3 gap-y-2 rounded-md border px-3 py-2 ${firing ? 'bg-card-failing' : 'bg-panel'}`}
    >
      {firing && <WarningIcon className="text-failing" />}
      <span
        className={`rounded-sm px-2 text-[12px] font-semibold ${firing ? 'bg-failing-bg text-failing' : 'bg-healthy-bg text-healthy'}`}
      >
        {firing ? 'Firing' : 'Resolved'}
      </span>
      <strong className="text-title font-semibold">{alert.title}</strong>
      <span className="text-t3 font-mono text-[12px] tabular-nums">
        T0 {seconds.format(ms(alert.fired_at))}
        {alert.resolved_at !== undefined &&
          ` · resolved ${offset(ms(alert.resolved_at), ms(alert.fired_at))}`}
      </span>
      <ol aria-label="Likely causes" className="m-0 ml-auto flex list-none flex-wrap gap-1.5 p-0">
        {causes.slice(0, 3).map((c, i) => {
          const mine: Pick = { kind: 'change', id: c.change_set_id };
          return (
            <li key={c.change_set_id}>
              <button
                type="button"
                aria-pressed={samePick(mine, pick)}
                onClick={() => {
                  onPick(mine);
                }}
                className="border-card-line hover:bg-hover aria-pressed:border-accent aria-pressed:bg-tint rounded-sm border px-2 font-mono text-[12px] tabular-nums"
              >
                <span className="text-accent">#{i + 1}</span>{' '}
                <span className="inline-block max-w-56 truncate align-bottom">
                  {headline(c.changes)?.summary}
                </span>{' '}
                · <span aria-label={`${String(c.score)} points`}>{c.score}</span>
              </button>
            </li>
          );
        })}
      </ol>
    </section>
  );
}

const SEGMENT: Record<Segment['status'], string> = {
  healthy: 'bg-healthy-bg/50 border-healthy text-healthy',
  affected: 'bg-affected-bg border-lane-affected text-affected',
  failing: 'bg-failing-bg border-lane-failing text-failing',
};

const STATUS_WORD: Record<Segment['status'], string> = {
  healthy: 'Healthy',
  affected: 'Affected',
  failing: 'Failing',
};

const STATUS_BADGE: Record<Segment['status'], string> = {
  healthy: 'bg-healthy-bg text-healthy',
  affected: 'bg-affected-bg text-affected',
  failing: 'bg-failing-bg text-failing',
};

function Rail({
  replay,
  changes,
  gaps,
  alert,
  causes,
  span,
  columns: allColumns,
  unfolded,
  onFold,
  pick,
  onPick,
}: {
  replay: Replay;
  changes: Change[];
  gaps: Gap[];
  alert: Alert;
  causes: readonly Cause[];
  span: Span;
  columns: Column[];
  unfolded: boolean;
  onFold: () => void;
  pick: Pick | undefined;
  onPick: (pick: Pick) => void;
}) {
  const [now] = useState(() => Date.now());
  const [hovered, setHovered] = useState<string | undefined>();
  const buttons = useRef<(HTMLButtonElement | null)[]>([]);
  const t0 = ms(alert.fired_at);
  const folded = unfolded ? 0 : foldedCount(changes, span);
  const y = (t: number) => PAD + ((t - span.from) / 60_000) * PX;
  const height = y(span.to) + PAD;

  const rows = rowsOf(changes, causes, span);
  const tops = stack(
    rows.map((r) => y(r.at) - ROW / 2),
    ROW,
  );
  const columns = allColumns.slice(0, MAX_COLUMNS);
  const lines = alertLines(replay, alert, span);
  const offline = gapsIn(gaps, span, now);
  // Ticks fall on whole minutes from the alert, so each reads T−3m, T0, T+2m.
  const minutes: number[] = [];
  for (let k = Math.ceil((span.from - t0) / 60_000); t0 + k * 60_000 <= span.to; k++) {
    minutes.push(t0 + k * 60_000);
  }
  const isPicked = (id: string) => pick?.kind === 'change' && pick.id === id;
  // Arrow keys walk the changes, picking each as they go.
  const step = (from: number, by: number) => {
    const next = rows[from + by];
    if (next === undefined) return;
    buttons.current[from + by]?.focus();
    onPick({ kind: 'change', id: next.id });
  };

  return (
    <Panel
      title="What we changed, what it did"
      label="What we changed, what it did"
      info="Time runs down. Pick a change or a stretch of health to see it above."
      body="min-w-0 pb-3"
    >
      {(folded > 0 || unfolded) && (
        <button
          type="button"
          onClick={onFold}
          className="bg-well border-card-line text-t2 hover:bg-hover flex w-full items-baseline gap-3 border-y border-dashed px-3 py-2 text-left"
        >
          <span>
            {unfolded
              ? 'Showing the whole window.'
              : `${String(folded)} earlier change${folded === 1 ? '' : 's'} before ${clock.format(span.from)} folded away.`}
          </span>
          <span className="text-accent ml-auto">{unfolded ? 'Fold' : 'Unfold'}</span>
        </button>
      )}
      <div className="overflow-x-auto">
        <div
          className="relative grid min-w-[640px] px-3"
          style={{
            // Services share what the changes leave, between 80 and 112 px each.
            gridTemplateColumns: `minmax(220px,1fr) 96px minmax(${String(Math.max(1, columns.length) * 80)}px,${String(Math.max(1, columns.length) * 112)}px)`,
          }}
        >
          <div className="text-t3 flex h-12 items-center justify-end text-right font-mono text-[12px]">
            changes
          </div>
          <div className="text-t3 flex h-12 items-center justify-center text-center font-mono text-[12px]">
            time · T
          </div>
          <div
            className="grid h-12 items-center gap-1.5 pl-2 text-[12px]"
            style={{
              gridTemplateColumns: `repeat(${String(Math.max(1, columns.length))}, minmax(0,1fr))`,
            }}
          >
            {columns.map((c) => {
              const needs =
                c.dependsOn.length === 0 ? undefined : `depends on ${c.dependsOn.join(', ')}`;
              return (
                <span key={c.id} className="min-w-0 leading-tight" title={needs ?? c.name}>
                  <span className="text-t2 block truncate font-mono">{c.name}</span>
                  {needs !== undefined && (
                    <span className="text-t3 block truncate text-[11px]">{needs}</span>
                  )}
                </span>
              );
            })}
          </div>

          <div className="@container relative" style={{ height }}>
            {rows.map((r, i) => (
              <button
                key={r.id}
                ref={(el) => {
                  buttons.current[i] = el;
                }}
                type="button"
                aria-pressed={isPicked(r.id)}
                onClick={() => {
                  onPick({ kind: 'change', id: r.id });
                }}
                onKeyDown={(e) => {
                  if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
                    e.preventDefault();
                    step(i, e.key === 'ArrowDown' ? 1 : -1);
                  }
                }}
                onMouseEnter={() => {
                  setHovered(r.id);
                }}
                onMouseLeave={() => {
                  setHovered(undefined);
                }}
                className="hover:bg-hover aria-pressed:bg-tint absolute right-0 left-0 flex items-center justify-end gap-2 rounded-sm pl-1.5 text-left whitespace-nowrap"
                style={{ top: tops[i], height: ROW }}
              >
                <span className="min-w-0 truncate" title={`${r.title} · ${r.actor}`}>
                  {r.title} <span className="text-t3 font-mono text-[12px]">{r.actor}</span>
                </span>
                {r.tags.length > 0 && (
                  <span
                    title={r.tags.map((t) => t.text).join(', ')}
                    className="hidden shrink-0 text-[11px] @min-[420px]:inline [&>span]:mr-0 [&>span]:ml-1"
                  >
                    <Tags tags={r.tags} />
                  </span>
                )}
                <span
                  title={r.sources}
                  className="border-card-line text-t2 max-w-[40%] shrink-0 truncate rounded-sm border px-1.5 font-mono text-[11px]"
                >
                  {r.sources}
                </span>
                <span className="text-accent w-6 text-right font-mono text-[12px]">
                  {r.rank === undefined ? '' : `#${String(r.rank)}`}
                </span>
                <span
                  aria-hidden="true"
                  className={`bg-accent mr-2.5 h-0.5 ${isPicked(r.id) ? 'w-5' : 'w-3.5'}`}
                />
              </button>
            ))}
            {offline.map((g) => (
              <div
                key={`${g.cluster}${String(g.from)}`}
                className="bg-affected-bg text-affected absolute left-0 max-w-80 rounded-sm px-2.5 py-1 text-[12px]"
                style={{ top: y(g.from) + 4 }}
              >
                {g.cluster} agent offline {clock.format(g.from)}–{clock.format(g.to)}. Changes from
                then may have arrived late.
              </div>
            ))}
          </div>

          <div className="border-card-line relative border-x" style={{ height }}>
            {offline.map((g) => (
              <div
                key={`${g.cluster}${String(g.from)}`}
                aria-hidden="true"
                className="absolute inset-x-0 bg-[repeating-linear-gradient(135deg,var(--color-edge)_0_1px,transparent_1px_7px)] opacity-60"
                style={{ top: y(g.from), height: y(g.to) - y(g.from) }}
              />
            ))}
            {minutes.map((t) => (
              <div
                key={t}
                className="absolute inset-x-0 z-[3] text-center font-mono text-[11px] leading-[14px] tabular-nums"
                style={{ top: y(t) - 7 }}
              >
                <span
                  className={`bg-panel px-1 ${t === t0 ? 'text-failing font-semibold' : 'text-t3'}`}
                >
                  {clock.format(t)} {offset(t, t0)}
                </span>
              </div>
            ))}
          </div>

          <div className="relative pl-2" style={{ height }}>
            {rows.map((r) => {
              const lit = isPicked(r.id) || hovered === r.id;
              return (
                <div
                  key={r.id}
                  aria-hidden="true"
                  className={`absolute right-0 left-2 z-[2] ${lit ? 'border-accent border-t-2' : `border-t border-dashed ${r.rank === undefined ? 'border-accent/30' : 'border-accent/70'}`}`}
                  style={{ top: y(r.at) }}
                />
              );
            })}
            <div
              className="absolute inset-y-0 right-0 left-2 z-[1] grid gap-1.5"
              style={{
                gridTemplateColumns: `repeat(${String(Math.max(1, columns.length))}, minmax(0,1fr))`,
              }}
            >
              {columns.map((c) => (
                <div key={c.id} className="relative" aria-label={`${c.name} health`} role="list">
                  {c.segments.map((s) => {
                    const h = y(s.to) - y(s.from);
                    const mine: Pick = { kind: 'health', service: c.id, from: s.from };
                    return (
                      <div
                        key={s.from}
                        role="listitem"
                        className="absolute inset-x-0"
                        style={{ top: y(s.from), height: h }}
                      >
                        <button
                          type="button"
                          aria-pressed={samePick(mine, pick)}
                          aria-label={`${c.name} ${STATUS_WORD[s.status].toLowerCase()} from ${clock.format(s.from)}: ${s.text}`}
                          onClick={() => {
                            onPick(mine);
                          }}
                          className={`aria-pressed:ring-accent flex size-full flex-col justify-start overflow-hidden rounded-sm border-l-[3px] px-1.5 py-1 text-left text-[11px] leading-tight hover:brightness-110 aria-pressed:ring-2 aria-pressed:ring-inset ${SEGMENT[s.status]}`}
                          title={`${s.text}, from ${clock.format(s.from)}`}
                        >
                          {h > 18 && (
                            <span aria-hidden="true">
                              {s.status === 'healthy' ? 'healthy' : s.text}
                              {h > 40 && (
                                <span className="block font-mono opacity-85">
                                  {clock.format(s.from)}
                                </span>
                              )}
                            </span>
                          )}
                        </button>
                      </div>
                    );
                  })}
                </div>
              ))}
            </div>
          </div>

          <div className="pointer-events-none absolute inset-x-3 z-[3]" style={{ top: 48 }}>
            {lines.map((l) => (
              <div
                key={`${l.label}${String(l.at)}`}
                className="absolute inset-x-0"
                style={{ top: y(l.at) }}
              >
                <div
                  className={`border-lane-failing border-t ${l.current ? 'border-t-2' : 'border-dashed'}`}
                />
                <span className="text-failing bg-panel absolute left-0 max-w-full truncate rounded-sm pr-1.5 text-[12px] font-semibold">
                  {l.current ? `T0 ${l.label}` : l.label}
                </span>
              </div>
            ))}
          </div>
        </div>
      </div>
      {allColumns.length > MAX_COLUMNS && (
        <p className="text-t3 m-0 px-3 pt-2 text-[12px]">
          Also unhealthy:{' '}
          {allColumns
            .slice(MAX_COLUMNS)
            .map((c) => c.name)
            .join(', ')}
          .
        </p>
      )}
      {columns.length === 0 && (
        <p className="text-t3 m-0 px-3 pt-2 text-[12px]">
          No agent reported a service unhealthy in this stretch.
        </p>
      )}
    </Panel>
  );
}

/** What's picked, in full: a change set's evidence, or a stretch of a service's health. */
function Detail({
  ref,
  pick,
  picked,
  causes,
  changes,
  columns,
  replay,
  t0,
  onPick,
  onReset,
}: {
  ref: Ref<HTMLElement>;
  pick: Pick;
  /** Someone picked it, rather than it being the top cause by default. */
  picked: boolean;
  causes: readonly Cause[];
  changes: Change[];
  columns: Column[];
  replay: Replay;
  t0: number;
  onPick: (pick: Pick) => void;
  onReset: (() => void) | undefined;
}) {
  const back = picked && onReset !== undefined && (
    <button type="button" onClick={onReset} className="text-accent text-[12px] hover:underline">
      Back to #1
    </button>
  );
  return (
    <section
      ref={ref}
      aria-label="Picked"
      aria-live="polite"
      className="bg-surface border-card-line scroll-mt-3 rounded-md border px-3 py-2.5"
    >
      {pick.kind === 'change' ? (
        <ChangeDetail
          id={pick.id}
          causes={causes}
          changes={changes}
          replay={replay}
          t0={t0}
          back={back}
        />
      ) : (
        <HealthDetail
          pick={pick}
          columns={columns}
          causes={causes}
          changes={changes}
          t0={t0}
          onPick={onPick}
          back={back}
        />
      )}
    </section>
  );
}

function ChangeDetail({
  id,
  causes,
  changes,
  replay,
  t0,
  back,
}: {
  id: string;
  causes: readonly Cause[];
  changes: Change[];
  replay: Replay;
  t0: number;
  back: ReactNode;
}) {
  const rank = causes.findIndex((c) => c.change_set_id === id);
  const cause = causes[rank];
  const set = groupChangeSets(changes).find((s) => s.id === id);
  const events = set?.events ?? cause?.changes ?? [];
  const tags = set === undefined ? [] : tagsOf(set);
  const head = headline(events);
  if (head === undefined) return null;
  const at = ms(head.occurred_at);
  const after = troubleAfter(events, replay);
  const diff = diffLines(head.diff);
  const next = rank === 0 ? causes[1]?.score : undefined;
  // Like the strip and the rail, only the top 3 are called likely.
  const likely = rank >= 0 && rank < 3;
  return (
    <>
      <div className="flex items-baseline gap-2">
        {likely && <span className="text-accent font-mono">#{rank + 1}</span>}
        <strong className="font-semibold">
          {rank === 0 ? 'Look here first' : likely ? 'Likely cause' : 'Change'}
        </strong>
        {back}
        <span className="text-t3 ml-auto font-mono text-[12px]">
          {cause !== undefined
            ? `${likely ? '' : `ranked #${String(rank + 1)} · `}${String(cause.score)} pts${next === undefined ? '' : ` · next ${String(next)}`}`
            : causes.length > 0
              ? 'Not among the likely causes'
              : ''}
        </span>
      </div>
      <p className="m-0 mt-1">{head.summary}</p>
      {tags.length > 0 && (
        <div className="mt-1">
          <Tags tags={tags} />
        </div>
      )}
      <p className="text-t3 m-0 text-[12px]">
        {sourceLabels[head.source]} · {clock.format(at)} ({offset(at, t0)}) · {head.actor}
        {after !== undefined &&
          ` · ${head.service ?? 'its service'} unhealthy ${lasted(at, at + after)} later`}
      </p>
      {cause !== undefined && cause.reasons.length > 0 && (
        <p className="text-t2 m-0 mt-1 font-mono text-[12px]">
          {cause.reasons
            .map((r) => `${r.points > 0 ? '+' : ''}${String(r.points)} ${r.text}`)
            .join('  ·  ')}
        </p>
      )}
      {events.length > 1 && (
        <ol className="text-t2 m-0 mt-1.5 list-none p-0 font-mono text-[12px] leading-5 tabular-nums">
          {events.map((e) => (
            <li key={e.id} className="flex gap-3">
              <span className="text-t3">{seconds.format(ms(e.occurred_at))}</span>
              <span className="text-t3 w-20 shrink-0">{sourceLabels[e.source]}</span>
              <span className="truncate">{e.summary}</span>
            </li>
          ))}
        </ol>
      )}
      {diff.length > 0 && (
        <pre className="bg-well m-0 mt-2 overflow-x-auto rounded-sm px-2.5 py-1.5 font-mono text-[12px] leading-relaxed">
          {diff.map((d, i) => (
            <span key={i} className={`block ${d.sign === '-' ? 'text-failing' : 'text-healthy'}`}>
              {d.sign} {d.text}
            </span>
          ))}
        </pre>
      )}
    </>
  );
}

function HealthDetail({
  pick,
  columns,
  causes,
  changes,
  t0,
  onPick,
  back,
}: {
  pick: Pick & { kind: 'health' };
  columns: Column[];
  causes: readonly Cause[];
  changes: Change[];
  t0: number;
  onPick: (pick: Pick) => void;
  back: ReactNode;
}) {
  const column = columns.find((c) => c.id === pick.service);
  const segment = column?.segments.find((s) => s.from === pick.from);
  if (column === undefined || segment === undefined) return null;
  const before = rowsOf(changes, causes, { from: segment.from - BEFORE_MS, to: segment.from });
  return (
    <>
      <div className="flex items-baseline gap-2">
        <strong className="font-semibold">{column.name}</strong>
        <span
          className={`rounded-sm px-2 text-[12px] font-semibold ${STATUS_BADGE[segment.status]}`}
        >
          {STATUS_WORD[segment.status]}
        </span>
        {back}
        <span className="text-t3 ml-auto font-mono text-[12px] tabular-nums">
          {clock.format(segment.from)}–{clock.format(segment.to)} ·{' '}
          {lasted(segment.from, segment.to)}
        </span>
      </div>
      <p className="m-0 mt-1">{segment.text}</p>
      <p className="text-t3 m-0 text-[12px]">
        From {offset(segment.from, t0)} to {offset(segment.to, t0)}.
      </p>
      <p className="text-t2 m-0 mt-2 text-[12px]">
        {before.length === 0
          ? `No changes in the ${String(BEFORE_MS / 60_000)} minutes before.`
          : `Changes in the ${String(BEFORE_MS / 60_000)} minutes before:`}
      </p>
      {before.length > 0 && (
        <ol className="m-0 mt-1 list-none p-0 text-[13px]">
          {before.map((r) => (
            <li key={r.id}>
              <button
                type="button"
                onClick={() => {
                  onPick({ kind: 'change', id: r.id });
                }}
                className="hover:bg-hover flex w-full items-baseline gap-3 rounded-sm px-1 text-left"
              >
                <span className="text-t3 font-mono text-[12px] tabular-nums">
                  {lasted(r.at, segment.from)} before
                </span>
                <span className="min-w-0 truncate">{r.title}</span>
                <span className="text-t3 font-mono text-[12px]">{r.sources}</span>
                {r.rank !== undefined && (
                  <span className="text-accent ml-auto font-mono text-[12px]">#{r.rank}</span>
                )}
              </button>
            </li>
          ))}
        </ol>
      )}
    </>
  );
}

const LOG_COLOUR: Record<LogKind, string> = {
  change: 'text-t1',
  failing: 'text-failing',
  affected: 'text-affected',
  recovered: 'text-healthy',
  alert: 'text-failing',
  resolved: 'text-healthy',
  agent: 'text-affected',
};

const FILTERS = {
  all: () => true,
  changes: (k: LogKind) => k === 'change',
  health: (k: LogKind) => k === 'failing' || k === 'affected' || k === 'recovered',
  alerts: (k: LogKind) => k === 'alert' || k === 'resolved',
  // Changes worth a second look: made outside CI, by someone unknown, late.
  risky: (k: LogKind, tags?: readonly unknown[]) => k === 'change' && (tags?.length ?? 0) > 0,
} as const;

type Filter = keyof typeof FILTERS;

const LOG_ROW =
  'grid w-full grid-cols-[76px_80px_96px_220px_1fr] gap-3 px-1 text-left whitespace-nowrap';

/** Every event in the stretch, oldest first, as log lines. */
function Log({
  replay,
  changes,
  gaps,
  span,
  alert,
  causes,
  pick,
  onPick,
}: {
  replay: Replay;
  changes: Change[];
  gaps: Gap[];
  span: Span;
  alert: Alert;
  causes: readonly Cause[];
  pick: Pick | undefined;
  onPick: (pick: Pick) => void;
}) {
  const [filter, setFilter] = useState<Filter>('all');
  const [copied, setCopied] = useState(false);
  const t0 = ms(alert.fired_at);
  const all = logOf(replay, changes, gaps, span);
  const lines = all.filter((l) => FILTERS[filter](l.kind, l.tags));
  const copy = () => {
    // Every event in the stretch, whatever the filter, for a postmortem or an audit.
    // The link opens this alert's timeline, however Replay was opened here.
    const params = new URLSearchParams({
      screen: 'replay',
      t: alert.fired_at,
      node: alert.service,
    });
    const link = new URL(`?${params.toString()}`, window.location.href).toString();
    const text = postmortemOf(alert, causes, all, link);
    void navigator.clipboard.writeText(text).then(
      () => {
        setCopied(true);
      },
      () => {
        setCopied(false);
      },
    );
  };
  return (
    <Panel
      title="Event log"
      label="Event log"
      info="Oldest first. Pick a change or health line to see it above."
      actions={
        <div className="flex items-center gap-3">
          <button
            type="button"
            onClick={copy}
            title="Copy the alert, its likely causes and every event here as Markdown, times in UTC"
            className="text-accent text-[12px] hover:underline"
          >
            <span aria-live="polite">{copied ? 'Copied as Markdown' : 'Copy as Markdown'}</span>
          </button>
          <div role="group" aria-label="Show" className="flex gap-1">
            {(Object.keys(FILTERS) as Filter[]).map((f) => (
              <button
                key={f}
                type="button"
                aria-pressed={filter === f}
                onClick={() => {
                  setFilter(f);
                }}
                className="border-card-line aria-pressed:border-accent aria-pressed:bg-tint rounded-sm border px-2 font-mono text-[12px]"
              >
                {f}
              </button>
            ))}
          </div>
        </div>
      }
      body="overflow-x-auto px-2 pb-3"
    >
      <ol className="m-0 list-none p-0 font-mono text-[12px] leading-6 tabular-nums">
        {lines.map((l, i) => {
          const cells = (
            <>
              <span className="text-t3">{seconds.format(l.at)}</span>
              <span className="text-t3">{offset(l.at, t0)}</span>
              <span>{l.source}</span>
              <span className="truncate">{l.object}</span>
              <span>
                {l.text}
                {l.actor !== undefined && <span className="text-t3"> · {l.actor}</span>}
                {l.tags !== undefined && l.tags.length > 0 && (
                  <span className="ml-2 font-sans">
                    <Tags tags={l.tags} />
                  </span>
                )}
              </span>
            </>
          );
          const linePick = l.pick;
          return (
            <li key={i} className={LOG_COLOUR[l.kind]}>
              {linePick === undefined ? (
                <div className={LOG_ROW}>{cells}</div>
              ) : (
                <button
                  type="button"
                  aria-pressed={samePick(linePick, pick)}
                  onClick={() => {
                    onPick(linePick);
                  }}
                  className={`${LOG_ROW} hover:bg-hover aria-pressed:bg-tint rounded-sm`}
                >
                  {cells}
                </button>
              )}
            </li>
          );
        })}
        {lines.length === 0 && <li className="text-t3">Nothing of this kind in the stretch.</li>}
      </ol>
    </Panel>
  );
}
