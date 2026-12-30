import { type ReactNode, useEffect, useState } from 'react';
import { type Change, type Gap, describeGap, formatClock, groupChangeSets } from './changes.ts';
import {
  type HealthStatus,
  type MapService,
  type Replay,
  alertAt,
  diffLines,
  ms,
  nodeFor,
  statusAt,
  useReplay,
} from './replay.ts';

/** Where "Replay from here" on the Changes screen opens the replay. */
export interface ReplayStart {
  at: string;
  change?: Change;
}

/** Incident time per playback tick: 30 minutes play in 30 seconds. */
const TICK_MS = 100;
const STEP_MS = 6000;
/** A node shows a change in teal for this long after it lands. */
const RECENT_MS = 3 * 60 * 1000;

const COLUMN_X = ['16%', '51%', '83.5%'];
/** Vertical position of a row on a map with `rows` rows. */
const rowY = (row: number, rows: number) => 12 + ((row + 0.5) * 88) / rows;
/** The demo's map has four rows; a bigger map grows. */
const mapRows = (replay: Replay) => Math.max(4, ...replay.services.map((s) => s.row + 1));

const statusText: Record<HealthStatus, string> = {
  healthy: 'text-t3',
  affected: 'text-affected',
  failing: 'text-failing',
};

const clock = (t: number) => formatClock(new Date(t).toISOString());

export function ReplayScreen({ start }: { start?: ReplayStart | undefined }) {
  const replay = useReplay();

  switch (replay.state) {
    case 'loading':
      return <Message>Loading the replay</Message>;
    case 'unavailable':
      return <Message>{capitalise(replay.reason)}.</Message>;
    case 'failed':
      return (
        <Message>
          <span className="text-failing">Could not load the replay: {replay.reason}</span>
        </Message>
      );
    case 'loaded':
      return (
        <Replayer
          replay={replay.replay}
          changes={replay.changes}
          gaps={replay.gaps}
          health={replay.health}
          start={start}
        />
      );
  }
}

const capitalise = (text: string) => text.charAt(0).toUpperCase() + text.slice(1);

function Message({ children }: { children: ReactNode }) {
  return (
    <div className="bg-panel text-t3 flex h-full items-center justify-center rounded-2xl p-6">
      {children}
    </div>
  );
}

function Replayer({
  replay,
  changes,
  gaps,
  health,
  start,
}: {
  replay: Replay;
  changes: Change[];
  gaps: Gap[];
  /** False when only changes are known, outside the demo. */
  health: boolean;
  start: ReplayStart | undefined;
}) {
  const begin = ms(replay.start);
  const end = ms(replay.end);
  const startNode = start?.change ? nodeFor(replay, start.change) : undefined;
  // The demo starts before the incident; real changes start at the present.
  const [t, setT] = useState(() =>
    start ? Math.min(end, Math.max(begin, ms(start.at))) : health ? begin : end,
  );
  const [playing, setPlaying] = useState(false);
  const [selected, setSelected] = useState(
    () => startNode?.id ?? replay.alerts[0]?.service ?? replay.services[0]?.id ?? '',
  );
  const running = playing && t < end;

  useEffect(() => {
    if (!running) return;
    const timer = setInterval(() => {
      setT((now) => Math.min(end, now + STEP_MS));
    }, TICK_MS);
    return () => {
      clearInterval(timer);
    };
  }, [running, end]);

  const jump = (at: number, node?: string) => {
    setPlaying(false);
    setT(at);
    if (node !== undefined) setSelected(node);
  };

  const node = replay.services.find((s) => s.id === selected);

  return (
    <div className="flex h-full min-h-0 flex-col gap-2.5">
      <Banner replay={replay} t={t} health={health} changes={changes.length} />
      <div className="grid min-h-0 flex-1 grid-cols-[minmax(0,1fr)_310px] gap-2.5">
        <ServiceMap
          replay={replay}
          changes={changes}
          t={t}
          selected={selected}
          onSelect={setSelected}
        />
        {node && <ThenAndNow replay={replay} changes={changes} node={node} t={t} health={health} />}
      </div>
      <TimeSlider
        replay={replay}
        changes={changes}
        gaps={gaps}
        t={t}
        running={running}
        onPlay={() => {
          if (running) {
            setPlaying(false);
            return;
          }
          if (t >= end) setT(begin);
          setPlaying(true);
        }}
        onJump={jump}
      />
    </div>
  );
}

