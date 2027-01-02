import { type ReactNode, type RefObject, useEffect, useId, useMemo, useRef, useState } from 'react';
import {
  type Change,
  type ChangeSet,
  type Gap,
  describeGap,
  formatWhen,
  groupChangeSets,
  headline,
  shortActor,
  sourceLabels,
  tickLabels,
} from './changes.ts';
import { Panel, WarningIcon } from './Panel.tsx';
import { PageTools, Variable, toolButton } from './page-tools.tsx';
import {
  type Alert,
  alertTool,
  type Cause,
  type HealthStatus,
  type MapService,
  type ReplayEvent,
  type EventKind,
  type Replay,
  SHARED,
  alertAt,
  alertSpans,
  chainBetween,
  diffLines,
  eventsOf,
  worthShowing,
  failureOrder,
  fitWindow,
  incidentAt,
  isPast,
  ms,
  type Marker,
  placeMarkers,
  nodeFor,
  nodeForSet,
  statusAt,
  upstreamOf,
  useCauses,
  useReplay,
  windowFor,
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
/** A node shows a change in the accent for this long after it lands. */
const RECENT_MS = 3 * 60 * 1000;

/** Map geometry in pixels: round nodes in columns, read left to right, each
 * with its name under it. Slots widen or narrow with the panel, between
 * these widths. */
const CARD_MIN = 100;
const CARD_MAX = 160;
/** A node's circle, and its slot: the circle, then two lines of text. */
const R = 22;
const CARD_H = 2 * R + 40;
/** The gap between columns, where links curve. */
const GAP = 26;
const ROW_H = CARD_H + 18;
const PAD = 24;
/** Room above the first row. */
const TOP = 16;
/** An app's box: room for its name above its nodes, and the space between boxes. */
const GROUP_HEAD = 62;
const GROUP_FOOT = 12;
const GROUP_GAP = 14;

const n = (v: number) => String(Math.round(v));

export interface Geometry {
  cardW: number;
  x: (s: MapService) => number;
  y: (s: MapService) => number;
}

/**
 * A link from a caller's circle to the circle of what it calls. Columns put
 * every caller left of what it calls, so a link always leaves a circle's
 * right side and curves into the next one's left side; it never turns back.
 * Things outside the cluster share one column, so a link between two of
 * them bows out to the right of both instead.
 */
function linkPath(caller: MapService, callee: MapService, geometry: Geometry) {
  const { cardW, x, y } = geometry;
  const ax = x(caller) + cardW / 2 + R;
  const ay = y(caller) + R;
  const by = y(callee) + R;
  // Arrowheads end just short of the circle they reach.
  const bx = x(callee) + cardW / 2 - R - 4;
  if (bx > ax) {
    const bend = Math.max(24, (bx - ax) / 2);
    return {
      d: `M ${n(ax)} ${n(ay)} C ${n(ax + bend)} ${n(ay)} ${n(bx - bend)} ${n(by)} ${n(bx)} ${n(by)}`,
    };
  }
  const side = x(callee) + cardW / 2 + R + 4;
  const bow = Math.max(ax, side) + 36;
  return {
    d: `M ${n(ax)} ${n(ay)} C ${n(bow)} ${n(ay)} ${n(bow)} ${n(by)} ${n(side)} ${n(by)}`,
  };
}

/**
 * A repository's line to what it deployed. On its own row with other cards
 * in between, a level line would run through them and read as deploying the
 * first, so it arches over their circles instead.
 */
function deployPath(
  repo: MapService,
  to: MapService,
  geometry: Geometry,
  services: readonly MapService[],
) {
  const { x, y } = geometry;
  const blocked = services.some(
    (s) => y(s) === y(repo) && y(s) === y(to) && x(s) > x(repo) && x(s) < x(to),
  );
  if (!blocked) return linkPath(repo, to, geometry);
  const { cardW } = geometry;
  const ax = x(repo) + cardW / 2 + R;
  const bx = x(to) + cardW / 2 - R - 4;
  const level = y(repo) + R;
  // Above the areas' labels, below the app's name.
  const top = y(repo) - 30;
  const r = 18;
  return {
    d: `M ${n(ax)} ${n(level)} C ${n(ax + r)} ${n(level)} ${n(ax + r)} ${n(top)} ${n(ax + 2 * r)} ${n(top)} L ${n(bx - 2 * r)} ${n(top)} C ${n(bx - r)} ${n(top)} ${n(bx - r)} ${n(level)} ${n(bx)} ${n(level)}`,
  };
}

/** Where a node lives, from its kind: where the code is, the cluster, or AWS. */
export type Area = 'code' | 'cluster' | 'cloud';
export function areaOf(kind: string): Area | undefined {
  if (/\baws\b|terraform/i.test(kind)) return 'cloud';
  if (/git(hub|lab)/i.test(kind)) return 'code';
  // Only what is known to run in a cluster: a workload, or what deploys
  // into one. Something named only in an alert or the services file could
  // be anywhere, so it joins no area rather than be guessed into one.
  if (
    /kubernetes|deployment|statefulset|daemonset|cronjob|\bjob\b|\bpod\b|helm|argo|flux/i.test(kind)
  )
    return 'cluster';
  return undefined;
}

/** An area's name, from what its nodes are. */
function areaName(area: Area, members: readonly MapService[]): string {
  if (area === 'cluster') return 'Kubernetes';
  if (area === 'cloud') return members.every((m) => /\baws\b/i.test(m.kind)) ? 'AWS' : 'Cloud';
  const hosts = new Set(members.map((m) => (/github/i.test(m.kind) ? 'GitHub' : 'GitLab')));
  return hosts.size === 1 ? [...hosts].join('') : 'Repositories';
}

/** The one value members share, else how many there are, else nothing. */
function shared(values: readonly (string | undefined)[], many: string): string | undefined {
  const distinct = [...new Set(values.filter((v) => v !== undefined))];
  if (distinct.length === 0) return undefined;
  return distinct.length === 1 ? distinct[0] : `${String(distinct.length)} ${many}`;
}

/** Where an area's nodes are: its cluster, or its AWS region and account. */
function areaPlace(area: Area, members: readonly MapService[]): string | undefined {
  if (area === 'cluster')
    return shared(
      members.map((m) => m.cluster),
      'clusters',
    );
  if (area === 'code') return undefined;
  const parts = [
    shared(
      members.map((m) => m.region),
      'regions',
    ),
    shared(
      members.map((m) => m.account),
      'accounts',
    ),
  ].filter((p) => p !== undefined);
  return parts.length ? parts.join(', ') : undefined;
}

/** The mark of where an area's nodes live, drawn with the cards' icons. */
const areaIcon = (area: Area) =>
  kindIcon(area === 'code' ? 'GitLab' : area === 'cluster' ? 'Helm' : 'AWS');

/**
 * The areas of an app's box: a box around its repositories, its cluster's
 * workloads and its AWS resources, each named. Columns keep them apart, as
 * the flow runs from the code through the cluster to AWS; where they would
 * overlap, the app draws none rather than mislead.
 */
export function areasOf(members: readonly MapService[], geometry: Geometry) {
  const { cardW, x, y } = geometry;
  const INSET = 5;
  const areas = (['code', 'cluster', 'cloud'] as const).flatMap((area) => {
    const inside = members.filter((m) => areaOf(m.kind) === area);
    if (inside.length === 0) return [];
    const left = Math.min(...inside.map(x)) - INSET;
    const right = Math.max(...inside.map(x)) + cardW + INSET;
    const top = Math.min(...inside.map(y)) - 24;
    const bottom = Math.max(...inside.map(y)) + CARD_H + 4;
    const place = areaPlace(area, inside);
    return [
      {
        area,
        name: areaName(area, inside),
        ...(place === undefined ? {} : { place }),
        left,
        top,
        width: right - left,
        height: bottom - top,
      },
    ];
  });
  const overlap = areas.some((a, i) =>
    areas.some(
      (b, j) =>
        i < j &&
        a.left < b.left + b.width &&
        b.left < a.left + a.width &&
        a.top < b.top + b.height &&
        b.top < a.top + a.height,
    ),
  );
  // A card in no area drawn inside one would read as living there.
  const strays = members.filter((m) => areaOf(m.kind) === undefined);
  const holds = areas.some((a) =>
    strays.some(
      (m) =>
        x(m) < a.left + a.width &&
        x(m) + cardW > a.left &&
        y(m) < a.top + a.height &&
        y(m) + CARD_H > a.top,
    ),
  );
  return overlap || holds || areas.length < 2 ? [] : areas;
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

/** How a link is drawn: grey, the accent when it touches the selected card, or
 * orange or red when neither end is healthy. Later tones draw on top, so a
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

const clock = (t: number) => formatWhen(new Date(t).toISOString());

export function ReplayScreen({
  start,
  onGo,
  onOpenAlert,
}: {
  start?: ReplayStart | undefined;
  /** Open Replay at a moment, or at the present without one. */
  onGo: (at?: number) => void;
  /** Opens the alert that fired at this moment on the Alerts screen. */
  onOpenAlert?: ((alert: Alert) => void) | undefined;
}) {
  const at = start ? ms(start.at) : undefined;
  const replay = useReplay(at);
  // Replay mounts again for each new moment, so this is read once per window.
  const [past] = useState(() => isPast(windowFor(at, Date.now()), Date.now()));

  switch (replay.state) {
    case 'loading':
      return <Message>Loading the replay</Message>;
    case 'unavailable':
      return (
        <Message>
          <span className="flex flex-col items-center gap-3">
            {capitalise(replay.reason)}.
            <GoTo past={past} onGo={onGo} />
          </span>
        </Message>
      );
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
          demo={replay.demo === true}
          start={start}
          past={past}
          onGo={replay.demo ? undefined : onGo}
          onOpenAlert={onOpenAlert}
        />
      );
  }
}

