import { type ReactNode, useEffect, useId, useState } from 'react';
import {
  type Change,
  type Gap,
  describeGap,
  formatClock,
  groupChangeSets,
  shortActor,
  sourceLabels,
} from './changes.ts';
import {
  type Alert,
  type Cause,
  type CausesState,
  type HealthStatus,
  type MapService,
  type Replay,
  alertAt,
  chainBetween,
  diffLines,
  incidentAt,
  ms,
  nodeFor,
  statusAt,
  upstreamOf,
  useCauses,
  useReplay,
} from './replay.ts';

/** Where "Replay from here" on the Changes screen opens the replay. */
export interface ReplayStart {
  at: string;
  change?: Change;
  /** The service to select, from a link to a moment. */
  node?: string;
}

/** Incident time per playback tick: 30 minutes play in 30 seconds. */
const TICK_MS = 100;
const STEP_MS = 6000;
/** A node shows a change in teal for this long after it lands. */
const RECENT_MS = 3 * 60 * 1000;

/** Map geometry in pixels: cards in columns, read left to right. Cards
 * widen or narrow with the panel, between these widths. */
const CARD_MIN = 136;
const CARD_MAX = 200;
const CARD_H = 68;
/** The gap between columns, where links turn. */
const GAP = 64;
const ROW_H = CARD_H + 24;
const PAD = 24;
/** Room above the first row for the column headings. */
const TOP = 52;

const n = (v: number) => String(Math.round(v));

interface Geometry {
  cardW: number;
  x: (s: MapService) => number;
  y: (s: MapService) => number;
}

/**
 * A link's path, in right angles, and where it starts. A link to the next
 * column leaves the right side and turns once, halfway across the gap. One
 * that skips columns runs along the gap between rows, so it never passes
 * behind a card it doesn't join. A link within a column runs down the
 * gap on the right, leaving and entering off-centre so it doesn't meet
 * the links that leave from the middle. A link back to an earlier column
 * runs round the left side.
 */
function linkPath(a: MapService, b: MapService, { cardW, x, y }: Geometry) {
  const turn = GAP / 2;
  if (b.column === a.column) {
    const down = b.row > a.row;
    const x1 = x(a) + cardW;
    const y1 = y(a) + CARD_H * (down ? 0.72 : 0.28);
    const y2 = y(b) + CARD_H * (down ? 0.28 : 0.72);
    const side = x1 + turn / 2;
    return { x1, y1, d: `M ${n(x1)} ${n(y1)} H ${n(side)} V ${n(y2)} H ${n(x(b) + cardW + 2)}` };
  }
  const y1 = y(a) + CARD_H / 2;
  const y2 = y(b) + CARD_H / 2;
  const x2 = x(b) - 2;
  if (b.column < a.column) {
    const x1 = x(a);
    const side = Math.min(x1, x2) - turn / 2;
    return { x1, y1, d: `M ${n(x1)} ${n(y1)} H ${n(side)} V ${n(y2)} H ${n(x2)}` };
  }
  const x1 = x(a) + cardW;
  if (b.column === a.column + 1) {
    return { x1, y1, d: `M ${n(x1)} ${n(y1)} H ${n(x1 + turn)} V ${n(y2)} H ${n(x2)}` };
  }
  const gap = (ROW_H - CARD_H) / 2;
  const lane = y2 >= y1 ? y(a) + CARD_H + gap : y(a) - gap;
  return {
    x1,
    y1,
    d: `M ${n(x1)} ${n(y1)} H ${n(x1 + turn)} V ${n(lane)} H ${n(x2 - turn)} V ${n(y2)} H ${n(x2)}`,
  };
}

