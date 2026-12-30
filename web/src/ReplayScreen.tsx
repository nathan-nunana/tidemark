import { type ReactNode, useEffect, useId, useState } from 'react';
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
  useCauses,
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

/** Map geometry in pixels: cards in columns, read left to right. */
const CARD_W = 168;
const CARD_H = 64;
const COLUMN_W = CARD_W + 72;
const ROW_H = CARD_H + 20;
const PAD = 24;
/** Room above the first row for the column headings. */
const TOP = 52;

const n = (v: number) => String(Math.round(v));

/**
 * A link's path, in right angles: out of one card's side, along the gap
 * between columns, and into the other card's side. A link to the next
 * column turns once, halfway across the gap. One that skips columns runs
 * along the gap between rows, so it never passes behind a card it doesn't
 * join. Any other link runs round the left side.
 */
function linkPath(
  a: MapService,
  b: MapService,
  x: (s: MapService) => number,
  y: (s: MapService) => number,
): string {
  const y1 = y(a) + CARD_H / 2;
  const y2 = y(b) + CARD_H / 2;
  const x2 = x(b) - 2;
  const turn = (COLUMN_W - CARD_W) / 2;
  if (b.column <= a.column) {
    const x1 = x(a);
    const side = Math.min(x1, x2) - turn;
    return `M ${n(x1)} ${n(y1)} H ${n(side)} V ${n(y2)} H ${n(x2)}`;
  }
  const x1 = x(a) + CARD_W;
  if (b.column === a.column + 1) {
    return `M ${n(x1)} ${n(y1)} H ${n(x1 + turn)} V ${n(y2)} H ${n(x2)}`;
  }
  const gap = (ROW_H - CARD_H) / 2;
  const lane = y2 >= y1 ? y(a) + CARD_H + gap : y(a) - gap;
  return `M ${n(x1)} ${n(y1)} H ${n(x1 + turn)} V ${n(lane)} H ${n(x2 - turn)} V ${n(y2)} H ${n(x2)}`;
}

/** How a link is drawn: grey, teal when it touches the selected card, or
 * amber or red when neither end is healthy. */