/**
 * Picks a moment for Replay to open on, and while it shows an older window,
 * goes back to the present.
 */
function GoTo({ past, onGo }: { past: boolean; onGo: (at?: number) => void }) {
  const [value, setValue] = useState('');
  return (
    <form
      className="flex items-center gap-1.5"
      onSubmit={(e) => {
        e.preventDefault();
        const at = new Date(value).getTime();
        if (!Number.isNaN(at)) onGo(at);
      }}
    >
      <label className="sr-only" htmlFor="replay-go-to">
        Go to a time
      </label>
      <input
        id="replay-go-to"
        type="datetime-local"
        value={value}
        onChange={(e) => {
          setValue(e.target.value);
        }}
        className="bg-page border-card-line min-h-8 rounded-sm border px-2 max-md:min-h-10"
      />
      <button type="submit" disabled={value === ''} className={`${toolButton} max-md:min-h-10`}>
        Go
      </button>
      {past && (
        <button
          type="button"
          onClick={() => {
            onGo();
          }}
          className={`${toolButton} max-md:min-h-10`}
        >
          Back to now
        </button>
      )}
    </form>
  );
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
  demo,
  start,
  past,
  onGo,
  onOpenAlert,
}: {
  replay: Replay;
  changes: Change[];
  gaps: Gap[];
  /** False when only changes are known, outside the demo. */
  health: boolean;
  /** The made-up incident, which plays from before it began. */
  demo: boolean;
  start: ReplayStart | undefined;
  /** Showing a window that ended before the last 2 hours. */
  past: boolean;
  /** Opens Replay at another moment; the demo has none to offer. */
  onGo: ((at?: number) => void) | undefined;
  onOpenAlert: ((alert: Alert) => void) | undefined;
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
  // demo starts before the incident and a real cluster at the present, even
  // when its agent reported trouble earlier in the window.
  const [opening] = useState(() =>
    start
      ? within(ms(start.at))
      : latestAlert
        ? within(ms(latestAlert.fired_at))
        : demo
          ? begin
          : end,
  );
  // The map draws what went wrong around the alert it opens at: from 15
  // minutes before it fired to 5 after it resolved, as the timeline does.
  const [nearTrouble] = useState(() => {
    const alert = incidentAt(replay, opening);
    return worthShowing(
      replay,
      alert && {
        from: ms(alert.fired_at) - 15 * 60_000,
        to: ms(alert.resolved_at ?? replay.end) + 5 * 60_000,
      },
    );
  });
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
  /** Whether the picked card's details float over the map. A link that names one opens them. */
  const [inspecting, setInspecting] = useState(
    start?.change !== undefined || start?.node !== undefined,
  );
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
  const top = ranked[0] ? headline(ranked[0].changes) : undefined;
  const topNode = ranked[0] ? nodeForSet(replay, ranked[0].changes) : undefined;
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
    if (node !== undefined) {
      setSelected(node);
      setInspecting(true);
    }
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
    <div ref={frame} className="flex h-full min-h-0 flex-col gap-2 px-3 pb-3 max-md:h-auto">
      <Shortcuts onPlay={togglePlay} onStep={stepTo} />
      <Banner
        replay={replay}
        t={t}
        health={health}
        changes={changes}
        cause={firing ? ranked[0] : undefined}
        onOpenAlert={onOpenAlert}
      />
      <PageTools>
        <div className="order-last ml-auto flex flex-wrap items-center gap-2">
          <CopyLink
            link={`?${new URLSearchParams({
              screen: 'replay',
              t: new Date(t).toISOString(),
              node: selected,
            }).toString()}`}
          />
          {onGo && <GoTo past={past} onGo={onGo} />}
        </div>
      </PageTools>
      <div className="flex min-h-0 flex-1 gap-2 max-md:flex-none max-md:flex-col">
        <div className="bg-panel border-line flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden rounded-md border">
          <ServiceMap
            replay={replay}
            changes={changes}
            t={t}
            selected={selected}
            alerted={firing?.service}
            cause={incident ? causeNode : undefined}
            events={events}
            focus={nearTrouble}
            title={
              <h3 className="m-0 text-[13px] font-semibold">
                Service map <span className="text-t3 font-normal">at {clock(t)}</span>
              </h3>
            }
            onSelect={(id, open) => {
              // Clicking the open card again closes its details, as in the mock.
              if (id === selected && inspecting && !open) {
                setInspecting(false);
                return;
              }
              pick(id);
              setInspecting(true);
            }}
            panel={
              node && inspecting ? (
                <Inspector
                  replay={replay}
                  changes={changes}
                  node={node}
                  t={t}
                  health={health}
                  focus={focus}
                  onPick={(id, change) => {
                    pick(id, change);
                    setInspecting(true);
                  }}
                  onClose={() => {
                    setInspecting(false);
                  }}
                />
              ) : undefined
            }
          />
        </div>
        {firing && ranked.length > 0 && (
          <Panel
            title="Likely causes"
            level={3}
            info={`of the alert at ${clock(ms(firing.fired_at))}`}
            className="w-[340px] shrink-0 max-xl:hidden"
            body="min-h-0 flex-1 overflow-auto"
          >
            <Causes
              ranked={ranked}
              onPick={(change) => {
                jump(ms(change.occurred_at), nodeFor(replay, change)?.id, change.id);
              }}
            />
          </Panel>
        )}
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
  onOpenAlert,
}: {
  replay: Replay;
  t: number;
  health: boolean;
  changes: Change[];
  /** The firing alert's most likely cause, once ranked. */
  cause: Cause | undefined;
  onOpenAlert: ((alert: Alert) => void) | undefined;
}) {
  const alert = alertAt(replay, t);
  const incident = incidentAt(replay, t);
  const unhealthy = replay.services
    .map((s) => ({ service: s, ...statusAt(replay, s, t) }))
    .filter((s) => s.status !== 'healthy');
  const failing = unhealthy.some((s) => s.status === 'failing');

  let title: ReactNode;
  let detail: string;
  let answer: ReactNode;
  const likely = cause ? headline(cause.changes) : undefined;
  if (alert && likely) {
    const who = likely.actor === 'unknown' ? 'who is unknown' : `by ${shortActor(likely.actor)}`;
    answer = (
      <span title={likely.actor}>
        Most likely: {likely.summary}, at {formatWhen(likely.occurred_at)}, {who}
      </span>
    );
  }
  if (alert) {
    title = <span className="text-failing">{alert.title}</span>;
    detail = `${alertNoun(alertTool(alert.source))} fired at ${formatWhen(alert.fired_at)}`;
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
      detail += ` Last change before it resolved: ${before.summary}, at ${formatWhen(before.occurred_at)}.`;
    }
  } else if (!health) {
    title = "Health isn't collected yet";
    detail = `${count(changes.length, 'change', 'changes')} in the last 2 hours. Start the server with --demo to see a replay with health.`;
  } else {
    title = 'All services are healthy';
    detail = t === ms(replay.start) ? 'Press Play or drag the slider' : `At ${clock(t)}`;
  }

  // An alert strip, as dashboards draw one: an edge in the colour of what is
  // wrong, and words that say it.
  const tone =
    alert !== undefined || failing
      ? 'bg-failing-bg border-lane-failing'
      : unhealthy.length > 0
        ? 'bg-affected-bg border-lane-affected'
        : health
          ? 'bg-panel border-healthy'
          : 'bg-panel border-edge';
  const bad = alert !== undefined || unhealthy.length > 0;
  return (
    <div
      className={`flex min-h-[54px] shrink-0 items-start gap-x-3 gap-y-2 rounded-md border-l-4 px-3 py-2 max-md:flex-col ${tone}`}
    >
      {bad && (
        <WarningIcon
          className={alert !== undefined || failing ? 'text-failing' : 'text-affected'}
        />
      )}
      <div className="min-w-0 flex-1">
        <h2
          aria-live="polite"
          className="text-title m-0 flex flex-wrap items-center gap-2 leading-tight font-semibold"
        >
          {title}
          {bad && (
            <span
              className={`rounded-sm px-1.5 text-[12px] leading-5 font-medium ${
                alert !== undefined || failing
                  ? 'bg-failing-bg text-failing'
                  : 'bg-affected-bg text-affected'
              }`}
            >
              {alert !== undefined || failing ? 'Failing' : 'Affected'}
            </span>
          )}
        </h2>
        {answer && <p className="m-0 mt-0.5 leading-snug">{answer}</p>}
        <div className="text-t2">{detail}</div>
      </div>
      {alert && onOpenAlert && (
        <button
          type="button"
          onClick={() => {
            onOpenAlert(alert);
          }}
          className={`${toolButton} shrink-0`}
        >
          Open alert
        </button>
      )}
    </div>
  );
}