function Banner({
  replay,
  t,
  health,
  changes,
}: {
  replay: Replay;
  t: number;
  health: boolean;
  changes: number;
}) {
  const alert = alertAt(replay, t);
  const unhealthy = replay.services
    .map((s) => ({ service: s, ...statusAt(replay, s, t) }))
    .filter((s) => s.status !== 'healthy');

  let title: ReactNode;
  let detail: string;
  if (alert) {
    title = <span className="text-failing">{alert.title}</span>;
    detail = `Alert fired at ${formatClock(alert.fired_at)}`;
  } else if (unhealthy.length > 0) {
    title = (
      <span className="text-affected">
        {unhealthy.length === 1 ? '1 service' : `${String(unhealthy.length)} services`} not healthy
      </span>
    );
    detail = unhealthy.map((s) => `${s.service.name}: ${s.text}`).join(' · ');
  } else if (!health) {
    title = "Health isn't collected yet";
    detail = `${changes === 1 ? '1 change' : `${String(changes)} changes`} in the last 2 hours. Start the server with --demo to see a replay with health.`;
  } else {
    title = 'All services are healthy';
    detail = t === ms(replay.start) ? 'Press Play or drag the slider' : `At ${clock(t)}`;
  }

  return (
    <div className="bg-panel flex min-h-[54px] flex-col justify-center rounded-2xl px-5 py-2.5">
      <h2 aria-live="polite" className="text-title m-0 leading-tight font-semibold">
        {title}
      </h2>
      <div className="text-t2">{detail}</div>
    </div>
  );
}

function ServiceMap({
  replay,
  changes,
  t,
  selected,
  onSelect,
}: {
  replay: Replay;
  changes: Change[];
  t: number;
  selected: string;
  onSelect: (id: string) => void;
}) {
  const byId = new Map(replay.services.map((s) => [s.id, s]));
  const rows = mapRows(replay);
  const status = (s: MapService) => statusAt(replay, s, t);
  const recent = (s: MapService) =>
    changes.find((c) => {
      const at = ms(c.occurred_at);
      return at <= t && t - at < RECENT_MS && nodeFor(replay, c)?.id === s.id;
    });

  return (
    <section aria-label="Service map" className="bg-panel min-w-0 overflow-auto rounded-2xl">
      <div
        className="relative h-full min-h-[370px] min-w-[600px]"
        style={{ minHeight: `${String(Math.max(370, rows * 84))}px` }}
      >
        <div className="text-secondary text-t3 absolute top-4 left-6">Outside the cluster</div>
        <div className="text-secondary text-t3 absolute top-4 left-[calc(35%+14px)]">
          Kubernetes
        </div>
        <svg
          aria-hidden="true"
          viewBox="0 0 100 100"
          preserveAspectRatio="none"
          className="absolute inset-0 h-full w-full"
        >
          {replay.links.map(([from, to]) => {
            const a = byId.get(from);
            const b = byId.get(to);
            if (!a || !b) return null;
            const states = [status(a).status, status(b).status];
            const tone = states.includes('healthy')
              ? undefined
              : states.every((s) => s === 'failing')
                ? 'var(--color-failing)'
                : 'var(--color-affected)';
            return (
              <line
                key={`${from}-${to}`}
                x1={parseFloat(COLUMN_X[a.column] ?? '0')}
                y1={rowY(a.row, rows)}
                x2={parseFloat(COLUMN_X[b.column] ?? '0')}
                y2={rowY(b.row, rows)}
                stroke={tone ?? 'var(--color-edge)'}
                strokeWidth={tone ? 2 : 1.25}
                strokeDasharray={tone ? '5 5' : undefined}
                vectorEffect="non-scaling-stroke"
              />
            );
          })}
        </svg>
        {replay.services.map((s) => {
          const now = status(s);
          const change = recent(s);
          return (
            <button
              key={s.id}
              type="button"
              aria-pressed={s.id === selected}
              title={change ? `${clock(ms(change.occurred_at))} ${change.summary}` : undefined}
              onClick={() => {
                onSelect(s.id);
              }}
              style={{ left: COLUMN_X[s.column], top: `${String(rowY(s.row, rows))}%` }}
              className="bg-surface hover:border-accent aria-pressed:border-accent absolute flex min-h-12 w-[152px] -translate-x-1/2 -translate-y-1/2 flex-col rounded-[11px] border-[1.5px] border-transparent px-2.5 py-1.5 text-left"
            >
              <span className="truncate leading-tight font-semibold">{s.name}</span>
              {/* Two lines at most, so nodes keep to their rows; the panel has it all. */}
              <span
                className={`text-secondary mt-0.5 line-clamp-2 leading-tight ${
                  now.status === 'healthy' && change ? 'text-accent' : statusText[now.status]
                }`}
              >
                {now.text}
              </span>
            </button>
          );
        })}
      </div>
    </section>
  );
}