/** Follows an element's width, so the map can fit the panel it's in. */
function useWidth(): [(el: HTMLElement | null) => void, number] {
  const [width, setWidth] = useState(0);
  const [el, setEl] = useState<HTMLElement | null>(null);
  useEffect(() => {
    // The observer reports the first size as soon as it starts watching.
    if (!el || typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(() => {
      setWidth(el.clientWidth);
    });
    observer.observe(el);
    return () => {
      observer.disconnect();
    };
  }, [el]);
  return [setEl, width];
}

/** How a link is drawn: grey, teal when it touches the selected card, or
 * amber or red when neither end is healthy. Later tones draw on top, so a
 * failure path is never hidden behind a selected link. */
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
  const within = (at: number) => Math.min(end, Math.max(begin, at));
  const startNode = start?.change ? nodeFor(replay, start.change) : undefined;
  const latestAlert = replay.alerts
    .filter((a) => ms(a.fired_at) <= end)
    .reduce<Alert | undefined>(
      (latest, a) => (latest && ms(latest.fired_at) > ms(a.fired_at) ? latest : a),
      undefined,
    );
  // Someone opening Replay was most likely paged, so it opens where the
  // latest alert fired, with its most likely cause. Without an alert, the
  // demo starts before the incident and real changes at the present.
  const [opening] = useState(() =>
    start
      ? within(ms(start.at))
      : latestAlert
        ? within(ms(latestAlert.fired_at))
        : health
          ? begin
          : end,
  );
  const [t, setT] = useState(opening);
  const [playing, setPlaying] = useState(false);
  /** Still at the moment Replay opened on, so Play starts from the beginning. */
  const [untouched, setUntouched] = useState(!start && opening !== begin);
  const [selected, setSelected] = useState(
    () =>
      startNode?.id ??
      replay.services.find((s) => s.id === start?.node)?.id ??
      latestAlert?.service ??
      replay.services[0]?.id ??
      '',
  );
  /** The change the panel shows, when one was picked rather than the latest. */
  const [focus, setFocus] = useState(start?.change?.id);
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

  const firing = alertAt(replay, t);
  const incident = incidentAt(replay, t);
  const causes = useCauses(incident?.id);
  const ranked = causes.state === 'loaded' ? causes.causes.slice(0, 3) : [];

  // When an alert starts firing, open its most likely cause, once. That
  // includes the alert Replay opens on, unless a link chose what to show.
  const firingKey = firing ? firing.fired_at + firing.service : undefined;
  const [opened, setOpened] = useState(start ? firingKey : undefined);
  const top = ranked[0]?.changes.at(-1);
  const topNode = top ? nodeFor(replay, top) : undefined;
  if (firingKey !== undefined && firingKey !== opened && top && topNode) {
    setOpened(firingKey);
    setSelected(topNode.id);
    setFocus(top.id);
  }

  const jump = (at: number, node?: string, change?: string) => {
    setPlaying(false);
    setUntouched(false);
    setT(at);
    if (node !== undefined) setSelected(node);
    setFocus(change);
  };
  const pick = (node: string, change?: string) => {
    // Picking by hand wins over opening the most likely cause.
    setOpened(firingKey);
    setUntouched(false);
    setSelected(node);
    setFocus(change);
  };

  const node = replay.services.find((s) => s.id === selected);

  return (
    <div className="flex h-full min-h-0 flex-col gap-2.5 max-md:h-auto">
      <Banner
        replay={replay}
        t={t}
        health={health}
        changes={changes}
        cause={firing ? ranked[0] : undefined}
        link={`?${new URLSearchParams({
          screen: 'replay',
          t: new Date(t).toISOString(),
          node: selected,
        }).toString()}`}
      />
      <div className="grid min-h-0 flex-1 grid-cols-[minmax(0,1fr)_360px] gap-2.5 max-md:flex-none max-md:grid-cols-1 xl:grid-cols-[minmax(0,1fr)_400px]">
        <ServiceMap
          replay={replay}
          changes={changes}
          t={t}
          selected={selected}
          alerted={firing?.service}
          onSelect={(id) => {
            pick(id);
          }}
        />
        <div
          className={`flex min-h-0 min-w-0 flex-col gap-2.5 md:grid ${
            incident
              ? 'md:grid-rows-[auto_minmax(0,auto)_minmax(6rem,1fr)]'
              : 'md:grid-rows-[minmax(0,1fr)]'
          }`}
        >
          {incident && (
            <LikelyCauses
              replay={replay}
              incident={incident}
              causes={causes}
              focus={focus}
              onPick={pick}
            />
          )}
          {node && (
            <ThenAndNow
              replay={replay}
              changes={changes}
              node={node}
              t={t}
              health={health}
              focus={focus}
              onPick={pick}
            />
          )}
        </div>
      </div>
      <TimeSlider
        replay={replay}
        changes={changes}
        gaps={gaps}
        t={t}
        ranked={ranked}
        firing={firing !== undefined}
        focus={focus}
        running={running}
        fromStart={untouched && !running}
        onPlay={() => {
          if (running) {
            setPlaying(false);
            return;
          }
          if (t >= end || untouched) setT(begin);
          setUntouched(false);
          setPlaying(true);
        }}
        onJump={jump}
      />
    </div>
  );
}

