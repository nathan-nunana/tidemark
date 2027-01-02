import { type ReactNode, useState } from 'react';
import { type Change, type Gap, headline, sourceLabels } from './changes.ts';
import { PageTools, Variable } from './page-tools.tsx';
import { Panel, WarningIcon } from './Panel.tsx';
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
  type LogKind,
  type Segment,
  type Span,
  MAX_COLUMNS,
  alertLines,
  columnsOf,
  foldedCount,
  gapsIn,
  logOf,
  offset,
  rowsOf,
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

/**
 * The Timeline screen: one alert's minutes down a rail, with the changes
 * made on the left and each service's health on the right, then every event
 * in a log.
 */
export function TimelineScreen({
  start,
  onPick,
}: {
  /** The moment Replay is at, whose alert the timeline opens on. */
  start?: ReplayStart | undefined;
  /** Moves Replay to the alert picked here, so the map shows the same one. */
  onPick: (start: ReplayStart) => void;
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
}: {
  replay: Replay;
  changes: Change[];
  gaps: Gap[];
  start: ReplayStart | undefined;
  onPick: (start: ReplayStart) => void;
}) {
  const alerts = [...replay.alerts].sort((a, b) => ms(b.fired_at) - ms(a.fired_at));
  const [picked, setPicked] = useState(() => {
    const opening = start && openingAlert(alerts, start);
    return opening ? keyOf(opening) : alerts[0] ? keyOf(alerts[0]) : '';
  });
  const alert = alerts.find((a) => keyOf(a) === picked) ?? alerts[0];
  const causesState = useCauses(alert?.id);
  const causes = causesState.state === 'loaded' ? causesState.causes : [];

  if (alert === undefined) {
    return (
      <Message>
        Nothing alerted in this window. The timeline follows an alert, so it fills in when one
        fires.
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
      <Strip alert={alert} causes={causes} />
      <Rail
        key={keyOf(alert)}
        replay={replay}
        changes={changes}
        gaps={gaps}
        alert={alert}
        causes={causes}
      />
    </div>
  );
}

/** The alert, how long it has fired or when it resolved, and its top 3 causes. */
function Strip({ alert, causes }: { alert: Alert; causes: readonly Cause[] }) {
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
        {causes.slice(0, 3).map((c, i) => (
          <li
            key={c.change_set_id}
            className="border-card-line rounded-sm border px-2 font-mono text-[12px] tabular-nums"
          >
            <span className="text-accent">#{i + 1}</span>{' '}
            <span className="inline-block max-w-56 truncate align-bottom">
              {headline(c.changes)?.summary}
            </span>{' '}
            · <span aria-label={`${String(c.score)} points`}>{c.score}</span>
          </li>
        ))}
      </ol>
    </section>
  );
}

const SEGMENT: Record<Segment['status'], string> = {
  healthy: 'bg-healthy-bg border-healthy text-healthy',
  affected: 'bg-affected-bg border-lane-affected text-affected',
  failing: 'bg-failing-bg border-lane-failing text-failing',
};