function ThenAndNow({
  replay,
  changes,
  node,
  t,
  health,
}: {
  replay: Replay;
  changes: Change[];
  node: MapService;
  t: number;
  health: boolean;
}) {
  const end = ms(replay.end);
  const then = statusAt(replay, node, t);
  const now = statusAt(replay, node, end);
  const last = changes
    .filter((c) => ms(c.occurred_at) <= t && nodeFor(replay, c)?.id === node.id)
    .sort((a, b) => ms(b.occurred_at) - ms(a.occurred_at))[0];

  return (
    <aside
      aria-label="Then and now"
      className="bg-panel flex min-h-0 min-w-0 flex-col gap-4 overflow-auto rounded-2xl px-4 py-3.5"
    >
      <div>
        <h3 className="text-title m-0 leading-tight font-semibold">{node.name}</h3>
        <div className="text-t3">{node.kind}</div>
      </div>
      {health && (
        <table className="w-full border-separate border-spacing-0">
          <thead>
            <tr className="text-t3 text-left">
              <th scope="col" className="border-line w-[36%] border-b pr-2 pb-1.5 font-medium">
                State
              </th>
              <th scope="col" className="border-line w-[32%] border-b pr-2 pb-1.5 font-medium">
                At {clock(t)}
              </th>
              <th scope="col" className="border-line w-[32%] border-b pb-1.5 font-medium">
                Now, {clock(end)}
              </th>
            </tr>
          </thead>
          <tbody>
            <tr>
              <td className="border-line text-t2 border-b py-2 pr-2 align-top">Status</td>
              <td
                className={`border-line border-b py-2 pr-2 align-top font-semibold ${
                  then.status === 'healthy' ? '' : statusText[then.status]
                }`}
              >
                {then.text}
              </td>
              <td className="border-line border-b py-2 align-top">{now.text}</td>
            </tr>
          </tbody>
        </table>
      )}
      {last ? (
        <div className="flex flex-col gap-2">
          <div className="font-semibold">Changed at {formatClock(last.occurred_at)}</div>
          <div className="text-t2">{last.summary}</div>
          {diffLines(last.diff).length > 0 && (
            <div className="border-line bg-well rounded-[10px] border px-3 py-2.5 font-mono text-xs leading-relaxed break-all">
              {diffLines(last.diff).map((line, i) => (
                <div key={i} className={line.sign === '+' ? '' : 'text-t3'}>
                  {line.sign} {line.text}
                </div>
              ))}
            </div>
          )}
          <div className="text-t2 break-all">
            {last.actor === 'unknown' ? 'Who made it is unknown' : `By ${last.actor}`}
          </div>
        </div>
      ) : (
        <div className="text-t3">
          No changes to {node.name} up to {clock(t)}.
        </div>
      )}
    </aside>
  );
}