type Tone = 'edge' | 'selected' | 'affected' | 'failing';
const TONES: readonly Tone[] = ['edge', 'selected', 'affected', 'failing'];
const TONE_COLOR: Record<Tone, string> = {
  edge: 'var(--color-edge)',
  selected: 'var(--color-accent)',
  affected: 'var(--color-affected)',
  failing: 'var(--color-failing)',
};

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
  const firing = alertAt(replay, t);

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
        <div className="flex min-h-0 min-w-0 flex-col gap-2.5">
          {firing?.id !== undefined && (
            <LikelyCauses replay={replay} alertId={firing.id} onSelect={setSelected} />
          )}
          {node && (
            <ThenAndNow replay={replay} changes={changes} node={node} t={t} health={health} />
          )}
        </div>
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
  // Marker ids go in url(#…), where useId's punctuation doesn't parse.
  const markers = `map${useId().replace(/[^\w-]/g, '')}`;
  const byId = new Map(replay.services.map((s) => [s.id, s]));
  const status = (s: MapService) => statusAt(replay, s, t);
  const recent = (s: MapService) =>
    changes.find((c) => {
      const at = ms(c.occurred_at);
      return at <= t && t - at < RECENT_MS && nodeFor(replay, c)?.id === s.id;
    });
  // Without anything outside the cluster, its column isn't drawn.
  const first = replay.services.some((s) => s.column === 0) ? 0 : 1;
  const columns = Math.max(first, ...replay.services.map((s) => s.column)) - first + 1;
  const rows = Math.max(1, ...replay.services.map((s) => s.row + 1));
  const x = (s: MapService) => PAD + (s.column - first) * COLUMN_W;
  const y = (s: MapService) => TOP + s.row * ROW_H;
  const width = PAD * 2 + (columns - 1) * COLUMN_W + CARD_W;
  const height = TOP + rows * ROW_H - (ROW_H - CARD_H) + PAD;
  const arrow = (tone: Tone) => `url(#${markers}-${tone})`;

  return (
    <section aria-label="Service map" className="bg-panel min-w-0 overflow-auto rounded-2xl">
      <div
        className="relative mx-auto min-h-[370px]"
        style={{ width: `${String(width)}px`, height: `${String(height)}px` }}
      >
        {first === 0 && (
          <div
            className="text-secondary text-t3 absolute top-4"
            style={{ left: `${String(PAD)}px` }}
          >
            Outside the cluster
          </div>
        )}
        <div
          className="text-secondary text-t3 absolute top-4"
          style={{ left: `${String(PAD + (1 - first) * COLUMN_W)}px` }}
        >
          Kubernetes
        </div>
        <svg
          aria-hidden="true"
          width={width}
          height={height}
          className="absolute inset-0 overflow-visible"
        >
          <defs>
            {TONES.map((tone) => (
              <marker
                key={tone}
                id={`${markers}-${tone}`}
                viewBox="0 0 10 10"
                refX="9"
                refY="5"
                markerWidth="7"
                markerHeight="7"
                orient="auto"
              >
                <path d="M0,1 L9,5 L0,9 z" fill={TONE_COLOR[tone]} />
              </marker>
            ))}
          </defs>
          {replay.links.map(([from, to]) => {
            const a = byId.get(from);
            const b = byId.get(to);
            if (!a || !b) return null;
            const states = [status(a).status, status(b).status];
            const tone: Tone = !states.includes('healthy')
              ? states.every((s) => s === 'failing')
                ? 'failing'
                : 'affected'
              : from === selected || to === selected
                ? 'selected'
                : 'edge';
            const y1 = y(a) + CARD_H / 2;
            const d = linkPath(a, b, x, y);
            const x1 = b.column > a.column ? x(a) + CARD_W : x(a);
            const unhealthy = tone === 'failing' || tone === 'affected';
            return (
              <g key={`${from}-${to}`}>
                <path
                  d={d}
                  fill="none"
                  stroke={TONE_COLOR[tone]}
                  strokeWidth={tone === 'edge' ? 1.5 : 2}
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  strokeDasharray={unhealthy ? '6 6' : undefined}
                  className={
                    unhealthy ? 'motion-safe:animate-[flow_0.9s_linear_infinite]' : undefined
                  }
                  markerEnd={arrow(tone)}
                />
                <circle cx={x1} cy={y1} r={3} fill={TONE_COLOR[tone]} />
              </g>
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
              style={{
                left: `${String(x(s))}px`,
                top: `${String(y(s))}px`,
                width: `${String(CARD_W)}px`,
                height: `${String(CARD_H)}px`,
              }}
              className="bg-surface hover:border-accent aria-pressed:border-accent absolute flex flex-col overflow-hidden rounded-[11px] border-[1.5px] border-transparent px-2.5 py-1.5 text-left"
            >
              <span className="truncate leading-tight font-semibold">{s.name}</span>
              {/* Two lines at most, so cards keep their size; the panel has it all. */}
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

/** The top causes the server ranked for the alert firing now, with why. */
function LikelyCauses({
  replay,
  alertId,
  onSelect,
}: {
  replay: Replay;
  alertId: number;
  onSelect: (id: string) => void;
}) {
  const causes = useCauses(alertId);
  let body: ReactNode;
  if (causes.state === 'loading') {
    body = <p className="text-t3 m-0">Ranking the changes before the alert</p>;
  } else if (causes.state === 'failed') {
    body = <p className="text-t3 m-0">Could not rank the changes: {causes.reason}</p>;
  } else if (causes.causes.length === 0) {
    body = <p className="text-t3 m-0">No changes you can see came before the alert.</p>;
  } else {
    body = (
      <ol className="m-0 flex list-none flex-col gap-1.5 p-0">
        {causes.causes.slice(0, 3).map((cause, index) => {
          const last = cause.changes[cause.changes.length - 1] ?? cause.changes[0];
          const node = last ? nodeFor(replay, last) : undefined;
          return (
            <li key={cause.change_set_id}>
              <button
                type="button"
                disabled={!node}
                onClick={() => {
                  if (node) onSelect(node.id);
                }}
                className="bg-surface enabled:hover:bg-hover flex w-full gap-2.5 rounded-[11px] px-3 py-2 text-left"
              >
                <span className="text-accent font-semibold tabular-nums">{index + 1}</span>
                <span className="flex min-w-0 flex-col gap-1">
                  <span className="leading-tight font-semibold">{last?.summary}</span>
                  <span className="text-secondary text-t2 flex flex-col leading-snug">
                    {cause.reasons.map((reason) => (
                      <span key={reason.rule}>
                        <span className="text-t3 inline-block w-7 tabular-nums">
                          {reason.points > 0 ? '+' : ''}
                          {reason.points}
                        </span>
                        {reason.text}
                      </span>
                    ))}
                  </span>
                  {cause.late && (
                    <span className="text-secondary text-t3">
                      Arrived after the alert fired, so a ranking at the time would have missed it
                    </span>
                  )}
                </span>
              </button>
            </li>
          );
        })}
      </ol>
    );
  }
  return (
    <section
      aria-label="Likely causes"
      className="bg-panel flex max-h-[60%] min-h-0 shrink-0 flex-col gap-2 overflow-auto rounded-2xl px-4 py-3.5"
    >
      <h3 className="text-title m-0 leading-tight font-semibold">Likely causes</h3>
      {body}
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
      className="bg-panel flex min-h-0 min-w-0 flex-1 flex-col gap-4 overflow-auto rounded-2xl px-4 py-3.5"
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
