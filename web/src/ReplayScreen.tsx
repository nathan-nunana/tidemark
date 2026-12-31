import { type ReactNode, type RefObject, useEffect, useId, useMemo, useRef, useState } from 'react';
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
  type ReplayEvent,
  type EventKind,
  type Replay,
  SHARED,
  alertAt,
  chainBetween,
  diffLines,
  eventsOf,
  fitWindow,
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

/** Incident time per playback tick at 1×: a minute plays in a second. */
const TICK_MS = 100;
const STEP_MS = 6000;
/** A node shows a change in teal for this long after it lands. */
const RECENT_MS = 3 * 60 * 1000;

/** Map geometry in pixels: cards in columns, read left to right. Cards
 * widen or narrow with the panel, between these widths. */
const CARD_MIN = 150;
const CARD_MAX = 210;
const CARD_H = 60;
/** The gap between columns, where links turn. */
const GAP = 64;
const ROW_H = CARD_H + 24;
const PAD = 24;
/** Room above the first row for the column headings. */
const TOP = 60;
/** An app's box: room for its name above its cards, and the space between boxes. */
const GROUP_HEAD = 44;
const GROUP_FOOT = 18;
const GROUP_GAP = 20;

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

/**
 * A link between two apps' boxes: a curve straight from one card to the
 * other, leaving the side that faces it and arriving at the other's. It
 * may cross a box on the way, which reads better than a detour round it.
 */