const count = (n: number, one: string, many: string) =>
  n === 1 ? `1 ${one}` : `${String(n)} ${many}`;

function Banner({
  replay,
  t,
  health,
  changes,
  cause,
  link,
}: {
  replay: Replay;
  t: number;
  health: boolean;
  changes: Change[];
  /** The firing alert's most likely cause, once ranked. */
  cause: Cause | undefined;
  /** The query string that opens this moment. */
  link: string;
}) {
  const [copied, setCopied] = useState<string>();
  const alert = alertAt(replay, t);
  const incident = incidentAt(replay, t);
  const unhealthy = replay.services
    .map((s) => ({ service: s, ...statusAt(replay, s, t) }))
    .filter((s) => s.status !== 'healthy');
  const failing = unhealthy.some((s) => s.status === 'failing');

  let title: ReactNode;
  let detail: string;
  let answer: ReactNode;
  const likely = cause?.changes.at(-1);
  if (alert && likely) {
    const who = likely.actor === 'unknown' ? 'who is unknown' : `by ${shortActor(likely.actor)}`;
    answer = (
      <span title={likely.actor}>
        Most likely: {likely.summary}, at {formatClock(likely.occurred_at)}, {who}
      </span>
    );
  }
  if (alert) {
    title = <span className="text-failing">{alert.title}</span>;
    detail = `Alert fired at ${formatClock(alert.fired_at)}`;
    if (unhealthy.length > 0) {
      detail += `. ${count(unhealthy.length, 'service', 'services')} not healthy: ${unhealthy
        .map((s) => s.service.name)
        .join(', ')}`;
    }
  } else if (unhealthy.length > 0) {
    title = (
      <span className={failing ? 'text-failing' : 'text-affected'}>
        {count(unhealthy.length, 'service', 'services')} not healthy
      </span>
    );
    detail = unhealthy.map((s) => `${s.service.name}: ${s.text}`).join(' · ');
  } else if (incident?.resolved_at !== undefined && t >= ms(incident.resolved_at)) {
    const fired = ms(incident.fired_at);
    const resolved = ms(incident.resolved_at);
    const minutes = Math.max(1, Math.round((resolved - fired) / 60_000));
    const before = changes
      .filter((c) => ms(c.occurred_at) >= fired && ms(c.occurred_at) <= resolved)
      .sort((a, b) => ms(b.occurred_at) - ms(a.occurred_at))[0];
    title = `Resolved: ${incident.title}`;
    detail = `Fired at ${clock(fired)}, resolved at ${clock(resolved)}, ${count(minutes, 'minute', 'minutes')} later.`;
    if (before) {
      detail += ` Last change before it resolved: ${before.summary}, at ${formatClock(before.occurred_at)}.`;
    }
  } else if (!health) {
    title = "Health isn't collected yet";
    detail = `${count(changes.length, 'change', 'changes')} in the last 2 hours. Start the server with --demo to see a replay with health.`;
  } else {
    title = 'All services are healthy';
    detail = t === ms(replay.start) ? 'Press Play or drag the slider' : `At ${clock(t)}`;
  }

  return (
    <div className="bg-panel flex min-h-[54px] items-center gap-x-4 gap-y-2 rounded-2xl px-5 py-2.5 max-md:flex-col max-md:items-start max-md:px-4">
      <div className="min-w-0 flex-1">
        <h2 aria-live="polite" className="text-title m-0 leading-tight font-semibold">
          {title}
        </h2>
        {answer && <p className="m-0 mt-0.5 leading-snug font-semibold">{answer}</p>}
        <div className="text-t2">{detail}</div>
      </div>
      <button
        type="button"
        onClick={() => {
          const url = new URL(link, window.location.href).toString();
          void navigator.clipboard.writeText(url).then(
            () => {
              setCopied(link);
            },
            () => {
              setCopied(undefined);
            },
          );
        }}
        className="bg-surface hover:bg-hover text-secondary min-h-9 shrink-0 rounded-full px-3.5 font-semibold max-md:min-h-11"
      >
        <span aria-live="polite">
          {copied === link ? 'Link copied' : 'Copy link to this moment'}
        </span>
      </button>
    </div>
  );
}

const statusWord: Record<HealthStatus, string> = {
  healthy: '',
  affected: 'Affected',
  failing: 'Failing',
};