function TimeSlider({
  replay,
  changes,
  gaps,
  t,
  running,
  onPlay,
  onJump,
}: {
  replay: Replay;
  changes: Change[];
  gaps: Gap[];
  t: number;
  running: boolean;
  onPlay: () => void;
  onJump: (at: number, node?: string) => void;
}) {
  const begin = ms(replay.start);
  const end = ms(replay.end);
  const pct = (at: number) => `${String(((at - begin) / (end - begin)) * 100)}%`;
  const sets = groupChangeSets(changes);
  const latest = sets.find((s) => ms(s.startedAt) <= t);
  const lanes = replay.services.filter((s) => replay.health.some((h) => h.service === s.id));
  const ticks = [0, 1, 2, 3].map((i) => begin + ((end - begin) * i) / 3);

  return (
    <section aria-label="Time slider" className="bg-panel rounded-2xl pt-3 pr-6 pb-2.5 pl-4">
      <div className="flex flex-wrap items-center gap-x-3.5 gap-y-2">
        <button
          type="button"
          onClick={onPlay}
          className="bg-surface hover:bg-hover flex min-h-[30px] min-w-20 items-center justify-center gap-2 rounded-full px-3.5 font-semibold"
        >
          <svg
            aria-hidden="true"
            width="13"
            height="13"
            viewBox="0 0 24 24"
            fill="var(--color-accent)"
          >
            <path d={running ? 'M5 3h5v18H5zM14 3h5v18h-5z' : 'M6 3l15 9-15 9z'} />
          </svg>
          {running ? 'Pause' : 'Play'}
        </button>
        <div className="text-heading min-w-12 leading-none font-semibold tabular-nums">
          {clock(t)}
        </div>
        <div className="text-t2 flex-[1_1_200px]">
          {latest ? `Latest change: ${latest.title}` : 'No changes yet.'}
        </div>
      </div>

      <div className="mt-1.5 grid grid-cols-[96px_minmax(0,1fr)]">
        <div className="text-secondary text-t2 pt-6">
          <div className="h-[34px] leading-[34px]">Changes</div>
          {lanes.map((s) => (
            <div key={s.id} className="h-5 truncate leading-5">
              {s.name}
            </div>
          ))}
        </div>
        <div className="relative">
          <label htmlFor="replay-time" className="sr-only">
            Time in the incident
          </label>
          <input
            id="replay-time"
            type="range"
            min={begin}
            max={end}
            step={STEP_MS}
            value={t}
            aria-valuetext={clock(t)}
            onChange={(e) => {
              onJump(Number(e.target.value));
            }}
            className="accent-accent relative z-10 -ml-2.5 block h-6 w-[calc(100%+20px)] cursor-ew-resize"
          />
          <div className="h-[34px]" />
          {lanes.map((s) => (
            <Lane key={s.id} replay={replay} service={s} pct={pct} />
          ))}
          {gaps.map((gap) => {
            const from = Math.max(begin, ms(gap.from));
            const to = Math.min(end, gap.to === undefined ? end : ms(gap.to));
            const label = describeGap(gap);
            return (
              <div
                key={gap.cluster + gap.from}
                role="img"
                aria-label={label}
                title={label}
                style={{ left: pct(from), width: pct(begin + to - from) }}
                className="gap-hatch absolute top-6 h-[34px] rounded"
              />
            );
          })}
          <div
            className="bg-panel/60 pointer-events-none absolute top-6 right-0 bottom-5"
            style={{ left: pct(t) }}
          />
          {sets.map((set) => {
            const at = ms(set.startedAt);
            const first = set.events[0];
            const label = `${clock(at)} ${set.title}`;
            return (
              <button
                key={set.id}
                type="button"
                aria-label={label}
                title={label}
                onClick={() => {
                  onJump(at, first ? nodeFor(replay, first)?.id : undefined);
                }}
                style={{ left: pct(at) }}
                className="bg-tile hover:bg-hover absolute top-[26px] grid size-7 -translate-x-1/2 place-items-center rounded-full"
              >
                <span aria-hidden="true" className="bg-t2 size-2 rounded-full" />
              </button>
            );
          })}
          {replay.alerts.map((alert) => {
            const at = ms(alert.fired_at);
            const label = `${clock(at)} Alert: ${alert.title}`;
            return (
              <button
                key={alert.fired_at + alert.service}
                type="button"
                aria-label={label}
                title={label}
                onClick={() => {
                  onJump(at, alert.service);
                }}
                style={{ left: pct(at) }}
                className="bg-failing-bg text-failing absolute top-[26px] grid size-7 -translate-x-1/2 place-items-center rounded-full font-bold"
              >
                <span aria-hidden="true">!</span>
              </button>
            );
          })}
          <div
            className="bg-accent pointer-events-none absolute top-3.5 bottom-5 -ml-px w-0.5"
            style={{ left: pct(t) }}
          />
          <div className="text-secondary text-t3 flex h-5 justify-between leading-5 tabular-nums">
            {ticks.map((tick) => (
              <span key={tick}>{clock(tick)}</span>
            ))}
          </div>
        </div>
      </div>
    </section>
  );
}

const laneColor: Record<HealthStatus, string> = {
  healthy: 'bg-lane-ok',
  affected: 'bg-lane-affected',
  failing: 'bg-lane-failing',
};

function Lane({
  replay,
  service,
  pct,
}: {
  replay: Replay;
  service: MapService;
  pct: (at: number) => string;
}) {
  const spans = replay.health.filter((h) => h.service === service.id);
  const label = `${service.name}: ${spans
    .map((h) => `${h.text} from ${formatClock(h.from)} to ${formatClock(h.to)}`)
    .join(', ')}`;
  return (
    <div role="img" aria-label={label} title={label} className="relative h-5">
      <div className={`absolute top-2 right-0 left-0 h-1 rounded-sm ${laneColor.healthy}`} />
      {spans.map((h) => (
        <div
          key={h.from}
          className={`absolute top-2 h-1 rounded-sm ${laneColor[h.status]}`}
          style={{
            left: pct(ms(h.from)),
            width: `calc(${pct(ms(h.to))} - ${pct(ms(h.from))})`,
          }}
        />
      ))}
    </div>
  );
}