function crossPath(a: MapService, b: MapService, { cardW, x, y }: Geometry) {
  const down = y(b) > y(a);
  const x1 = x(a) + cardW / 2;
  const y1 = down ? y(a) + CARD_H : y(a);
  const x2 = x(b) + cardW / 2;
  const y2 = down ? y(b) - 2 : y(b) + CARD_H + 2;
  const bend = Math.max(40, Math.abs(y2 - y1) / 2) * (down ? 1 : -1);
  return {
    x1,
    y1,
    d: `M ${n(x1)} ${n(y1)} C ${n(x1)} ${n(y1 + bend)} ${n(x2)} ${n(y2 - bend)} ${n(x2)} ${n(y2)}`,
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
  return <div className="text-t3 flex h-full items-center justify-center p-6">{children}</div>;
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
  const events = useMemo(() => eventsOf(replay, changes), [replay, changes]);
  const fit = useMemo(() => fitWindow(replay, events), [replay, events]);
  /** The timeline shows the incident, or the whole window. */
  const [wide, setWide] = useState(false);
  const begin = wide ? ms(replay.start) : fit.from;
  const end = wide ? ms(replay.end) : fit.to;
  const within = (at: number) => Math.min(end, Math.max(begin, at));
  const startNode = start?.change ? nodeFor(replay, start.change) : undefined;
  const latestAlert = replay.alerts
    .filter((a) => ms(a.fired_at) <= ms(replay.end))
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
  const [speed, setSpeed] = useState(2);
  const frame = useRef<HTMLDivElement>(null);
  const [panelH, setPanelH] = usePanelHeight();
  /** Playback stops at each change, alert and health change, so none flies past. */
  const [stopAtEvents, setStopAtEvents] = useState(true);
  const marks = useMemo(
    () =>
      [
        ...new Set([
          ...groupChangeSets(changes).map((set) => ms(set.startedAt)),
          ...replay.alerts.map((a) => ms(a.fired_at)),
          ...replay.health.map((h) => ms(h.from)),
        ]),
      ]
        .filter((at) => at >= begin && at <= end)
        .sort((a, b) => a - b),
    [changes, replay, begin, end],
  );
  const now = useRef(t);
  useEffect(() => {
    now.current = t;
  }, [t]);

  useEffect(() => {
    if (!running) return;
    const timer = setInterval(() => {
      const from = now.current;
      const next = Math.min(end, from + STEP_MS * speed);
      const hit = stopAtEvents ? marks.find((at) => at > from && at <= next) : undefined;
      now.current = hit ?? next;
      setT(hit ?? next);
      if (hit !== undefined) setPlaying(false);
    }, TICK_MS);
    return () => {
      clearInterval(timer);
    };
  }, [running, end, speed, stopAtEvents, marks]);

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
  const causeNode = topNode?.id;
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
  const stepTo = (dir: 1 | -1) => {
    const at = dir > 0 ? marks.find((m) => m > t) : marks.findLast((m) => m < t);
    if (at !== undefined) jump(at);
  };
  const togglePlay = () => {
    if (running) {
      setPlaying(false);
      return;
    }
    if (t >= end || untouched) setT(begin);
    setUntouched(false);
    setPlaying(true);
  };

  return (
    <div ref={frame} className="flex h-full min-h-0 flex-col max-md:h-auto">
      <Shortcuts onPlay={togglePlay} onStep={stepTo} />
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
      <div className="grid min-h-0 flex-1 grid-cols-[minmax(0,1fr)_340px] max-md:flex-none max-md:grid-cols-1 xl:grid-cols-[minmax(0,1fr)_380px]">
        <ServiceMap
          replay={replay}
          changes={changes}
          t={t}
          selected={selected}
          alerted={firing?.service}
          cause={incident ? causeNode : undefined}
          events={events}
          onSelect={(id) => {
            pick(id);
          }}
        />
        <div className="bg-side border-line flex min-h-0 min-w-0 flex-col gap-3 overflow-auto border-l p-3 max-md:border-t max-md:border-l-0">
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
      <PanelHandle frame={frame} height={panelH} onResize={setPanelH} />
      <TimeSlider
        events={events}
        height={panelH}
        from={begin}
        to={end}
        wide={wide}
        canFit={fit.from !== ms(replay.start) || fit.to !== ms(replay.end)}
        onWide={(w) => {
          setWide(w);
          if (!w) setT((at) => Math.min(fit.to, Math.max(fit.from, at)));
        }}
        replay={replay}
        changes={changes}
        gaps={gaps}
        t={t}
        ranked={ranked}
        focus={focus}
        running={running}
        fromStart={untouched && !running}
        speed={speed}
        stopAtEvents={stopAtEvents}
        onSpeed={setSpeed}
        onStopAtEvents={setStopAtEvents}
        onStep={stepTo}
        onPlay={togglePlay}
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
    <div className="border-line flex min-h-[54px] items-center gap-x-4 gap-y-2 border-b px-4 py-2.5 max-md:flex-col max-md:items-start">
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
        className="bg-tile hover:bg-hover text-secondary min-h-8 shrink-0 rounded-lg px-3 font-semibold max-md:min-h-11"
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
  healthy: 'border-card-line hover:border-edge',
  affected: 'border-affected border-[1.5px]',
  failing: 'border-failing border-[1.5px]',
};

const tileTone: Record<HealthStatus, string> = {
  healthy: 'bg-tile stroke-t1',
  affected: 'bg-affected-bg stroke-affected',
  failing: 'bg-failing-bg stroke-failing',
};

/** An icon for a card, from what its kind names, on a 16 px grid. */
const KIND_ICONS: [RegExp, string][] = [
  [/security group|firewall/i, 'M8 2l5 2v4c0 3-2.2 5-5 6-2.8-1-5-3-5-6V4z'],
  [
    /rds|database|\bdb\b/i,
    'M3 4c0-2.7 10-2.7 10 0v8c0 2.7-10 2.7-10 0zM3 4c0 2.7 10 2.7 10 0M3 8c0 2.7 10 2.7 10 0',
  ],
  [/s3|bucket/i, 'M2.5 4h11l-1.5 9h-8zM2.5 4c0-1.3 11-1.3 11 0'],
  [/iam|role/i, 'M8 3a2.5 2.5 0 1 0 0 5a2.5 2.5 0 1 0 0-5M3 14c0-3 2.2-4.5 5-4.5s5 1.5 5 4.5'],
  [/cronjob|job/i, 'M8 2.5a5.5 5.5 0 1 0 0 11a5.5 5.5 0 1 0 0-11M8 5v3l2 1.5'],
  [/git(hub|lab)/i, 'M5 3v10M5 13a2 2 0 1 0 0 .1M11 5a2 2 0 1 0 0-.1M11 7c0 3-6 2-6 5'],
  [/argo|flux/i, 'M3 8a5 5 0 0 1 9-3l1-2v4H9M13 8a5 5 0 0 1-9 3l-1 2V9h4'],
  [/helm/i, 'M8 2v12M2 8h12M3.8 3.8l8.4 8.4M12.2 3.8l-8.4 8.4M8 5a3 3 0 1 0 0 6a3 3 0 1 0 0-6'],
  [/terraform/i, 'M2 4l4 2.3v4.6L2 8.6zM7 6.3l4-2.3v4.6l-4 2.3zM7 11.6l4-2.3v4.6l-4 2.3z'],
  [/alert/i, 'M8 2.5a4 4 0 0 0-4 4v2.5L3 11h10l-1-2V6.5a4 4 0 0 0-4-4zM6.5 13a1.5 1.5 0 0 0 3 0'],
  [
    /services file/i,
    'M6.5 9.5l3-3M5 8l-1.5 1.5a2.1 2.1 0 0 0 3 3L8 11M8 5l1.5-1.5a2.1 2.1 0 0 1 3 3L11 8',
  ],
  [/aws/i, 'M4.5 12.5a3 3 0 0 1 0-6a4 4 0 0 1 7.6-1A3.5 3.5 0 0 1 11.5 12.5z'],
];
const WORKLOAD_ICON = 'M8 2l5.5 3v6L8 14l-5.5-3V5zM2.5 5L8 8l5.5-3M8 8v6';
const kindIcon = (kind: string) =>
  KIND_ICONS.find(([test]) => test.test(kind))?.[1] ?? WORKLOAD_ICON;

/** The badge on an unhealthy card: a cross for failing, a bang for affected. */
const BADGE: Record<Exclude<HealthStatus, 'healthy'>, string> = {
  failing: 'M5.4 5.4l5.2 5.2M10.6 5.4l-5.2 5.2',
  affected: 'M8 4.6v3.8M8 11v.4',
};

/** A card pulses this long, in replay time, after something happens to it. */
const PULSE_MS = 60 * 1000;
const PULSE_TONE: Record<EventKind, string> = {
  change: 'text-accent',
  failing: 'text-failing',
  affected: 'text-affected',
  alert: 'text-failing',
  resolved: 'text-accent',
  recovered: 'text-accent',
};

/** Whether the reader asked for less motion; animations that SVG runs
 * itself don't follow the CSS media query, so they ask this. */
function useReducedMotion(): boolean {
  const query = '(prefers-reduced-motion: reduce)';
  const [reduced, setReduced] = useState(() => window.matchMedia(query).matches);
  useEffect(() => {
    const list = window.matchMedia(query);
    const onChange = () => {
      setReduced(list.matches);
    };
    list.addEventListener('change', onChange);
    return () => {
      list.removeEventListener('change', onChange);
    };
  }, []);
  return reduced;
}

const ZOOM_STEPS = [0.6, 0.75, 0.9, 1, 1.15, 1.3, 1.5];

function ServiceMap({
  replay,
  changes,
  t,
  selected,
  alerted,
  cause,
  events,
  onSelect,
}: {
  replay: Replay;
  changes: Change[];
  t: number;
  selected: string;
  /** The service an alert firing now names, which the chain leads to. */
  alerted: string | undefined;
  /** The node of the incident's most likely cause. */
  cause: string | undefined;
  events: ReplayEvent[];
  onSelect: (id: string) => void;
}) {
  const still = useReducedMotion();
  /** What just happened to each node, which makes its card pulse. */
  const touched = new Map(
    events.filter((e) => e.node && e.at <= t && t - e.at < PULSE_MS).map((e) => [e.node, e.kind]),
  );
  // Marker ids go in url(#…), where useId's punctuation doesn't parse.
  const markers = `map${useId().replace(/[^\w-]/g, '')}`;
  const [measure, available] = useWidth();
  /** 1 fits the map to the panel; the buttons step above and below it. */
  const [zoom, setZoom] = useState(1);
  /** The app the reader chose to look at; the others fade. */
  const [focusApp, setFocusApp] = useState<string>();
  /** Whether the list of what needs attention is open. */
  const [attention, setAttention] = useState(false);
  const scroller = useRef<HTMLDivElement | null>(null);
  const faded = (s: MapService | undefined) =>
    focusApp !== undefined && s !== undefined && s.project !== focusApp;
  const worstOf = (members: readonly MapService[]) =>
    members
      .map((m) => status(m).status)
      .reduce<HealthStatus>(
        (w, st) => (st === 'failing' || w === 'failing' ? 'failing' : st === 'affected' ? st : w),
        'healthy',
      );
  const byId = new Map(replay.services.map((s) => [s.id, s]));
  const status = (s: MapService) => statusAt(replay, s, t);
  const unhealthy = replay.services
    .filter((m) => !faded(m))
    .map((m) => ({ service: m, ...status(m) }))
    .filter((u) => u.status !== 'healthy');
  const recent = (s: MapService) =>
    changes
      .filter((c) => {
        const at = ms(c.occurred_at);
        return at <= t && t - at < RECENT_MS && nodeFor(replay, c)?.id === s.id;
      })
      .sort((a, b) => ms(b.occurred_at) - ms(a.occurred_at))[0];
  // Without anything outside the cluster, its column isn't drawn.
  const first = replay.services.some((s) => s.column === 0) ? 0 : 1;
  const last = Math.max(first, ...replay.services.map((s) => s.column));
  const columns = last - first + 1;
  // One band per app, stacked; without apps, one band and no box.
  const names = [...new Set(replay.services.flatMap((s) => (s.project ? [s.project] : [])))];
  const grouped = names.length > 0;
  // Apps linked to other apps come first, with trouble anywhere in the
  // window first among them, then the shared group they lean on, then apps
  // that stand alone, so links between apps stay short. The order holds
  // while the replay plays, so boxes don't move under the reader.
  const troubled = new Set(
    [...replay.health, ...replay.alerts].flatMap((e) => {
      const project = byId.get(e.service)?.project;
      return project ? [project] : [];
    }),
  );
  const linked = new Set(
    replay.links.flatMap(([from, to]) => {
      const a = byId.get(from)?.project;
      const b = byId.get(to)?.project;
      return a && b && a !== b ? [a, b] : [];
    }),
  );
  const rank = (name: string) =>
    name === SHARED ? 2 : (linked.has(name) ? 0 : 3) + (troubled.has(name) ? 0 : 1);
  names.sort((a, b) => rank(a) - rank(b) || a.localeCompare(b));
  let next = TOP;
  const bands = (grouped ? names : [undefined]).map((name) => {
    const members = replay.services.filter((s) => s.project === name);
    const rows = Math.max(1, ...members.map((s) => s.row + 1));
    const cards = rows * ROW_H - (ROW_H - CARD_H);
    const top = next;
    const h = grouped ? GROUP_HEAD + cards + GROUP_FOOT : cards;
    next += h + (grouped ? GROUP_GAP : 0);
    return { name, members, top, h, cards };
  });
  const bandOf = new Map(bands.flatMap((b) => b.members.map((s) => [s.id, b] as const)));
  const fit = (available - PAD * 2 - (columns - 1) * GAP) / columns;
  const cardW = Math.round(Math.min(CARD_MAX, Math.max(CARD_MIN, available ? fit : CARD_MAX)));
  const columnW = cardW + GAP;
  const geometry: Geometry = {
    cardW,
    x: (s) => PAD + (s.column - first) * columnW,
    y: (s) => (bandOf.get(s.id)?.top ?? TOP) + (grouped ? GROUP_HEAD : 0) + s.row * ROW_H,
  };
  const { x, y } = geometry;
  const width = PAD * 2 + (columns - 1) * columnW + cardW;
  const across = (from: string, to: string) => {
    const a = bandOf.get(from);
    const b = bandOf.get(to);
    return grouped && a !== undefined && b !== undefined && a !== b;
  };
  const height = next - (grouped ? GROUP_GAP : 0) + PAD;
  const arrow = (tone: Tone) => `url(#${markers}-${tone})`;
  const chain =
    alerted === undefined ? new Set<string>() : chainBetween(replay.links, selected, alerted);
  // The cluster is a dashed box round the columns inside it.
  const clusterX = PAD + (1 - first) * columnW - 14;
  const clusterW = PAD + (last - first) * columnW + cardW + 14 - clusterX;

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
    const path = across(from, to) ? crossPath(a, b, geometry) : linkPath(a, b, geometry);
    // A healthy link from a card that just changed carries the change on.
    const rolling = states.every((s) => s === 'healthy') && recent(a) !== undefined;
    return [
      {
        from,
        to,
        tone: rolling ? ('selected' as const) : tone,
        rolling,
        onChain,
        ...path,
      },
    ];
  });
  links.sort(
    (p, q) =>
      Number(p.onChain) - Number(q.onChain) || TONES.indexOf(p.tone) - TONES.indexOf(q.tone),
  );
  const step = (dir: number) => {
    const at = ZOOM_STEPS.indexOf(zoom);
    setZoom(ZOOM_STEPS[Math.min(ZOOM_STEPS.length - 1, Math.max(0, at + dir))] ?? 1);
  };

  return (
    <section aria-label="Service map" className="flex min-h-0 min-w-0 flex-col max-md:h-[60dvh]">
      <MapBar
        apps={
          grouped
            ? bands.flatMap((b) => (b.name ? [{ name: b.name, worst: worstOf(b.members) }] : []))
            : []
        }
        focus={focusApp}
        failing={unhealthy.filter((u) => u.status === 'failing').length}
        affected={unhealthy.filter((u) => u.status === 'affected').length}
        open={attention}
        onOpen={setAttention}
        onFocus={(name) => {
          setFocusApp(name);
          const band = bands.find((b) => b.name === name);
          if (band) scroller.current?.scrollTo({ top: band.top * zoom - 12, behavior: 'smooth' });
        }}
      />
      <div className="relative min-h-0 flex-1">
        {attention && (
          <Attention
            t={t}
            unhealthy={unhealthy}
            latest={events
              .filter(
                (e) => e.at <= t && !faded(e.node === undefined ? undefined : byId.get(e.node)),
              )
              .slice(-3)
              .reverse()}
            onPick={(id) => {
              onSelect(id);
            }}
            onClose={() => {
              setAttention(false);
            }}
          />
        )}
        <div
          ref={(el) => {
            measure(el);
            scroller.current = el;
          }}
          className="dotted bg-page absolute inset-0 overflow-auto"
        >
          <div
            className="relative mx-auto"
            style={{ width: `${String(width * zoom)}px`, height: `${String(height * zoom)}px` }}
          >
            <div
              className="absolute top-0 left-0 origin-top-left"
              style={{
                width: `${String(width)}px`,
                height: `${String(height)}px`,
                transform: zoom === 1 ? undefined : `scale(${String(zoom)})`,
              }}
            >
              {first === 0 && (
                <div
                  className="text-secondary text-t3 absolute top-4 font-semibold"
                  style={{ left: `${String(PAD)}px` }}
                >
                  Outside the cluster
                </div>
              )}
              {!grouped && last >= 1 && (
                <div
                  aria-hidden="true"
                  className="border-card-line absolute rounded-xl border border-dashed"
                  style={{
                    left: `${String(clusterX)}px`,
                    width: `${String(clusterW)}px`,
                    top: `${String(TOP - 38)}px`,
                    bottom: `${String(PAD - 12)}px`,
                  }}
                />
              )}
              {grouped &&
                bands.map((band) => {
                  const worst = worstOf(band.members);
                  return (
                    <section
                      key={band.name}
                      aria-label={`App ${band.name ?? ''}`}
                      className={`border-card-line bg-side/60 absolute rounded-2xl border transition-opacity ${
                        focusApp !== undefined && band.name !== focusApp ? 'opacity-40' : ''
                      }`}
                      style={{
                        left: `${String(PAD - 20)}px`,
                        width: `${String(width - 2 * (PAD - 20))}px`,
                        top: `${String(band.top)}px`,
                        height: `${String(band.h)}px`,
                      }}
                    >
                      <h3 className="absolute top-3 left-4 flex items-center gap-2 font-semibold">
                        {band.name}
                        {worst !== 'healthy' && (
                          <span
                            className={`flex items-center gap-1 text-[12px] ${statusText[worst]}`}
                          >
                            <svg
                              aria-hidden="true"
                              viewBox="0 0 16 16"
                              className={`size-3.5 rounded-full fill-none stroke-2 ${
                                worst === 'failing'
                                  ? 'bg-lane-failing stroke-white'
                                  : 'bg-lane-affected stroke-black'
                              }`}
                              strokeLinecap="round"
                            >
                              <path d={BADGE[worst]} />
                            </svg>
                            {statusWord[worst]}
                          </span>
                        )}
                      </h3>
                      {band.members.some((s) => s.column >= 1) && (
                        <div
                          aria-hidden="true"
                          className="border-card-line absolute rounded-xl border border-dashed"
                          style={{
                            left: `${String(clusterX - (PAD - 20))}px`,
                            width: `${String(clusterW)}px`,
                            top: `${String(GROUP_HEAD - 12)}px`,
                            height: `${String(band.cards + 24)}px`,
                          }}
                        />
                      )}
                    </section>
                  );
                })}
              <div
                className="text-secondary text-t3 absolute top-4 font-semibold"
                style={{ left: `${String(clusterX + 12)}px` }}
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
                      opacity={
                        faded(byId.get(link.from)) && faded(byId.get(link.to))
                          ? 0.15
                          : chain.size > 0 && !link.onChain
                            ? 0.4
                            : 1
                      }
                    >
                      <path
                        d={link.d}
                        fill="none"
                        stroke={TONE_COLOR[link.tone]}
                        strokeWidth={link.onChain ? 2.5 : link.tone === 'edge' ? 1.5 : 2}
                        strokeLinecap="round"
                        strokeLinejoin="round"
                        strokeDasharray={unhealthy ? '6 6' : undefined}
                        className={
                          unhealthy ? 'motion-safe:animate-[flow_0.9s_linear_infinite]' : undefined
                        }
                        markerEnd={arrow(link.tone)}
                      />
                      <circle cx={link.x1} cy={link.y1} r={2.5} fill={TONE_COLOR[link.tone]} />
                      {link.rolling && !still && (
                        <circle r={3.5} fill={TONE_COLOR.selected}>
                          <animateMotion dur="1.6s" repeatCount="indefinite" path={link.d} />
                        </circle>
                      )}
                    </g>
                  );
                })}
              </svg>
              {replay.services.map((s) => {
                const now = status(s);
                const change = recent(s);
                const fresh = change !== undefined && now.status === 'healthy';
                const pulse = touched.get(s.id);
                return (
                  <button
                    key={s.id}
                    type="button"
                    aria-pressed={s.id === selected}
                    title={change ? `${clock(ms(change.occurred_at))} ${change.summary}` : s.kind}
                    onClick={() => {
                      onSelect(s.id);
                    }}
                    style={{
                      left: `${String(x(s))}px`,
                      top: `${String(y(s))}px`,
                      width: `${String(cardW)}px`,
                      height: `${String(CARD_H)}px`,
                    }}
                    className={`bg-surface aria-pressed:ring-accent aria-pressed:ring-offset-page absolute flex items-center gap-2.5 rounded-[10px] border px-2.5 text-left aria-pressed:ring-2 aria-pressed:ring-offset-2 ${
                      fresh ? 'border-accent' : cardBorder[now.status]
                    } ${s.id === cause ? 'outline-accent outline-2 outline-offset-4 outline-dashed' : ''} ${
                      faded(s) ? 'opacity-40' : ''
                    }`}
                  >
                    {pulse && !still && (
                      <span
                        aria-hidden="true"
                        className={`pulse-ring pointer-events-none absolute -inset-px rounded-[10px] ${PULSE_TONE[pulse]}`}
                      />
                    )}
                    {s.id === cause && (
                      <span
                        aria-hidden="true"
                        className="bg-accent text-on-accent absolute -top-2.5 left-2 rounded px-1.5 text-[10px] leading-4 font-semibold"
                      >
                        Likely cause
                      </span>
                    )}
                    <svg
                      aria-hidden="true"
                      viewBox="0 0 16 16"
                      className={`size-7 shrink-0 rounded-[7px] fill-none stroke-[1.3] p-1.5 ${
                        fresh ? 'bg-tint stroke-accent' : tileTone[now.status]
                      }`}
                      strokeLinecap="round"
                      strokeLinejoin="round"
                    >
                      <path d={kindIcon(s.kind)} />
                    </svg>
                    <span className="flex min-w-0 flex-col">
                      <span className="truncate leading-tight font-semibold">
                        {s.name}
                        {s.id === cause && <span className="sr-only">, likely cause</span>}
                        {now.status !== 'healthy' && (
                          <span className="sr-only">, {statusWord[now.status]}:</span>
                        )}
                      </span>
                      {/* Two lines at most, so cards keep their size; the panel has it all. */}
                      <span
                        className={`text-secondary mt-0.5 line-clamp-2 leading-tight ${
                          fresh
                            ? 'text-accent'
                            : now.status === 'healthy'
                              ? 'text-t3'
                              : `font-semibold ${statusText[now.status]}`
                        }`}
                      >
                        {fresh ? `Changed at ${clock(ms(change.occurred_at))}` : now.text}
                      </span>
                    </span>
                    {now.status !== 'healthy' && (
                      <svg
                        aria-hidden="true"
                        viewBox="0 0 16 16"
                        className={`ring-page absolute -top-2 -right-2 size-[18px] rounded-full ring-2 ${
                          now.status === 'failing'
                            ? 'bg-lane-failing stroke-white'
                            : 'bg-lane-affected stroke-black'
                        } fill-none stroke-2`}
                        strokeLinecap="round"
                      >
                        <path d={BADGE[now.status]} />
                      </svg>
                    )}
                  </button>
                );
              })}
            </div>
          </div>
        </div>
        <div
          role="group"
          aria-label="Zoom"
          className="bg-surface border-card-line absolute right-3 bottom-3 flex flex-col overflow-hidden rounded-lg border shadow-lg"
        >
          {(
            [
              [
                'Zoom in',
                'M8 3v10M3 8h10',
                () => {
                  step(1);
                },
              ],
              [
                'Zoom out',
                'M3 8h10',
                () => {
                  step(-1);
                },
              ],
              [
                'Fit to panel',
                'M2.5 6V2.5H6M10 2.5h3.5V6M13.5 10v3.5H10M6 13.5H2.5V10',
                () => {
                  setZoom(1);
                },
              ],
            ] as const
          ).map(([label, d, act]) => (
            <button
              key={label}
              type="button"
              aria-label={label}
              title={label}
              onClick={act}
              className="hover:bg-hover border-line grid size-8 place-items-center border-b last:border-b-0 max-md:size-11"
            >
              <svg
                aria-hidden="true"
                viewBox="0 0 16 16"
                className="stroke-t1 size-3.5 fill-none stroke-[1.5]"
                strokeLinecap="round"
                strokeLinejoin="round"
              >
                <path d={d} />
              </svg>
            </button>
          ))}
        </div>
      </div>
    </section>
  );
}