const cardBorder: Record<HealthStatus, string> = {
  healthy: 'border-transparent hover:border-edge',
  affected: 'border-affected',
  failing: 'border-failing',
};

function ServiceMap({
  replay,
  changes,
  t,
  selected,
  alerted,
  onSelect,
}: {
  replay: Replay;
  changes: Change[];
  t: number;
  selected: string;
  /** The service an alert firing now names, which the chain leads to. */
  alerted: string | undefined;
  onSelect: (id: string) => void;
}) {
  // Marker ids go in url(#…), where useId's punctuation doesn't parse.
  const markers = `map${useId().replace(/[^\w-]/g, '')}`;
  const [measure, available] = useWidth();
  const byId = new Map(replay.services.map((s) => [s.id, s]));
  const status = (s: MapService) => statusAt(replay, s, t);
  const recent = (s: MapService) =>
    changes
      .filter((c) => {
        const at = ms(c.occurred_at);
        return at <= t && t - at < RECENT_MS && nodeFor(replay, c)?.id === s.id;
      })
      .sort((a, b) => ms(b.occurred_at) - ms(a.occurred_at))[0];
  // Without anything outside the cluster, its column isn't drawn.
  const first = replay.services.some((s) => s.column === 0) ? 0 : 1;
  const columns = Math.max(first, ...replay.services.map((s) => s.column)) - first + 1;
  const rows = Math.max(1, ...replay.services.map((s) => s.row + 1));
  const fit = (available - PAD * 2 - (columns - 1) * GAP) / columns;
  const cardW = Math.round(Math.min(CARD_MAX, Math.max(CARD_MIN, available ? fit : CARD_MAX)));
  const columnW = cardW + GAP;
  const narrow = cardW < 176;
  const geometry: Geometry = {
    cardW,
    x: (s) => PAD + (s.column - first) * columnW,
    y: (s) => TOP + s.row * ROW_H,
  };
  const { x, y } = geometry;
  const width = PAD * 2 + (columns - 1) * columnW + cardW;
  const height = TOP + rows * ROW_H - (ROW_H - CARD_H) + PAD;
  const arrow = (tone: Tone) => `url(#${markers}-${tone})`;
  const chain =
    alerted === undefined ? new Set<string>() : chainBetween(replay.links, selected, alerted);

  const links = replay.links.flatMap(([from, to]) => {
    const a = byId.get(from);
    const b = byId.get(to);
    if (!a || !b) return [];
    const states = [status(a).status, status(b).status];
    const tone: Tone = !states.includes('healthy')
      ? states.every((s) => s === 'failing')
        ? 'failing'
        : 'affected'
      : from === selected || to === selected
        ? 'selected'
        : 'edge';
    const onChain = chain.has(`${from}>${to}`);
    return [{ from, to, tone, onChain, ...linkPath(a, b, geometry) }];
  });
  links.sort(
    (p, q) =>
      Number(p.onChain) - Number(q.onChain) || TONES.indexOf(p.tone) - TONES.indexOf(q.tone),
  );

  return (
    <section
      ref={measure}
      aria-label="Service map"
      className="bg-panel min-w-0 overflow-auto rounded-2xl max-md:max-h-[60dvh]"
    >
      <div
        className="relative mx-auto"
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
          style={{ left: `${String(PAD + (1 - first) * columnW)}px` }}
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
          {links.map((link) => {
            const unhealthy = link.tone === 'failing' || link.tone === 'affected';
            return (
              <g
                key={`${link.from}-${link.to}`}
                opacity={chain.size > 0 && !link.onChain ? 0.4 : 1}
              >
                <path
                  d={link.d}
                  fill="none"
                  stroke={TONE_COLOR[link.tone]}
                  strokeWidth={link.onChain ? 2.75 : link.tone === 'edge' ? 1.5 : 2}
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  strokeDasharray={unhealthy ? '6 6' : undefined}
                  className={
                    unhealthy ? 'motion-safe:animate-[flow_0.9s_linear_infinite]' : undefined
                  }
                  markerEnd={arrow(link.tone)}
                />
                <circle cx={link.x1} cy={link.y1} r={3} fill={TONE_COLOR[link.tone]} />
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
                width: `${String(cardW)}px`,
                height: `${String(CARD_H)}px`,
              }}
              className={`bg-surface aria-pressed:ring-accent aria-pressed:ring-offset-panel absolute flex flex-col rounded-[11px] border-2 px-2.5 py-1.5 text-left aria-pressed:ring-2 aria-pressed:ring-offset-2 ${cardBorder[now.status]}`}
            >
              <span className="flex min-w-0 items-baseline gap-1.5">
                <span className="truncate leading-tight font-semibold">{s.name}</span>
                {now.status !== 'healthy' && !narrow && (
                  <span
                    className={`text-secondary ml-auto shrink-0 font-semibold ${statusText[now.status]}`}
                  >
                    {statusWord[now.status]}
                  </span>
                )}
              </span>
              {/* Two lines at most, so cards keep their size; the panel has it all.
                  A narrow card puts the status word here, so the name keeps its room. */}
              <span
                className={`text-secondary mt-0.5 line-clamp-2 leading-tight ${
                  now.status === 'healthy' ? 'text-t2' : statusText[now.status]
                }`}
              >
                {now.status !== 'healthy' && narrow && (
                  <span className="font-semibold">{statusWord[now.status]}: </span>
                )}
                {now.text}
              </span>
              {change && (
                <span className="text-secondary bg-panel border-accent text-accent absolute -top-2.5 right-2 rounded-full border px-1.5 leading-4 font-semibold tabular-nums">
                  Changed {clock(ms(change.occurred_at))}
                </span>
              )}
            </button>
          );
        })}
      </div>
    </section>
  );
}