/** Copies the address of the moment on screen. */
function CopyLink({ link }: { link: string }) {
  const [copied, setCopied] = useState<string>();
  return (
    <button
      type="button"
      title="Copy link to this moment"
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
      className={toolButton}
    >
      <svg
        aria-hidden="true"
        viewBox="0 0 16 16"
        className="size-4 fill-none stroke-current stroke-[1.5]"
      >
        <path d="M6.5 9.5l3-3M5.5 7L4 8.5a2.5 2.5 0 0 0 3.5 3.5L9 10.5M10.5 9L12 7.5A2.5 2.5 0 0 0 8.5 4L7 5.5" />
      </svg>
      <span aria-live="polite">{copied === link ? 'Link copied' : 'Copy link'}</span>
    </button>
  );
}

/** The firing alert's likely causes, best first, as a table of scores. */
function Causes({ ranked, onPick }: { ranked: Cause[]; onPick: (change: Change) => void }) {
  const best = Math.max(1, ...ranked.map((c) => c.score));
  return (
    <>
      <ol aria-label="Likely causes" className="m-0 list-none p-0">
        {ranked.map((cause, i) => {
          const change = headline(cause.changes);
          if (!change) return null;
          const who = change.actor === 'unknown' ? 'who is unknown' : shortActor(change.actor);
          return (
            <li key={cause.change_set_id} className="border-line border-t">
              <button
                type="button"
                onClick={() => {
                  onPick(change);
                }}
                title={cause.reasons.map((r) => `${r.text} +${String(r.points)}`).join('\n')}
                className="hover:bg-hover grid w-full grid-cols-[auto_minmax(0,1fr)_auto] gap-x-2.5 px-3 py-2 text-left"
              >
                <span
                  className={`mt-px grid h-5 min-w-5 place-items-center rounded-sm border px-1 text-[11px] font-semibold tabular-nums ${
                    i === 0 ? 'border-accent text-accent border-dashed' : 'border-card-line text-t2'
                  }`}
                >
                  {i + 1}
                </span>
                <span className="min-w-0">
                  <span className="line-clamp-2 font-medium">{change.summary}</span>
                  <span className="text-secondary text-t3 block truncate">
                    {sourceLabels[change.source]} · {clock(ms(change.occurred_at))} · {who}
                  </span>
                  <span aria-hidden="true" className="bg-tile mt-1.5 block h-1.5 rounded-sm">
                    <span
                      className={`block h-full rounded-sm ${i === 0 ? 'bg-accent' : 'bg-edge'}`}
                      style={{ width: `${String((cause.score / best) * 100)}%` }}
                    />
                  </span>
                </span>
                <span className="tabular-nums" aria-label={`${String(cause.score)} points`}>
                  {cause.score}
                </span>
              </button>
            </li>
          );
        })}
      </ol>
      {ranked[0] && ranked[0].reasons.length > 0 && (
        <p className="text-t3 border-line m-0 border-t px-3 py-2 leading-snug">
          Why #1:{' '}
          {ranked[0].reasons
            .map((r) => `${r.text} (${r.points > 0 ? '+' : ''}${String(r.points)})`)
            .join('; ')}
          .
        </p>
      )}
    </>
  );
}