/** The bar above the map: a chip per app to look at one, the count of
 * what's unhealthy, which opens the list of it, and what the map's marks
 * mean. */
function MapBar({
  apps,
  focus,
  failing,
  affected,
  open,
  onOpen,
  onFocus,
}: {
  apps: { name: string; worst: HealthStatus }[];
  focus: string | undefined;
  failing: number;
  affected: number;
  open: boolean;
  onOpen: (open: boolean) => void;
  onFocus: (name: string | undefined) => void;
}) {
  const chip =
    'text-secondary text-t2 aria-pressed:bg-surface aria-pressed:text-t1 flex min-h-7 items-center gap-1.5 rounded-md px-2.5 font-semibold whitespace-nowrap aria-pressed:shadow-sm max-md:min-h-10';
  return (
    <div className="border-line bg-page flex flex-wrap items-center gap-x-4 gap-y-2 border-b px-3 py-2">
      {apps.length > 1 && (
        <div
          role="group"
          aria-label="Show one app"
          className="bg-tile flex flex-wrap rounded-lg p-0.5"
        >
          <button
            type="button"
            aria-pressed={focus === undefined}
            onClick={() => {
              onFocus(undefined);
            }}
            className={chip}
          >
            All apps
          </button>
          {apps.map((app) => (
            <button
              key={app.name}
              type="button"
              aria-pressed={focus === app.name}
              onClick={() => {
                onFocus(focus === app.name ? undefined : app.name);
              }}
              className={chip}
            >
              <span
                aria-hidden="true"
                className={`size-2 rounded-full ${
                  app.worst === 'failing'
                    ? 'bg-lane-failing'
                    : app.worst === 'affected'
                      ? 'bg-lane-affected'
                      : 'bg-lane-ok'
                }`}
              />
              {app.name}
              {app.worst !== 'healthy' && (
                <span className="sr-only">, {statusWord[app.worst]}</span>
              )}
            </button>
          ))}
        </div>
      )}
      {failing + affected > 0 ? (
        <button
          type="button"
          aria-expanded={open}
          aria-label={`Show what needs attention: ${[
            failing ? `${String(failing)} failing` : '',
            affected ? `${String(affected)} affected` : '',
          ]
            .filter(Boolean)
            .join(', ')}`}
          onClick={() => {
            onOpen(!open);
          }}
          className="group flex gap-1.5 rounded-full"
        >
          {(
            [
              ['failing', failing],
              ['affected', affected],
            ] as const
          )
            .filter(([, n]) => n > 0)
            .map(([kind, n]) => (
              <span
                key={kind}
                className={`text-secondary flex h-[26px] items-center gap-1.5 rounded-full px-2.5 font-semibold group-hover:brightness-110 group-aria-expanded:ring-1 group-aria-expanded:ring-current ${
                  kind === 'failing' ? 'bg-failing-bg text-failing' : 'bg-affected-bg text-affected'
                }`}
              >
                <EventGlyph kind={kind} />
                {String(n)} {kind}
              </span>
            ))}
        </button>
      ) : (
        <span className="bg-tile text-secondary text-t3 flex h-[26px] items-center rounded-full px-2.5 font-semibold">
          Everything healthy
        </span>
      )}
      <ul
        aria-label="What the map shows"
        className="text-secondary text-t3 ml-auto flex flex-wrap items-center gap-x-3 gap-y-1"
      >
        <li className="flex items-center gap-1.5">
          <span
            aria-hidden="true"
            className="border-edge h-2.5 w-4 rounded-sm border border-dashed"
          />
          Cluster
        </li>
        <li className="flex items-center gap-1.5">
          <svg aria-hidden="true" viewBox="0 0 18 8" className="h-2 w-[18px]">
            <path d="M1 4h16" className="stroke-accent" strokeWidth="2" />
            <circle cx="9" cy="4" r="2.5" className="fill-accent" />
          </svg>
          Change rolling out
        </li>
        <li className="flex items-center gap-1.5">
          <span aria-hidden="true" className="border-accent h-2.5 w-4 rounded-sm border" />
          Just changed
        </li>
        <li className="flex items-center gap-1.5">
          <span
            aria-hidden="true"
            className="outline-accent h-2.5 w-4 rounded-sm outline-dashed outline-1 outline-offset-1"
          />
          Likely cause
        </li>
        <li className="flex items-center gap-1.5">
          <EventGlyph kind="failing" />
          Failing
        </li>
        <li className="flex items-center gap-1.5">
          <EventGlyph kind="affected" />
          Affected
        </li>
      </ul>
    </div>
  );
}