/** The top causes the server ranked for the latest alert, with why. They
 * stay after it resolves, so the story of the incident is still there. */
function LikelyCauses({
  replay,
  incident,
  causes,
  focus,
  onPick,
}: {
  replay: Replay;
  incident: Alert;
  causes: CausesState;
  focus: string | undefined;
  onPick: (node: string, change: string) => void;
}) {
  let body: ReactNode;
  let why: ReactNode;
  if (incident.id === undefined) {
    body = <p className="text-t3 m-0">This alert wasn't stored, so its causes can't be ranked.</p>;
  } else if (causes.state === 'loading') {
    body = <p className="text-t3 m-0">Ranking the changes before the alert</p>;
  } else if (causes.state === 'failed') {
    body = <p className="text-t3 m-0">Could not rank the changes: {causes.reason}</p>;
  } else if (causes.causes.length === 0) {
    body = <p className="text-t3 m-0">No changes you can see came before the alert.</p>;
  } else {
    const shown = causes.causes.slice(0, 3);
    // Reasons show for the cause picked, or the first when none is.
    const pickedIndex = shown.findIndex((c) => c.changes.at(-1)?.id === focus);
    const openIndex = Math.max(0, pickedIndex);
    const open = shown[openIndex];
    body = (
      <ol className="m-0 flex list-none flex-col gap-1 p-0">
        {shown.map((cause, index) => {
          const last = cause.changes.at(-1);
          const node = last ? nodeFor(replay, last) : undefined;
          const actor = last?.actor ?? 'unknown';
          return (
            <li key={cause.change_set_id}>
              <button
                type="button"
                disabled={!node}
                aria-pressed={index === openIndex}
                onClick={() => {
                  if (node && last) onPick(node.id, last.id);
                }}
                className="bg-surface enabled:hover:bg-hover aria-pressed:ring-accent flex w-full gap-2.5 rounded-[11px] px-3 py-1.5 text-left aria-pressed:ring-2"
              >
                <span className="text-accent font-semibold tabular-nums">{index + 1}</span>
                <span className="flex min-w-0 flex-1 flex-col">
                  <span
                    className={`${index === openIndex ? 'line-clamp-2' : 'truncate'} leading-tight font-semibold`}
                    title={last?.summary}
                  >
                    {last?.summary}
                  </span>
                  {last && index === openIndex && (
                    <span className="text-secondary text-t2 truncate tabular-nums" title={actor}>
                      {formatClock(last.occurred_at)} ·{' '}
                      {actor === 'unknown' ? 'who is unknown' : shortActor(actor)} ·{' '}
                      {sourceLabels[last.source]}
                    </span>
                  )}
                </span>
                <span className="text-secondary text-t2 shrink-0 tabular-nums">
                  {cause.score} pts
                </span>
              </button>
            </li>
          );
        })}
      </ol>
    );
    why = open && (
      <div className="text-secondary text-t2 min-h-0 overflow-auto leading-snug">
        <p className="text-t1 m-0 mb-1 font-semibold">
          Why cause {openIndex + 1} scored {open.score} points
        </p>
        {open.reasons.map((reason) => (
          <div key={reason.rule} className="flex gap-1">
            <span className="text-t3 w-8 shrink-0 tabular-nums">
              {reason.points > 0 ? '+' : ''}
              {reason.points}
            </span>
            <span className="min-w-0 break-words">{reason.text}</span>
          </div>
        ))}
        {open.late && (
          <p className="text-t3 m-0 mt-1">
            Arrived after the alert fired, so a ranking at the time would have missed it
          </p>
        )}
      </div>
    );
  }
  return (
    <section
      aria-label="Likely causes"
      className="bg-panel flex min-h-0 flex-col gap-2 rounded-2xl px-4 py-3.5 md:row-span-2 md:grid md:grid-rows-subgrid"
    >
      <div className="flex min-w-0 flex-col gap-2">
        <div>
          <h3 className="text-title m-0 leading-tight font-semibold">Likely causes</h3>
          <div className="text-secondary text-t3">
            Of “{incident.title}”, fired at {formatClock(incident.fired_at)}
            {incident.resolved_at === undefined
              ? ''
              : `, resolved at ${formatClock(incident.resolved_at)}`}
          </div>
        </div>
        {body}
      </div>
      {why}
    </section>
  );
}