const statusWord: Record<HealthStatus, string> = {
  healthy: '',
  affected: 'Affected',
  failing: 'Failing',
};

const nodeTone: Record<HealthStatus, string> = {
  healthy: 'bg-card border-card-line group-hover:border-edge',
  affected: 'bg-card-affected border-affected border-[1.5px]',
  failing: 'bg-card-failing border-failing border-[1.5px]',
};

const iconTone: Record<HealthStatus, string> = {
  healthy: 'stroke-t1',
  affected: 'stroke-affected',
  failing: 'stroke-failing',
};

const ordinal = (n: number) =>
  `${String(n)}${n % 10 === 1 && n % 100 !== 11 ? 'st' : n % 10 === 2 && n % 100 !== 12 ? 'nd' : n % 10 === 3 && n % 100 !== 13 ? 'rd' : 'th'}`;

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
export const kindIcon = (kind: string) =>
  KIND_ICONS.find(([test]) => test.test(kind))?.[1] ?? WORKLOAD_ICON;

/** The badge on an unhealthy card: a cross for failing, a bang for affected. */
const BADGE: Record<Exclude<HealthStatus, 'healthy'>, string> = {
  failing: 'M5.4 5.4l5.2 5.2M10.6 5.4l-5.2 5.2',
  affected: 'M8 4.6v3.8M8 11v.4',
};

const ZOOM_STEPS = [0.6, 0.75, 0.9, 1, 1.15, 1.3, 1.5];