/** What needs attention at the moment shown, and the latest events, over
 * the map's top right corner. */
function Attention({
  t,
  unhealthy,
  latest,
  onPick,
  onClose,
}: {
  t: number;
  unhealthy: { service: MapService; status: HealthStatus; text: string }[];
  latest: ReplayEvent[];
  onPick: (id: string) => void;
  onClose: () => void;
}) {
  return (
    <section
      aria-label="Needs attention"
      className="bg-panel border-card-line absolute top-3 right-3 z-20 flex max-h-[calc(100%-24px)] w-80 flex-col gap-2 overflow-auto rounded-xl border p-3 shadow-xl"
    >
      <header className="flex items-center justify-between">
        <h3 className="font-semibold">Needs attention at {clock(t)}</h3>
        <button
          type="button"
          aria-label="Close"
          onClick={onClose}
          className="hover:bg-hover text-t3 grid size-7 place-items-center rounded-md"
        >
          ×
        </button>
      </header>
      {unhealthy.length ? (
        <ul className="flex flex-col gap-1">
          {unhealthy.map(({ service, status: st, text }) => (
            <li key={service.id}>
              <button
                type="button"
                onClick={() => {
                  onPick(service.id);
                }}
                className="hover:bg-hover flex w-full items-start gap-2 rounded-lg p-1.5 text-left"
              >
                <EventGlyph kind={st === 'failing' ? 'failing' : 'affected'} />
                <span className="flex min-w-0 flex-col">
                  <span className="font-semibold">
                    {service.name}
                    <span className="sr-only">, {statusWord[st]}</span>
                  </span>
                  <span className={`text-secondary line-clamp-2 ${statusText[st]}`}>{text}</span>
                </span>
              </button>
            </li>
          ))}
        </ul>
      ) : (
        <p className="text-t3">Nothing. Every service is healthy.</p>
      )}
      <h4 className="text-secondary text-t3 mt-1 font-semibold">Latest</h4>
      {latest.length ? (
        <ol className="flex flex-col gap-1.5">
          {latest.map((e) => (
            <li key={`${String(e.at)}${e.kind}${e.text}`} className="text-secondary flex gap-2">
              <EventGlyph kind={e.kind} />
              <span className="text-t3 tabular-nums">{clock(e.at)}</span>
              <span className="text-t2 line-clamp-2 min-w-0" title={describeEvent(e)}>
                {describeEvent(e)}
              </span>
            </li>
          ))}
        </ol>
      ) : (
        <p className="text-t3">Nothing yet.</p>
      )}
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
                className="bg-tile enabled:hover:bg-hover aria-pressed:ring-accent flex w-full gap-2.5 rounded-lg px-3 py-1.5 text-left aria-pressed:ring-2"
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
      <div className="text-secondary text-t2 leading-snug">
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
      className="bg-panel border-line flex flex-col gap-2 rounded-xl border px-3.5 py-3"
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
  /** Every change to this node in the window, oldest first. */
  const mine = changes
    .filter((c) => nodeFor(replay, c)?.id === node.id)
    .sort((a, b) => ms(a.occurred_at) - ms(b.occurred_at));

  return (
    <aside
      aria-label="Then and now"
      className="bg-panel border-line flex min-w-0 flex-col gap-4 rounded-xl border px-3.5 py-3"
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
      <section aria-label={`Changes to ${node.name}`} className="flex flex-col gap-1.5">
        <h4 className="m-0 font-semibold">Changes to {node.name}</h4>
        {mine.length ? (
          <ol className="m-0 flex list-none flex-col gap-0.5 p-0">
            {mine.map((change) => {
              const later = ms(change.occurred_at) > t;
              return (
                <li key={change.id}>
                  <button
                    type="button"
                    aria-pressed={change.id === last?.id}
                    onClick={() => {
                      onPick(node.id, change.id);
                    }}
                    className={`hover:bg-hover aria-pressed:bg-tint flex w-full gap-2 rounded-md px-2 py-1 text-left ${
                      later ? 'opacity-50' : ''
                    }`}
                  >
                    <span className="text-t3 tabular-nums">{formatClock(change.occurred_at)}</span>
                    <span className="min-w-0">
                      <span className="line-clamp-2">{change.summary}</span>
                      <span className="text-secondary text-t3">
                        {change.actor === 'unknown'
                          ? 'who is unknown'
                          : `by ${shortActor(change.actor)}`}
                        {later && `, after ${clock(t)}`}
                      </span>
                    </span>
                  </button>
                </li>
              );
            })}
          </ol>
        ) : (
          <p className="text-t3 m-0">No changes in this window.</p>
        )}
        <a href="?screen=changes" className="text-accent self-start font-semibold hover:underline">
          Open in Changes
        </a>
      </section>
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
                  className="bg-tile hover:bg-hover flex w-full flex-col gap-0.5 rounded-lg px-3 py-2 text-left"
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
  events,
  height,
  from: begin,
  to: end,
  wide,
  canFit,
  onWide,
  replay,
  changes,
  gaps,
  t,
  ranked,
  focus,
  running,
  fromStart,
  speed,
  stopAtEvents,
  onSpeed,
  onStopAtEvents,
  onStep,
  onPlay,
  onJump,
}: {
  /** Everything that happened, oldest first. */
  events: ReplayEvent[];
  /** The height dragged to, in pixels; without one it fits its content. */
  height: number | undefined;
  /** The stretch of the window the track shows. */
  from: number;
  to: number;
  /** Showing the whole window rather than the part with events in it. */
  wide: boolean;
  /** Whether the events sit in a smaller part of the window. */
  canFit: boolean;
  onWide: (wide: boolean) => void;
  replay: Replay;
  changes: Change[];
  gaps: Gap[];
  t: number;
  /** The likely causes of the latest alert, best first. */
  ranked: Cause[];
  focus: string | undefined;
  running: boolean;
  /** Play starts from the beginning rather than from `t`. */
  fromStart: boolean;
  /** Minutes of incident per second of playback. */
  speed: number;
  stopAtEvents: boolean;
  onSpeed: (speed: number) => void;
  onStopAtEvents: (stop: boolean) => void;
  /** Go to the next or previous change, alert or health change. */
  onStep: (dir: 1 | -1) => void;
  onPlay: () => void;
  onJump: (at: number, node?: string, change?: string) => void;
}) {
  const [measure, track] = useWidth();
  const inView = (at: number) => at >= begin && at <= end;
  const share = (at: number) => (at - begin) / (end - begin);
  const pct = (at: number) => `${String(share(at) * 100)}%`;
  const sets = groupChangeSets(changes).filter((set) => inView(ms(set.startedAt)));
  const latest = events.findLast((e) => e.at <= t);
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
      className="bg-side shrink-0 overflow-auto pt-2.5 pr-5 pb-2 pl-4 max-md:h-auto! max-md:pr-4 max-md:pl-3"
      style={height === undefined ? undefined : { height: `${String(height)}px` }}
    >
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <div className="flex gap-1">
          <TransportButton
            label="Previous event"
            d="M4 3v10M13 3L6 8l7 5z"
            onClick={() => {
              onStep(-1);
            }}
          />
          <button
            type="button"
            aria-label={running ? 'Pause' : fromStart ? 'Play from start' : 'Play'}
            title={running ? 'Pause' : fromStart ? 'Play from start' : 'Play'}
            onClick={onPlay}
            className="bg-accent grid h-8 w-10 place-items-center rounded-lg hover:opacity-90 max-md:h-11 max-md:w-12"
          >
            <svg aria-hidden="true" viewBox="0 0 16 16" className="fill-on-accent size-3.5">
              <path d={running ? 'M4 3h3v10H4zM9 3h3v10H9z' : 'M5 3l8 5-8 5z'} />
            </svg>
          </button>
          <TransportButton
            label="Next event"
            d="M12 3v10M3 3l7 5-7 5z"
            onClick={() => {
              onStep(1);
            }}
          />
        </div>
        <div className="text-heading min-w-12 leading-none font-semibold tabular-nums">
          {clock(t)}
        </div>
        <p
          aria-live="polite"
          className="text-t2 flex min-w-0 flex-[1_1_200px] items-center gap-2"
          title={latest ? describeEvent(latest) : undefined}
        >
          {latest ? (
            <>
              <EventGlyph kind={latest.kind} />
              <span className="text-t3 tabular-nums">{clock(latest.at)}</span>
              <span className="truncate">{describeEvent(latest)}</span>
            </>
          ) : (
            <span className="text-t3">Nothing has happened yet in this window.</span>
          )}
        </p>
        <div role="group" aria-label="Replay speed" className="bg-tile flex rounded-lg p-0.5">
          {[1, 2, 5].map((v) => (
            <button
              key={v}
              type="button"
              aria-pressed={v === speed}
              onClick={() => {
                onSpeed(v);
              }}
              className="text-secondary text-t3 aria-pressed:bg-surface aria-pressed:text-t1 min-h-7 rounded-md px-2.5 font-semibold aria-pressed:shadow-sm max-md:min-h-10"
            >
              {v}×
            </button>
          ))}
        </div>
        <label className="text-secondary text-t2 flex items-center gap-1.5">
          <input
            type="checkbox"
            checked={stopAtEvents}
            onChange={(e) => {
              onStopAtEvents(e.target.checked);
            }}
            className="accent-accent size-3.5"
          />
          Pause at each event
        </label>
        {canFit && (
          <div role="group" aria-label="Timeline shows" className="bg-tile flex rounded-lg p-0.5">
            {(
              [
                [false, 'Incident'],
                [true, 'Whole window'],
              ] as const
            ).map(([w, label]) => (
              <button
                key={label}
                type="button"
                aria-pressed={w === wide}
                onClick={() => {
                  onWide(w);
                }}
                className="text-secondary text-t3 aria-pressed:bg-surface aria-pressed:text-t1 min-h-7 rounded-md px-2.5 font-semibold aria-pressed:shadow-sm max-md:min-h-10"
              >
                {label}
              </button>
            ))}
          </div>
        )}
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
          {replay.alerts.map((alert) => {
            const from = Math.max(begin, ms(alert.fired_at));
            const to = Math.min(end, alert.resolved_at ? ms(alert.resolved_at) : end);
            if (to <= from) return null;
            return (
              <div
                key={`band${alert.fired_at}${alert.service}`}
                aria-hidden="true"
                style={{ left: pct(from), width: pct(begin + to - from) }}
                className="bg-failing-bg border-failing/40 pointer-events-none absolute top-6 bottom-5 rounded-sm border-x"
              />
            );
          })}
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
            className="bg-side/60 pointer-events-none absolute top-6 right-0 bottom-5"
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
          {replay.alerts
            .filter((alert) => inView(ms(alert.fired_at)))
            .map((alert) => {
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

/**
 * Space plays or pauses, and the left and right arrows step to the previous
 * or next event, unless the key is meant for a control or a text field.
 */
function Shortcuts({ onPlay, onStep }: { onPlay: () => void; onStep: (dir: 1 | -1) => void }) {
  const latest = useRef({ onPlay, onStep });
  useEffect(() => {
    latest.current = { onPlay, onStep };
  });
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.altKey || e.ctrlKey || e.metaKey || e.defaultPrevented) return;
      const el = e.target instanceof Element ? e.target : null;
      if (el?.closest('input, textarea, select, button, a, [role="separator"], [contenteditable]'))
        return;
      if (e.key === ' ') latest.current.onPlay();
      else if (e.key === 'ArrowRight') latest.current.onStep(1);
      else if (e.key === 'ArrowLeft') latest.current.onStep(-1);
      else return;
      e.preventDefault();
    };
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('keydown', onKey);
    };
  }, []);
  return null;
}