function ThenAndNow({
  replay,
  changes,
  node,
  t,
  health,
  focus,
  onPick,
}: {
  replay: Replay;
  changes: Change[];
  node: MapService;
  t: number;
  health: boolean;
  focus: string | undefined;
  onPick: (node: string, change: string) => void;
}) {
  const end = ms(replay.end);
  const then = statusAt(replay, node, t);
  const now = statusAt(replay, node, end);
  const newest = (a: Change, b: Change) => ms(b.occurred_at) - ms(a.occurred_at);
  const picked = changes.find((c) => c.id === focus && nodeFor(replay, c)?.id === node.id);
  const last =
    picked ??
    changes
      .filter((c) => ms(c.occurred_at) <= t && nodeFor(replay, c)?.id === node.id)
      .sort(newest)[0];
  const upstream = upstreamOf(replay.links, node.id);
  const above = changes
    .filter((c) => ms(c.occurred_at) <= t)
    .flatMap((c) => {
      const at = nodeFor(replay, c);
      const path = at ? upstream.get(at.id) : undefined;
      return at && path ? [{ change: c, node: at, path }] : [];
    })
    .sort((a, b) => newest(a.change, b.change))
    .slice(0, 3);
  const names = new Map(replay.services.map((s) => [s.id, s.name]));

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
              <th scope="col" className="border-line w-[30%] border-b pr-2 pb-1.5 font-medium">
                State
              </th>
              <th scope="col" className="border-line w-[35%] border-b pr-2 pb-1.5 font-medium">
                At {clock(t)}
              </th>
              <th scope="col" className="border-line w-[35%] border-b pb-1.5 font-medium">
                Latest, {clock(end)}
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
              <td
                className={`border-line border-b py-2 align-top ${
                  now.status === 'healthy' ? '' : statusText[now.status]
                }`}
              >
                {now.text}
              </td>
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
                <div key={i}>
                  <span className="text-t3">{line.sign}</span> {line.text}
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
      {above.length > 0 && (
        <section aria-label="Upstream changes" className="flex flex-col gap-1.5">
          <h4 className="m-0 font-semibold">Upstream changes</h4>
          <ul className="m-0 flex list-none flex-col gap-1.5 p-0">
            {above.map(({ change, node: at, path }) => (
              <li key={change.id}>
                <button
                  type="button"
                  onClick={() => {
                    onPick(at.id, change.id);
                  }}
                  className="bg-surface hover:bg-hover flex w-full flex-col gap-0.5 rounded-[11px] px-3 py-2 text-left"
                >
                  <span className="leading-tight">
                    <span className="text-t2 tabular-nums">{formatClock(change.occurred_at)}</span>{' '}
                    {change.summary}
                  </span>
                  <span className="text-secondary text-t3">
                    {path.map((id) => names.get(id) ?? id).join(' → ')}
                  </span>
                </button>
              </li>
            ))}
          </ul>
        </section>
      )}
    </aside>
  );
}

/** Short source names that fit a timeline marker. */
const SOURCE_TAG: Record<Change['source'], string> = {
  kubernetes: 'K8s',
  cloudtrail: 'AWS',
  gitlab: 'GitLab',
  github: 'GitHub',
  terraform: 'TF',
  argocd: 'Argo',
  flux: 'Flux',
  helm: 'Helm',
};