export function ServiceMap({
  replay,
  changes,
  t,
  selected,
  alerted,
  cause,
  events,
  onSelect,
  panel,
  bare = false,
  title,
  focus,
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
  /** A card was picked; `open` keeps its details open rather than toggling them. */
  onSelect: (id: string, open?: boolean) => void;
  /** Details of the picked card, floating over the map's corner. */
  panel?: ReactNode;
  /** A small map in another screen, without the bar of apps and the key. */
  bare?: boolean;
  /** The panel's title, at the start of the bar above the map. */
  title?: ReactNode;
  /** The services to draw until the reader asks for all; all when empty or left out. */
  focus?: ReadonlySet<string>;
}) {
  // Marker ids go in url(#…), where useId's punctuation doesn't parse.
  const markers = `map${useId().replace(/[^\w-]/g, '')}`;
  const [measure, available] = useWidth();
  /** 1 fits the map to the panel; the buttons step above and below it. */
  const [zoom, setZoom] = useState(1);
  /** The app the reader chose to look at; the others fade. */
  const [focusApp, setFocusApp] = useState<string>();
  /** Whether the list of what needs attention is open. */
  const [attention, setAttention] = useState(false);
  /** Whether the reader asked for every service, not only those near the trouble. */
  const [everything, setEverything] = useState(false);
  const scroller = useRef<HTMLDivElement | null>(null);
  const faded = (s: MapService | undefined) =>
    focusApp !== undefined && s !== undefined && s.project !== focusApp;
  /** Services whose health is recorded, so healthy can be said of them. */
  const watched = new Set(replay.health.map((h) => h.service));
  const worstOf = (members: readonly MapService[]) =>
    members
      .map((m) => status(m).status)
      .reduce<HealthStatus>(
        (w, st) => (st === 'failing' || w === 'failing' ? 'failing' : st === 'affected' ? st : w),
        'healthy',
      );
  const narrowed = !everything && focus !== undefined && focus.size > 0;
  // The picked card always stays, so what the reader came for is on the map.
  const shown = narrowed
    ? replay.services.filter((s) => focus.has(s.id) || s.id === selected)
    : replay.services;
  const byId = new Map(shown.map((s) => [s.id, s]));
  const status = (s: MapService) => statusAt(replay, s, t);
  // Hidden cards leave no holes: each column of an app closes up, in order.
  const rowOf = new Map<string, number>();
  const taken = new Map<string, number>();
  for (const s of [...shown].sort((a, b) => a.row - b.row)) {
    const slot = `${s.project ?? ''}|${String(s.column)}`;
    const at = taken.get(slot) ?? 0;
    rowOf.set(s.id, at);
    taken.set(slot, at + 1);
  }
  const row = (s: MapService) => rowOf.get(s.id) ?? s.row;
  /** Unhealthy services, first to go unhealthy first: how the trouble spread. */
  const order = failureOrder(replay, t);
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
  const first = shown.some((s) => s.column === 0) ? 0 : 1;
  const last = Math.max(first, ...shown.map((s) => s.column));
  const columns = last - first + 1;
  // One band per app, stacked; without apps, one band and no box.
  const names = [...new Set(shown.flatMap((s) => (s.project ? [s.project] : [])))];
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
    const members = shown.filter((s) => s.project === name);
    const rows = Math.max(1, ...members.map((s) => row(s) + 1));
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
    // Columns are laid out upstream first; the map reads the other way, as
    // the mock does: what calls on the left, what it calls on the right,
    // and things outside the cluster last.
    x: (s) => PAD + (last - s.column) * columnW,
    y: (s) => (bandOf.get(s.id)?.top ?? TOP) + (grouped ? GROUP_HEAD : 0) + row(s) * ROW_H,
  };
  const { x, y } = geometry;
  const width = PAD * 2 + (columns - 1) * columnW + cardW;
  const height = next - (grouped ? GROUP_GAP : 0) + PAD;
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
    // Drawn from the caller to what it calls, the way the services file
    // names it. An arrow only ever means "calls"; a change shows on its card.
    const path = linkPath(b, a, geometry);
    return [
      {
        from,
        to,
        tone,
        onChain,
        ...path,
      },
    ];
  });
  links.sort(
    (p, q) =>
      Number(p.onChain) - Number(q.onChain) || TONES.indexOf(p.tone) - TONES.indexOf(q.tone),
  );
  // A repository's dashed line to what its merges rolled out to, where the flow starts.
  const deploys = (replay.deploys ?? []).flatMap(([repo, to]) => {
    const a = byId.get(repo);
    const b = byId.get(to);
    if (!a || !b) return [];
    const tone: Tone = repo === selected || to === selected ? 'selected' : 'edge';
    return [{ repo, to, tone, ...deployPath(a, b, geometry, shown) }];
  });
  const step = (dir: number) => {
    const at = ZOOM_STEPS.indexOf(zoom);
    setZoom(ZOOM_STEPS[Math.min(ZOOM_STEPS.length - 1, Math.max(0, at + dir))] ?? 1);
  };

  return (
    <section
      aria-label="Service map"
      className="flex min-h-0 min-w-0 flex-1 flex-col max-md:h-[60dvh]"
    >
      {!bare && (
        <MapBar
          title={title}
          hidden={replay.services.length - shown.length}
          narrowed={narrowed}
          canNarrow={focus !== undefined && focus.size > 0}
          onEverything={setEverything}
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
      )}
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
              setAttention(false);
              onSelect(id, true);
            }}
            onClose={() => {
              setAttention(false);
            }}
          />
        )}
        {!attention && panel}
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
              {grouped &&
                bands.map((band) => {
                  const worst = worstOf(band.members);
                  return (
                    <section
                      key={band.name}
                      aria-label={`App ${band.name ?? ''}`}
                      className={`absolute rounded-xl border transition-opacity ${
                        worst === 'failing'
                          ? 'border-failing/45 bg-failing/[0.035]'
                          : worst === 'affected'
                            ? 'border-affected/40 bg-affected/[0.03]'
                            : 'border-line bg-t1/[0.018] hover:border-card-line'
                      } ${focusApp !== undefined && band.name !== focusApp ? 'opacity-40' : ''}`}
                      style={{
                        left: `${String(PAD - 20)}px`,
                        width: `${String(width - 2 * (PAD - 20))}px`,
                        top: `${String(band.top)}px`,
                        height: `${String(band.h)}px`,
                      }}
                    >
                      <h3 className="absolute inset-x-4 top-2.5 flex items-center justify-between gap-2 text-[14.5px] font-semibold">
                        {band.name}
                        {worst === 'healthy' && band.members.some((m) => watched.has(m.id)) && (
                          <span className="text-healthy flex items-center gap-1.5 text-[12.5px]">
                            <span aria-hidden="true" className="bg-healthy size-2 rounded-full" />
                            Healthy
                          </span>
                        )}
                        {worst !== 'healthy' && (
                          <span
                            className={`flex items-center gap-1.5 text-[12.5px] ${statusText[worst]}`}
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
                    </section>
                  );
                })}
              {grouped &&
                bands.flatMap((band) =>
                  areasOf(band.members, geometry).map((a) => (
                    <div
                      key={`${band.name ?? ''}-${a.area}`}
                      role="group"
                      aria-label={`${a.name} in ${band.name ?? ''}`}
                      data-area={a.area}
                      className={`border-card-line bg-t1/[0.02] pointer-events-none absolute rounded-lg border border-dashed transition-opacity ${
                        focusApp !== undefined && band.name !== focusApp ? 'opacity-40' : ''
                      }`}
                      style={{
                        left: `${String(a.left)}px`,
                        top: `${String(a.top)}px`,
                        width: `${String(a.width)}px`,
                        height: `${String(a.height)}px`,
                      }}
                    >
                      <span
                        title={a.place === undefined ? a.name : `${a.name}, ${a.place}`}
                        className="text-t3 absolute top-1 right-2.5 left-2 flex items-center gap-1.5 text-[11.5px]"
                      >
                        <svg
                          aria-hidden="true"
                          viewBox="0 0 16 16"
                          className="size-3.5 shrink-0 fill-none stroke-current stroke-[1.4]"
                          strokeLinecap="round"
                          strokeLinejoin="round"
                        >
                          <path d={areaIcon(a.area)} />
                        </svg>
                        <span className="text-t2 shrink-0 font-semibold">{a.name}</span>
                        {a.place !== undefined && <span className="truncate">{a.place}</span>}
                      </span>
                    </div>
                  )),
                )}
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
                {deploys.map((link) => (
                  <path
                    key={`deploy-${link.repo}-${link.to}`}
                    data-link="deploys"
                    d={link.d}
                    fill="none"
                    stroke={TONE_COLOR[link.tone]}
                    strokeWidth={1.4}
                    strokeDasharray="4 4"
                    strokeLinecap="round"
                    markerEnd={arrow(link.tone)}
                    opacity={faded(byId.get(link.repo)) && faded(byId.get(link.to)) ? 0.15 : 0.8}
                  />
                ))}
                {links.map((link) => {
                  return (
                    <g
                      key={`${link.from}-${link.to}`}
                      opacity={
                        faded(byId.get(link.from)) && faded(byId.get(link.to))
                          ? 0.15
                          : (chain.size > 0 && !link.onChain) ||
                              // A quiet call between apps crosses their boxes,
                              // so it recedes rather than reading as part of either.
                              (link.tone === 'edge' &&
                                !link.onChain &&
                                bandOf.get(link.from) !== bandOf.get(link.to))
                            ? 0.4
                            : 1
                      }
                    >
                      <path
                        d={link.d}
                        fill="none"
                        stroke={TONE_COLOR[link.tone]}
                        strokeWidth={link.onChain ? 2.5 : link.tone === 'edge' ? 1.6 : 2}
                        strokeLinecap="round"
                        strokeLinejoin="round"
                        markerEnd={arrow(link.tone)}
                      />
                    </g>
                  );
                })}
              </svg>
              {shown.map((s) => {
                const now = status(s);
                const change = recent(s);
                const fresh = change !== undefined && now.status === 'healthy';
                const place = order.indexOf(s.id) + 1;
                return (
                  <button
                    key={s.id}
                    type="button"
                    aria-pressed={s.id === selected}
                    title={change ? `${clock(ms(change.occurred_at))} ${change.summary}` : s.kind}
                    onClick={() => {
                      setAttention(false);
                      onSelect(s.id);
                    }}
                    style={{
                      left: `${String(x(s))}px`,
                      top: `${String(y(s))}px`,
                      width: `${String(cardW)}px`,
                      height: `${String(CARD_H)}px`,
                    }}
                    className={`group absolute flex flex-col items-center text-center ${
                      faded(s) ? 'opacity-40' : ''
                    }`}
                  >
                    <span
                      className={`relative grid shrink-0 place-items-center rounded-full border group-aria-pressed:ring-2 group-aria-pressed:ring-accent group-aria-pressed:ring-offset-2 group-aria-pressed:ring-offset-page ${
                        fresh ? 'bg-card border-accent border-[1.5px]' : nodeTone[now.status]
                      } ${s.id === cause ? 'outline-accent outline-2 outline-offset-[5px] outline-dashed' : ''}`}
                      style={{ width: `${String(2 * R)}px`, height: `${String(2 * R)}px` }}
                    >
                      <svg
                        aria-hidden="true"
                        viewBox="0 0 16 16"
                        className={`size-[18px] fill-none stroke-[1.4] ${
                          fresh ? 'stroke-accent' : iconTone[now.status]
                        }`}
                        strokeLinecap="round"
                        strokeLinejoin="round"
                      >
                        <path d={kindIcon(s.kind)} />
                      </svg>
                      {now.status !== 'healthy' && place > 0 && (
                        <span
                          aria-hidden="true"
                          title={`${ordinal(place)} to go unhealthy`}
                          className={`ring-page absolute -right-2 -bottom-1 grid h-[18px] min-w-[18px] place-items-center rounded-full px-1 text-[11px] leading-none font-bold ring-2 ${
                            now.status === 'failing'
                              ? 'bg-lane-failing text-white'
                              : 'bg-lane-affected text-black'
                          }`}
                        >
                          {place}
                        </span>
                      )}
                    </span>
                    {s.id === cause && (
                      <span
                        aria-hidden="true"
                        className="bg-accent text-on-accent absolute -top-[13px] left-1/2 -translate-x-1/2 rounded-full px-2 text-[10.5px] leading-[16px] font-semibold whitespace-nowrap"
                      >
                        Likely cause
                      </span>
                    )}
                    <span className="mt-1.5 w-full truncate text-[13px] leading-tight font-semibold">
                      {s.name}
                      {s.id === cause && <span className="sr-only">, likely cause</span>}
                      {now.status !== 'healthy' && (
                        <span className="sr-only">
                          , {statusWord[now.status]}
                          {place > 0 ? `, ${ordinal(place)} to go unhealthy` : ''}:
                        </span>
                      )}
                    </span>
                    {/* One line, so nodes keep their size; the details have it all. */}
                    <span
                      className={`mt-0.5 w-full truncate text-[11.5px] leading-tight ${
                        fresh
                          ? 'text-accent'
                          : now.status === 'healthy'
                            ? watched.has(s.id)
                              ? 'text-healthy'
                              : 'text-t3'
                            : `font-semibold ${statusText[now.status]}`
                      }`}
                    >
                      {fresh ? `Changed at ${clock(ms(change.occurred_at))}` : now.text}
                    </span>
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

/** The bar above the map: the count of what's unhealthy, which opens the
 * list of it, and what the map's marks mean. The app picker goes to the page
 * toolbar. */
function MapBar({
  title,
  hidden,
  narrowed,
  canNarrow,
  onEverything,
  apps,
  focus,
  failing,
  affected,
  open,
  onOpen,
  onFocus,
}: {
  title: ReactNode;
  /** How many services aren't drawn. */
  hidden: number;
  /** Only the services near the trouble are drawn. */
  narrowed: boolean;
  /** There was trouble, so the map can draw only what's near it. */
  canNarrow: boolean;
  onEverything: (everything: boolean) => void;
  apps: { name: string; worst: HealthStatus }[];
  focus: string | undefined;
  failing: number;
  affected: number;
  open: boolean;
  onOpen: (open: boolean) => void;
  onFocus: (name: string | undefined) => void;
}) {
  return (
    <div className="flex min-h-8 flex-wrap items-center gap-x-4 gap-y-1 py-1 pr-2 pl-3">
      {title}
      {canNarrow && (hidden > 0 || !narrowed) && (
        <span className="text-t3 flex items-center gap-2 text-[12px]">
          {narrowed
            ? `What went wrong and its neighbours. ${String(hidden)} more hidden.`
            : 'Every service.'}
          <button
            type="button"
            onClick={() => {
              onEverything(narrowed);
            }}
            className="text-accent hover:underline"
          >
            {narrowed ? 'Show all' : 'Only what went wrong'}
          </button>
        </span>
      )}
      {apps.length > 1 && (
        <PageTools>
          <Variable
            label="App"
            value={focus ?? ''}
            onChange={(name) => {
              onFocus(name === '' ? undefined : name);
            }}
          >
            <option value="">All</option>
            {apps.map((app) => (
              <option key={app.name} value={app.name}>
                {app.worst === 'healthy' ? app.name : `${app.name} (${statusWord[app.worst]})`}
              </option>
            ))}
          </Variable>
        </PageTools>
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
          className="group ml-auto flex gap-1.5 rounded-sm"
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
                className={`flex h-6 items-center gap-1.5 rounded-sm px-2 text-[12px] font-medium group-hover:brightness-110 group-aria-expanded:ring-1 group-aria-expanded:ring-current ${
                  kind === 'failing' ? 'bg-failing-bg text-failing' : 'bg-affected-bg text-affected'
                }`}
              >
                <EventGlyph kind={kind} />
                {String(n)} {kind}
              </span>
            ))}
        </button>
      ) : (
        <span className="bg-healthy-bg text-healthy ml-auto flex h-6 items-center rounded-sm px-2 text-[12px] font-medium">
          Everything healthy
        </span>
      )}
      <ul
        aria-label="What the map shows"
        className="text-t3 order-last flex flex-wrap items-center gap-x-3 gap-y-1 text-xs max-lg:basis-full max-md:hidden 2xl:order-none"
      >
        <li className="flex items-center gap-1.5">
          <svg aria-hidden="true" viewBox="0 0 20 8" className="h-2 w-5">
            <path d="M1 4h13" className="stroke-edge" strokeWidth="1.6" />
            <path d="M13 1l5 3-5 3z" className="fill-edge" />
          </svg>
          Calls
        </li>
        <li className="flex items-center gap-1.5">
          <svg aria-hidden="true" viewBox="0 0 20 8" className="h-2 w-5">
            <path d="M1 4h13" className="stroke-edge" strokeWidth="1.4" strokeDasharray="3 3" />
            <path d="M13 1l5 3-5 3z" className="fill-edge" />
          </svg>
          Deploys
        </li>
        <li className="flex items-center gap-1.5">
          <span aria-hidden="true" className="border-accent size-3 rounded-full border-[1.5px]" />
          Just changed
        </li>
        <li className="flex items-center gap-1.5">
          <span
            aria-hidden="true"
            className="outline-accent size-3 rounded-full outline-dashed outline-1 outline-offset-1"
          />
          Likely cause
        </li>
        <li className="flex items-center gap-1.5">
          <span
            aria-hidden="true"
            className="border-failing bg-card-failing size-3 rounded-full border-[1.5px]"
          />
          Failing
        </li>
        <li className="flex items-center gap-1.5">
          <span
            aria-hidden="true"
            className="border-affected bg-card-affected size-3 rounded-full border-[1.5px]"
          />
          Affected
        </li>
        <li className="flex items-center gap-1.5">
          <span aria-hidden="true" className="flex gap-0.5">
            {[1, 2, 3].map((k) => (
              <span
                key={k}
                className="bg-lane-failing grid size-3.5 place-items-center rounded-full text-[9px] leading-none font-bold text-white"
              >
                {k}
              </span>
            ))}
          </span>
          Order they went unhealthy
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

/**
 * The picked card's details, floating over the map: what it is, how it is
 * at the moment shown (and now, when that differs), every change to it in
 * the window, and changes upstream of it.
 */
function Inspector({
  replay,
  changes,
  node,
  t,
  health,
  focus,
  onPick,
  onClose,
}: {
  replay: Replay;
  changes: Change[];
  node: MapService;
  t: number;
  health: boolean;
  focus: string | undefined;
  onPick: (node: string, change: string) => void;
  onClose: () => void;
}) {
  const end = ms(replay.end);
  const then = statusAt(replay, node, t);
  const now = statusAt(replay, node, end);
  const newest = (a: Change, b: Change) => ms(b.occurred_at) - ms(a.occurred_at);
  /** Every change to this node in the window, oldest first. */
  const mine = changes
    .filter((c) => nodeFor(replay, c)?.id === node.id)
    .sort((a, b) => ms(a.occurred_at) - ms(b.occurred_at));
  const picked = mine.find((c) => c.id === focus);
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
  const where = node.project === undefined ? node.kind : `${node.kind} in ${node.project}`;

  return (
    <aside
      aria-label={`Details of ${node.name}`}
      className="bg-panel/95 border-card-line absolute top-3 right-3 z-20 grid max-h-[calc(100%-24px)] w-[290px] content-start gap-2.5 overflow-auto rounded-xl border p-3.5 shadow-xl backdrop-blur-md max-md:static max-md:m-3 max-md:w-auto max-md:shadow-none"
    >
      <header className="grid grid-cols-[auto_minmax(0,1fr)_auto] items-center gap-2.5">
        <span className="bg-tile grid size-[34px] place-items-center rounded-lg">
          <svg
            aria-hidden="true"
            viewBox="0 0 16 16"
            className="stroke-t1 size-[18px] fill-none stroke-[1.4]"
            strokeLinecap="round"
            strokeLinejoin="round"
          >
            <path d={kindIcon(node.kind)} />
          </svg>
        </span>
        <div className="min-w-0">
          <h3 className="text-title m-0 leading-tight font-semibold break-words">{node.name}</h3>
          <p className="text-secondary text-t3 m-0">{where}</p>
        </div>
        <button
          type="button"
          aria-label="Close"
          onClick={onClose}
          className="hover:bg-hover text-t3 grid size-7 place-items-center rounded-md"
        >
          ×
        </button>
      </header>
      {health && (
        <div className="flex flex-col gap-0.5">
          <p
            className={`m-0 flex items-start gap-2 font-semibold ${
              then.status === 'healthy' ? '' : statusText[then.status]
            }`}
          >
            {then.status !== 'healthy' && <EventGlyph kind={then.status} />}
            <span className="line-clamp-3" title={then.text}>
              {then.status === 'healthy' ? 'Healthy' : statusWord[then.status]}: {then.text}
            </span>
          </p>
          {(now.status !== then.status || now.text !== then.text) && (
            <p className="text-secondary text-t3 m-0">
              Latest, {clock(end)}:{' '}
              {now.status === 'healthy' ? 'healthy' : statusWord[now.status].toLowerCase()},{' '}
              {now.text}
            </p>
          )}
        </div>
      )}
      <section aria-label={`Changes to ${node.name}`} className="flex flex-col gap-1">
        <h4 className="text-secondary text-t3 m-0 font-semibold">Changes</h4>
        {mine.length ? (
          <ol className="m-0 flex list-none flex-col gap-0.5 p-0">
            {mine.map((change) => {
              const later = ms(change.occurred_at) > t;
              const open = change.id === picked?.id;
              const lines = open ? diffLines(change.diff) : [];
              return (
                <li key={change.id}>
                  <button
                    type="button"
                    aria-pressed={open}
                    onClick={() => {
                      onPick(node.id, change.id);
                    }}
                    className={`hover:bg-hover aria-pressed:bg-tint flex w-full gap-2.5 rounded-md px-1.5 py-1 text-left ${
                      later ? 'opacity-50' : ''
                    }`}
                  >
                    <span className="text-t3 tabular-nums">{formatWhen(change.occurred_at)}</span>
                    <span className="min-w-0">
                      <span className="line-clamp-2">{change.summary}</span>
                      <span className="text-secondary text-t3 block">
                        {change.actor === 'unknown'
                          ? 'who is unknown'
                          : `by ${shortActor(change.actor)}`}
                        {later && `, after ${clock(t)}`}
                      </span>
                    </span>
                  </button>
                  {lines.length > 0 && (
                    <div className="border-line bg-well mt-1 rounded-lg border px-2.5 py-2 font-mono text-xs leading-relaxed break-all">
                      {lines.map((line, i) => (
                        <div key={i}>
                          <span className="text-t3">{line.sign}</span> {line.text}
                        </div>
                      ))}
                    </div>
                  )}
                </li>
              );
            })}
          </ol>
        ) : (
          <p className="text-t3 m-0">No changes in the last 2 hours.</p>
        )}
      </section>
      {above.length > 0 && (
        <section aria-label="Upstream changes" className="flex flex-col gap-1">
          <h4 className="text-secondary text-t3 m-0 font-semibold">Upstream</h4>
          <ol className="m-0 flex list-none flex-col gap-0.5 p-0">
            {above.map(({ change, node: at, path }) => (
              <li key={change.id}>
                <button
                  type="button"
                  onClick={() => {
                    onPick(at.id, change.id);
                  }}
                  className="hover:bg-hover flex w-full gap-2.5 rounded-md px-1.5 py-1 text-left"
                >
                  <span className="text-t3 tabular-nums">{formatWhen(change.occurred_at)}</span>
                  <span className="min-w-0">
                    <span className="line-clamp-2">{change.summary}</span>
                    <span className="text-secondary text-t3 block">
                      {path.map((id) => names.get(id) ?? id).join(' → ')}
                    </span>
                  </span>
                </button>
              </li>
            ))}
          </ol>
        </section>
      )}
      <a href="?screen=changes" className="text-accent self-start font-semibold hover:underline">
        Open in Changes
      </a>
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

/** Marker rows on the changes lane, so markers close in time don't overlap.
 * Two, so the lane stays short; past that, changes fold together, and an
 * alert or likely cause that can't fold opens another row. */
const MARKER_ROW = 24;
const MARKER_ROWS = 2;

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

  // A marker's width follows its words: 11px semibold runs about 7px a
  // character, with 14px of padding and border, and a likely cause's rank
  // adds its number and a gap.
  interface Item extends Marker {
    at: number;
    tag: string;
    set?: ChangeSet;
    alert?: Replay['alerts'][number];
  }
  const markers: Item[] = [
    ...sets.map((set): Item => {
      const tag = set.sources.map((source) => SOURCE_TAG[source]).join('+');
      const ranked = rank.has(set.id);
      return {
        set,
        tag,
        at: ms(set.startedAt),
        x: share(ms(set.startedAt)) * track,
        width: 14 + tag.length * 7 + (ranked ? 11 : 0),
        folds: !ranked,
        hosts: true,
        kind: 'change',
      };
    }),
    ...replay.alerts
      .filter((alert) => inView(ms(alert.fired_at)))
      .map((alert): Item => ({
        alert,
        tag: 'Alert',
        at: ms(alert.fired_at),
        x: share(ms(alert.fired_at)) * track,
        width: 46,
        folds: true,
        hosts: true,
        kind: 'alert',
      })),
  ];
  // Before the track is measured, as in tests, every marker sits in one row.
  const placed = (
    track === 0
      ? markers.map((m) => ({ ...m, row: 0, more: [] as Item[] }))
      : placeMarkers(markers, MARKER_ROWS)
  ).map((m) => ({
    ...m,
    more: m.more.flatMap((f) => (f.set ? [f.set] : [])),
    alsoFired: m.more.flatMap((f) => (f.alert ? [f.alert] : [])),
  }));
  const rowCount = Math.max(0, ...placed.map((m) => m.row + 1));
  const lane = Math.max(1, rowCount) * MARKER_ROW + 4;

  return (
    <section
      aria-label="Time slider"
      className="bg-panel border-line max-h-[45%] shrink-0 overflow-auto rounded-md border pt-2 pr-4 pb-2 pl-3 max-md:h-auto! max-md:max-h-none"
      style={height === undefined ? undefined : { height: `${String(height)}px` }}
    >
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
        <h3 className="m-0 text-[13px] font-semibold">
          Timeline{' '}
          <span className="text-t3 font-normal">
            health and changes, {clock(begin)} to {clock(end)}
          </span>
        </h3>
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
            className="bg-accent grid h-8 w-10 place-items-center rounded-sm hover:opacity-90 max-md:h-11 max-md:w-12"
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
        <div
          role="group"
          aria-label="Replay speed"
          className="border-card-line flex overflow-hidden rounded-sm border"
        >
          {[1, 2, 5].map((v) => (
            <button
              key={v}
              type="button"
              aria-pressed={v === speed}
              onClick={() => {
                onSpeed(v);
              }}
              className="text-t2 aria-pressed:bg-hover aria-pressed:text-t1 hover:bg-hover bg-surface min-h-8 px-2.5 font-medium max-md:min-h-10"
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
          <div
            role="group"
            aria-label="Timeline shows"
            className="border-card-line flex overflow-hidden rounded-sm border"
          >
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
                className="text-t2 aria-pressed:bg-hover aria-pressed:text-t1 hover:bg-hover bg-surface min-h-8 px-2.5 font-medium max-md:min-h-10"
              >
                {label}
              </button>
            ))}
          </div>
        )}
      </div>

      <div className="mt-1.5 grid grid-cols-[128px_minmax(0,1fr)] max-md:grid-cols-[76px_minmax(0,1fr)]">
        <div className="text-secondary text-t2 pt-6">
          <div style={{ height: `${String(lane)}px`, lineHeight: `${String(lane)}px` }}>
            Changes
          </div>
          {lanes.map((s) => (
            <div key={s.id} title={s.name} className="h-6 truncate pr-2 leading-6">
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
            <Lane
              key={s.id}
              replay={replay}
              service={s}
              pct={pct}
              px={(from, to) => (share(to) - share(from)) * track}
            />
          ))}
          {alertSpans(replay, begin, end).map(({ from, to }) => (
            <div
              key={`band${String(from)}`}
              aria-hidden="true"
              style={{ left: pct(from), width: pct(begin + to - from) }}
              className="bg-lane-failing/8 border-failing/40 pointer-events-none absolute top-6 bottom-5 rounded-sm border-x"
            />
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
            className="bg-side/60 pointer-events-none absolute top-6 right-0 bottom-5"
            style={{ left: pct(t) }}
          />
          {/* Each marker's dashed line down through the lanes, as a graph marks an annotation. */}
          {lanes.length > 0 &&
            placed.map(({ set, alert, at, row }) => (
              <div
                key={`line${set?.id ?? alert?.fired_at ?? ''}${alert?.service ?? ''}`}
                aria-hidden="true"
                style={{ left: pct(at), top: `${String(47 + row * MARKER_ROW)}px` }}
                className={`pointer-events-none absolute bottom-5 border-l border-dashed ${
                  alert ? 'border-lane-failing/60' : 'border-accent/45'
                }`}
              />
            ))}
          {placed.map(({ set, alert, at, tag, row, more, alsoFired }) => {
            if (alert) {
              const label = [alert, ...alsoFired]
                .map(
                  (a) => `${clock(ms(a.fired_at))} ${alertNoun(alertTool(a.source))}: ${a.title}`,
                )
                .join(', and ');
              return (
                <button
                  key={alert.fired_at + alert.service}
                  type="button"
                  aria-label={label}
                  title={label}
                  onClick={() => {
                    onJump(at, alert.service);
                  }}
                  style={{ left: pct(at), top: `${String(27 + row * MARKER_ROW)}px` }}
                  className="bg-failing-bg text-failing absolute flex h-5 -translate-x-1/2 items-center rounded-sm px-1.5 text-[11px] leading-none font-semibold whitespace-nowrap"
                >
                  Alert
                  {alsoFired.length > 0 && (
                    <span className="ml-1 tabular-nums opacity-80">
                      +{String(alsoFired.length)}
                    </span>
                  )}
                </button>
              );
            }
            if (!set) return null;
            const first = set.events[0];
            const place = rank.get(set.id);
            const label = `${clock(at)} ${set.title}${
              place === undefined ? '' : `, likely cause ${String(place)}`
            }${more.length === 0 ? '' : `, and ${more.map((m) => `${clock(ms(m.startedAt))} ${m.title}`).join(', ')}`}`;
            const focused = set.events.some((e) => e.id === focus);
            return (
              <button
                key={set.id}
                type="button"
                aria-label={label}
                aria-pressed={focused}
                title={label}
                onClick={() => {
                  onJump(at, nodeForSet(replay, set.events)?.id, first?.id);
                }}
                style={{ left: pct(at), top: `${String(27 + row * MARKER_ROW)}px` }}
                className={`hover:bg-hover aria-pressed:bg-tint absolute flex h-5 -translate-x-1/2 items-center gap-1 rounded-sm border px-1.5 text-[11px] leading-none font-semibold whitespace-nowrap ${
                  place === 1 ? 'border-accent bg-tile' : 'bg-tile border-transparent'
                }`}
              >
                {place !== undefined && <span className="text-accent tabular-nums">{place}</span>}
                <span className="text-t2">{tag}</span>
                {more.length > 0 && (
                  <span className="text-t3 tabular-nums">+{String(more.length)}</span>
                )}
              </button>
            );
          })}
          <div
            className="bg-accent pointer-events-none absolute top-3.5 bottom-5 -ml-px w-0.5"
            style={{ left: pct(t) }}
          />
          <div className="text-secondary text-t3 flex h-5 justify-between leading-5 tabular-nums">
            {tickLabels(ticks).map((label, i) => (
              <span key={ticks[i]} className={i === 1 || i === 2 ? 'max-md:hidden' : undefined}>
                {label}
              </span>
            ))}
          </div>
        </div>
      </div>
      <div className="mt-2">
        <Legend causes={ranked.length > 0} gaps={gaps.length > 0} lanes={lanes.length > 0} />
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

/** "Alertmanager alert", or "Alert" when the tool isn't known. */
export const alertNoun = (tool: string | undefined) =>
  tool === undefined ? 'Alert' : `${tool} alert`;

/** An event in words, with who made it when it was a change. */
export function describeEvent(event: ReplayEvent): string {
  switch (event.kind) {
    case 'alert':
      return `${alertNoun(event.tool)} fired: ${event.text}`;
    case 'resolved':
      return `${alertNoun(event.tool)} resolved: ${event.text}`;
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
export function EventGlyph({ kind }: { kind: EventKind }) {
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
      className="group focus-visible:outline-accent relative -my-1.5 h-3 shrink-0 cursor-row-resize touch-none focus-visible:outline-2 max-md:hidden"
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
      className="bg-surface border-card-line hover:bg-hover grid size-8 place-items-center rounded-sm border max-md:size-11"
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
            <span className="bg-lane-ok h-2.5 w-4 rounded-sm" />
            Healthy
          </li>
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
  px,
}: {
  replay: Replay;
  service: MapService;
  pct: (at: number) => string;
  /** How wide a stretch of time is on the track, in pixels. */
  px: (from: number, to: number) => number;
}) {
  const spans = replay.health.filter((h) => h.service === service.id);
  const label = `${service.name}: ${spans
    .map((h) => `${h.status}, ${h.text}, from ${formatWhen(h.from)} to ${formatWhen(h.to)}`)
    .join('; ')}`;
  return (
    <div role="img" aria-label={label} title={label} className="relative h-6 overflow-hidden">
      <div className={`absolute top-1 right-0 left-0 h-4 rounded-sm ${laneColor.healthy}`} />
      {spans.map((h) => (
        <div
          key={h.from}
          className={`text-secondary text-on-lane absolute top-1 h-4 overflow-hidden rounded-sm px-1 leading-4 font-semibold whitespace-nowrap ${laneColor[h.status]}`}
          style={{
            left: pct(ms(h.from)),
            width: `calc(${pct(ms(h.to))} - ${pct(ms(h.from))})`,
          }}
        >
          {/* Words that don't fit are left to the lane's title, not clipped. */}
          {px(ms(h.from), ms(h.to)) >= h.text.length * 6.5 + 8 && h.text}
        </div>
      ))}
    </div>
  );
}