/** An event in words, with who made it when it was a change. */
function describeEvent(event: ReplayEvent): string {
  switch (event.kind) {
    case 'alert':
      return `Alert fired: ${event.text}`;
    case 'resolved':
      return `Alert resolved: ${event.text}`;
    case 'change':
      return `${event.text}, ${
        event.who === undefined || event.who === 'unknown'
          ? 'who is unknown'
          : `by ${shortActor(event.who)}`
      }`;
    default:
      return event.text;
  }
}

const EVENT_GLYPH: Record<EventKind, { d: string; tone: string }> = {
  change: { d: 'M8 5.6a2.4 2.4 0 1 1 0 4.8a2.4 2.4 0 1 1 0-4.8', tone: 'bg-tint stroke-accent' },
  failing: { d: BADGE.failing, tone: 'bg-lane-failing stroke-white' },
  affected: { d: BADGE.affected, tone: 'bg-lane-affected stroke-black' },
  alert: { d: 'M8 4.6v3.8M8 11v.4', tone: 'bg-lane-failing stroke-white' },
  resolved: { d: 'M4.8 8.3l2.2 2.2 4.4-4.8', tone: 'bg-tile stroke-t1' },
  recovered: { d: 'M4.8 8.3l2.2 2.2 4.4-4.8', tone: 'bg-tile stroke-t1' },
};