function Rail({
  replay,
  changes,
  gaps,
  alert,
  causes,
}: {
  replay: Replay;
  changes: Change[];
  gaps: Gap[];
  alert: Alert;
  causes: readonly Cause[];
}) {
  const [unfolded, setUnfolded] = useState(false);
  const [now] = useState(() => Date.now());
  const t0 = ms(alert.fired_at);
  const tight = timelineSpan(replay, alert, causes);
  const span: Span = unfolded ? { ...tight, from: ms(replay.start) } : tight;
  const folded = unfolded ? 0 : foldedCount(changes, span);
  const y = (t: number) => PAD + ((t - span.from) / 60_000) * PX;
  const height = y(span.to) + PAD;

  const rows = rowsOf(changes, causes, span);
  const tops = stack(
    rows.map((r) => y(r.at) - ROW / 2),
    ROW,
  );
  const allColumns = columnsOf(replay, span);
  const columns = allColumns.slice(0, MAX_COLUMNS);
  const lines = alertLines(replay, alert, span);
  const offline = gapsIn(gaps, span, now);
  // Ticks fall on whole minutes from the alert, so each reads T−3m, T0, T+2m.
  const minutes: number[] = [];
  for (let k = Math.ceil((span.from - t0) / 60_000); t0 + k * 60_000 <= span.to; k++) {
    minutes.push(t0 + k * 60_000);
  }
  const top = causes[0];
  // The evidence card sits under T0 when the rail has room for it there.
  const cardTop = y(t0) + 30;
  const cardFits = height - cardTop > 230 && !rows.some((r) => r.at > t0);

  return (
    <>
      <Panel
        title="What we changed, what it did"
        label="What we changed, what it did"
        info="Time runs down. Changes on the left, each service's health on the right."
        body="min-w-0 pb-3"
      >
        {(folded > 0 || unfolded) && (
          <button
            type="button"
            onClick={() => {
              setUnfolded(!unfolded);
            }}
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
            className="relative grid min-w-[900px] px-3"
            style={{
              gridTemplateColumns: `minmax(320px,1fr) 104px ${String(Math.max(1, columns.length) * 104)}px`,
            }}
          >
            <div className="text-t3 flex h-9 items-center justify-end text-right font-mono text-[12px]">
              changes
            </div>
            <div className="text-t3 flex h-9 items-center justify-center text-center font-mono text-[12px]">
              time · T
            </div>
            <div
              className="text-t3 grid h-9 items-center gap-1.5 pl-2 font-mono text-[12px]"
              style={{
                gridTemplateColumns: `repeat(${String(Math.max(1, columns.length))}, minmax(0,1fr))`,
              }}
            >
              {columns.map((c) => (
                <span key={c.id} title={c.name} className="truncate">
                  {c.name}
                </span>
              ))}
            </div>

            <div className="relative" style={{ height }}>
              {rows.map((r, i) => (
                <div
                  key={r.id}
                  className="absolute right-2.5 left-0 flex items-center justify-end gap-2 whitespace-nowrap"
                  style={{ top: tops[i], height: ROW }}
                >
                  <span className="min-w-0 truncate">
                    {r.title} <span className="text-t3 font-mono text-[12px]">{r.actor}</span>
                  </span>
                  <span className="border-card-line text-t2 rounded-sm border px-1.5 font-mono text-[11px]">
                    {r.sources}
                  </span>
                  <span className="text-accent w-6 text-right font-mono text-[12px]">
                    {r.rank === undefined ? '' : `#${String(r.rank)}`}
                  </span>
                  <span aria-hidden="true" className="bg-accent h-0.5 w-3.5" />
                </div>
              ))}
              {offline.map((g) => (
                <div
                  key={`${g.cluster}${String(g.from)}`}
                  className="bg-affected-bg text-affected absolute left-0 max-w-80 rounded-sm px-2.5 py-1 text-[12px]"
                  style={{ top: y(g.from) + 4 }}
                >
                  {g.cluster} agent offline {clock.format(g.from)}–{clock.format(g.to)}. Changes
                  from then may have arrived late.
                </div>
              ))}
              {top && cardFits && (
                <div className="absolute right-2.5 w-[min(100%,440px)]" style={{ top: cardTop }}>
                  <LookHere cause={top} next={causes[1]?.score} replay={replay} />
                </div>
              )}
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
              {rows.map((r) => (
                <div
                  key={r.id}
                  aria-hidden="true"
                  className={`absolute right-0 left-2 border-t border-dashed ${r.rank === undefined ? 'border-accent/30' : 'border-accent/70'}`}
                  style={{ top: y(r.at) }}
                />
              ))}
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
                      return (
                        <div
                          key={s.from}
                          role="listitem"
                          className={`absolute inset-x-0 overflow-hidden rounded-sm border-l-[3px] px-1.5 py-1 text-[11px] leading-tight ${SEGMENT[s.status]}`}
                          style={{ top: y(s.from), height: h }}
                          title={`${s.text}, from ${clock.format(s.from)}`}
                        >
                          {h > 18 && (
                            <>
                              {s.status === 'healthy' ? 'healthy' : s.text}
                              {h > 40 && (
                                <span className="block font-mono opacity-85">
                                  {clock.format(s.from)}
                                </span>
                              )}
                            </>
                          )}
                        </div>
                      );
                    })}
                  </div>
                ))}
              </div>
            </div>

            <div className="pointer-events-none absolute inset-x-3 z-[2]" style={{ top: 36 }}>
              {lines.map((l) => (
                <div
                  key={`${l.label}${String(l.at)}`}
                  className="absolute inset-x-0"
                  style={{ top: y(l.at) }}
                >
                  <div
                    className={`border-lane-failing border-t ${l.current ? 'border-t-2' : 'border-dashed'}`}
                  />
                  <span className="text-failing absolute left-0 text-[12px] font-semibold">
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
      {top && !cardFits && <LookHere cause={top} next={causes[1]?.score} replay={replay} />}
      <Log replay={replay} changes={changes} gaps={gaps} span={span} t0={t0} />
    </>
  );
}

/** The top cause's evidence: what it changed, when, by whom, its points, and its diff. */
function LookHere({
  cause,
  next,
  replay,
}: {
  cause: Cause;
  next: number | undefined;
  replay: Replay;
}) {
  const head = headline(cause.changes);
  if (head === undefined) return null;
  const after = troubleAfter(cause, replay);
  const diff = diffLines(head.diff);
  return (
    <section
      aria-label="Look here first"
      className="bg-surface border-card-line rounded-md border px-3 py-2.5"
    >
      <div className="flex items-baseline gap-2">
        <span className="text-accent font-mono">#1</span>
        <strong className="font-semibold">Look here first</strong>
        <span className="text-t3 ml-auto font-mono text-[12px]">
          {cause.score} pts{next === undefined ? '' : ` · next ${String(next)}`}
        </span>
      </div>
      <p className="m-0 mt-1">{head.summary}</p>
      <p className="text-t3 m-0 text-[12px]">
        {sourceLabels[head.source]} · {clock.format(ms(head.occurred_at))} · {head.actor}
        {after !== undefined &&
          ` · ${head.service ?? 'its service'} unhealthy ${offset(ms(head.occurred_at) + after, ms(head.occurred_at)).replace('T+', '')} later`}
      </p>
      {cause.reasons.length > 0 && (
        <p className="text-t2 m-0 mt-1 font-mono text-[12px]">
          {cause.reasons
            .map((r) => `${r.points > 0 ? '+' : ''}${String(r.points)} ${r.text}`)
            .join('  ·  ')}
        </p>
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
    </section>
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
} as const;

type Filter = keyof typeof FILTERS;

/** Every event in the stretch, oldest first, as log lines. */
function Log({
  replay,
  changes,
  gaps,
  span,
  t0,
}: {
  replay: Replay;
  changes: Change[];
  gaps: Gap[];
  span: Span;
  t0: number;
}) {
  const [filter, setFilter] = useState<Filter>('all');
  const lines = logOf(replay, changes, gaps, span).filter((l) => FILTERS[filter](l.kind));
  return (
    <Panel
      title="Event log"
      label="Event log"
      info="Oldest first, newest last."
      actions={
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
      }
      body="overflow-x-auto px-3 pb-3"
    >
      <ol className="m-0 list-none p-0 font-mono text-[12px] leading-6 tabular-nums">
        {lines.map((l, i) => (
          <li
            key={i}
            className={`grid grid-cols-[76px_80px_96px_220px_1fr] gap-3 whitespace-nowrap ${LOG_COLOUR[l.kind]}`}
          >
            <span className="text-t3">{seconds.format(l.at)}</span>
            <span className="text-t3">{offset(l.at, t0)}</span>
            <span>{l.source}</span>
            <span className="truncate">{l.object}</span>
            <span>{l.text}</span>
          </li>
        ))}
        {lines.length === 0 && <li className="text-t3">Nothing of this kind in the stretch.</li>}
      </ol>
    </Panel>
  );
}