/** Marker rows on the changes lane, so markers close in time don't overlap. */
const MARKER_ROW = 30;
const MARKER_ROWS = 4;

function TimeSlider({
  replay,
  changes,
  gaps,
  t,
  ranked,
  firing,
  focus,
  running,
  fromStart,
  onPlay,
  onJump,
}: {
  replay: Replay;
  changes: Change[];
  gaps: Gap[];
  t: number;
  /** The likely causes of the latest alert, best first. */
  ranked: Cause[];
  /** Whether an alert is firing at `t`. */
  firing: boolean;
  focus: string | undefined;
  running: boolean;
  /** Play starts from the beginning rather than from `t`. */
  fromStart: boolean;
  onPlay: () => void;
  onJump: (at: number, node?: string, change?: string) => void;
}) {
  const [measure, track] = useWidth();
  const begin = ms(replay.start);
  const end = ms(replay.end);
  const share = (at: number) => (at - begin) / (end - begin);
  const pct = (at: number) => `${String(share(at) * 100)}%`;
  const sets = groupChangeSets(changes);
  const latest = sets.find((s) => ms(s.startedAt) <= t);
  // While an alert fires, the newest change is often not the cause, so the
  // line by the clock names the most likely one instead.
  const topCause = firing ? ranked[0]?.changes.at(-1) : undefined;
  const lanes = replay.services.filter((s) => replay.health.some((h) => h.service === s.id));
  const ticks = [0, 1, 2, 3].map((i) => begin + ((end - begin) * i) / 3);
  const rank = new Map(ranked.map((cause, i) => [cause.change_set_id, i + 1]));

  // Oldest first, each marker takes the first row where it clears the last
  // one by its width. Positions are in pixels of the track.
  const lastInRow: number[] = [];
  const placed = [...sets].reverse().map((set) => {
    const at = ms(set.startedAt);
    const x = share(at) * track;
    const tag = set.sources.map((source) => SOURCE_TAG[source]).join('+');
    const width = 22 + tag.length * 7 + (rank.has(set.id) ? 12 : 0);
    let row = track === 0 ? 0 : lastInRow.findIndex((right) => x - width / 2 > right + 2);
    // With every row taken, the one that frees up first overlaps least.
    if (row === -1)
      row =
        lastInRow.length < MARKER_ROWS
          ? lastInRow.length
          : lastInRow.indexOf(Math.min(...lastInRow));
    lastInRow[row] = x + width / 2;
    return { set, at, tag, row };
  });
  const lane = Math.max(1, lastInRow.length) * MARKER_ROW + 4;

  return (
    <section
      aria-label="Time slider"
      className="bg-panel rounded-2xl pt-3 pr-6 pb-2.5 pl-4 max-md:pr-4 max-md:pl-3"
    >
      <div className="flex flex-wrap items-center gap-x-3.5 gap-y-2">
        <button
          type="button"
          onClick={onPlay}
          className="bg-surface hover:bg-hover flex min-h-9 min-w-20 items-center justify-center gap-2 rounded-full px-3.5 font-semibold max-md:min-h-11"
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
          {running ? 'Pause' : fromStart ? 'Play from start' : 'Play'}
        </button>
        <div className="text-heading min-w-12 leading-none font-semibold tabular-nums">
          {clock(t)}
        </div>
        <div className="text-t2 min-w-0 flex-[1_1_200px] truncate">
          {topCause
            ? `Top cause: ${topCause.summary}, at ${formatClock(topCause.occurred_at)}`
            : latest
              ? `Latest change: ${latest.title}`
              : 'No changes yet.'}
        </div>
        <Legend causes={ranked.length > 0} gaps={gaps.length > 0} lanes={lanes.length > 0} />
      </div>

      <div className="mt-1.5 grid grid-cols-[96px_minmax(0,1fr)] max-md:grid-cols-[76px_minmax(0,1fr)]">
        <div className="text-secondary text-t2 pt-6">
          <div style={{ height: `${String(lane)}px`, lineHeight: `${String(lane)}px` }}>
            Changes
          </div>
          {lanes.map((s) => (
            <div key={s.id} className="h-6 truncate pr-2 leading-6">
              {s.name}
            </div>
          ))}
        </div>
        <div ref={measure} className="relative">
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
          <div style={{ height: `${String(lane)}px` }} />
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
                style={{
                  left: pct(from),
                  width: pct(begin + to - from),
                  height: `${String(lane)}px`,
                }}
                className="gap-hatch absolute top-6 rounded"
              />
            );
          })}
          <div
            className="bg-panel/60 pointer-events-none absolute top-6 right-0 bottom-5"
            style={{ left: pct(t) }}
          />
          {placed.map(({ set, at, tag, row }) => {
            const first = set.events[0];
            const place = rank.get(set.id);
            const label = `${clock(at)} ${set.title}${
              place === undefined ? '' : `, likely cause ${String(place)}`
            }`;
            const focused = set.events.some((e) => e.id === focus);
            return (
              <button
                key={set.id}
                type="button"
                aria-label={label}
                aria-pressed={focused}
                title={label}
                onClick={() => {
                  onJump(at, first ? nodeFor(replay, first)?.id : undefined, first?.id);
                }}
                style={{ left: pct(at), top: `${String(26 + row * MARKER_ROW)}px` }}
                className={`text-secondary hover:bg-hover aria-pressed:bg-tint absolute flex h-6 -translate-x-1/2 items-center gap-1 rounded-full border px-2 leading-none font-semibold whitespace-nowrap ${
                  place === 1 ? 'border-accent bg-tile' : 'bg-tile border-transparent'
                }`}
              >
                {place !== undefined && <span className="text-accent tabular-nums">{place}</span>}
                <span className="text-t2">{tag}</span>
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
                className="bg-failing-bg text-failing text-secondary absolute top-[26px] flex h-6 -translate-x-1/2 items-center rounded-full px-2 leading-none font-semibold whitespace-nowrap"
              >
                Alert
              </button>
            );
          })}
          <div
            className="bg-accent pointer-events-none absolute top-3.5 bottom-5 -ml-px w-0.5"
            style={{ left: pct(t) }}
          />
          <div className="text-secondary text-t3 flex h-5 justify-between leading-5 tabular-nums">
            {ticks.map((tick, i) => (
              <span key={tick} className={i === 1 || i === 2 ? 'max-md:hidden' : undefined}>
                {clock(tick)}
              </span>
            ))}
          </div>
        </div>
      </div>
    </section>
  );
}