/** A small round mark for the kind of an event; the words beside it say the same. */
function EventGlyph({ kind }: { kind: EventKind }) {
  const { d, tone } = EVENT_GLYPH[kind];
  return (
    <svg
      aria-hidden="true"
      viewBox="0 0 16 16"
      className={`size-4 shrink-0 rounded-full fill-none stroke-2 ${tone}`}
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d={d} />
    </svg>
  );
}

/** The panel never gets shorter than its controls, nor leaves the map less than this. */
const PANEL_MIN = 96;
const MAP_MIN = 160;
const PANEL_KEY = 'tidemark.replayPanelHeight';

/** Remembers how tall the replay panel was dragged, between visits. */
function usePanelHeight(): [number | undefined, (h: number) => void] {
  const [height, setHeight] = useState<number | undefined>(() => {
    const saved = Number(localStorage.getItem(PANEL_KEY));
    return saved > 0 ? saved : undefined;
  });
  return [
    height,
    (h) => {
      setHeight(h);
      localStorage.setItem(PANEL_KEY, String(Math.round(h)));
    },
  ];
}

/** The bar above the replay panel: drag it, or use the arrow keys, to share
 * the height between the map and the panel. */
function PanelHandle({
  frame,
  height,
  onResize,
}: {
  frame: RefObject<HTMLDivElement | null>;
  height: number | undefined;
  onResize: (h: number) => void;
}) {
  const bar = useRef<HTMLDivElement>(null);
  const clamp = (h: number) => {
    const total = frame.current?.getBoundingClientRect().height ?? 0;
    return Math.round(Math.max(PANEL_MIN, Math.min(h, total - MAP_MIN - 120)));
  };
  const current = () =>
    height ?? bar.current?.nextElementSibling?.getBoundingClientRect().height ?? 240;
  return (
    <div
      ref={bar}
      role="separator"
      aria-orientation="horizontal"
      aria-label="Resize the replay panel"
      {...(height === undefined ? {} : { 'aria-valuenow': height })}
      tabIndex={0}
      title="Drag to resize"
      className="group bg-side border-line focus-visible:outline-accent relative h-2 shrink-0 cursor-row-resize touch-none border-t focus-visible:outline-2 max-md:hidden"
      onPointerDown={(e) => {
        e.currentTarget.setPointerCapture(e.pointerId);
      }}
      onPointerMove={(e) => {
        if (!e.currentTarget.hasPointerCapture(e.pointerId)) return;
        const bottom = frame.current?.getBoundingClientRect().bottom ?? 0;
        onResize(clamp(bottom - e.clientY));
      }}
      onKeyDown={(e) => {
        const step = e.shiftKey ? 80 : 24;
        if (e.key === 'ArrowUp') onResize(clamp(current() + step));
        else if (e.key === 'ArrowDown') onResize(clamp(current() - step));
        else return;
        e.preventDefault();
      }}
    >
      <span className="bg-edge group-hover:bg-accent absolute top-[3px] left-1/2 h-[3px] w-10 -translate-x-1/2 rounded-full" />
    </div>
  );
}

function TransportButton({ label, d, onClick }: { label: string; d: string; onClick: () => void }) {
  return (
    <button
      type="button"
      aria-label={label}
      title={label}
      onClick={onClick}
      className="bg-tile hover:bg-hover grid size-8 place-items-center rounded-lg max-md:size-11"
    >
      <svg aria-hidden="true" viewBox="0 0 16 16" className="fill-t1 size-3">
        <path d={d} />
      </svg>
    </button>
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
    <div role="img" aria-label={label} title={label} className="relative h-6 overflow-hidden">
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