/** What the marks on the timeline mean, showing only those drawn. */
function Legend({ causes, gaps, lanes }: { causes: boolean; gaps: boolean; lanes: boolean }) {
  const item = 'flex items-center gap-1.5';
  return (
    <ul
      aria-label="Legend"
      className="text-secondary text-t2 m-0 flex list-none flex-wrap items-center gap-x-3 gap-y-1 p-0"
    >
      {causes && (
        <li className={item}>
          <span className="border-accent bg-tile text-accent rounded-full border px-1.5 leading-4 font-semibold">
            1
          </span>
          Likely cause, by rank
        </li>
      )}
      {lanes && (
        <>
          <li className={item}>
            <span className="bg-lane-failing h-2.5 w-4 rounded-sm" />
            Failing
          </li>
          <li className={item}>
            <span className="bg-lane-affected lane-hatch h-2.5 w-4 rounded-sm" />
            Affected
          </li>
        </>
      )}
      {gaps && (
        <li className={item}>
          <span className="gap-hatch h-2.5 w-4 rounded-sm" />
          Agent offline
        </li>
      )}
    </ul>
  );
}

const laneColor: Record<HealthStatus, string> = {
  healthy: 'bg-lane-ok',
  affected: 'bg-lane-affected lane-hatch',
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
    .map((h) => `${h.status}, ${h.text}, from ${formatClock(h.from)} to ${formatClock(h.to)}`)
    .join('; ')}`;
  return (
    <div role="img" aria-label={label} title={label} className="relative h-6">
      <div className={`absolute top-[11px] right-0 left-0 h-0.5 rounded-sm ${laneColor.healthy}`} />
      {spans.map((h) => (
        <div
          key={h.from}
          className={`text-secondary text-on-lane absolute top-1 h-4 overflow-hidden rounded-sm px-1 leading-4 font-semibold whitespace-nowrap ${laneColor[h.status]}`}
          style={{
            left: pct(ms(h.from)),
            width: `calc(${pct(ms(h.to))} - ${pct(ms(h.from))})`,
          }}
        >
          {h.text}
        </div>
      ))}
    </div>
  );
}
