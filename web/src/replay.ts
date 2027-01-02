import { useEffect, useState } from 'react';
import { z } from 'zod';
import {
  type Change,
  type Gap,
  HttpError,
  changeListSchema,
  changeSchema,
  fetchGaps,
  formatWhen,
  groupChangeSets,
  sourceLabels,
} from './changes.ts';

const iso = z.iso.datetime();

/** What someone recorded about an alert afterwards. */
const findingSchema = z.object({
  /** The id of the change that caused it. */
  cause_change: z.string().optional(),
  /** The cause in words. */
  cause: z.string().optional(),
  resolution: z.string().optional(),
  recorded_by: z.string(),
  recorded_at: iso,
});

export type Finding = z.infer<typeof findingSchema>;

const mapServiceSchema = z.object({
  id: z.string(),
  name: z.string(),
  kind: z.string(),
  column: z.number().int().min(0),
  row: z.number().int().min(0),
  service: z.string().optional(),
  resource: z.string().optional(),
  /** The app the node is part of. With it, the map draws a box per app. */
  project: z.string().optional(),
  /** Where it lives: a workload's cluster, or an AWS resource's account and region. */
  cluster: z.string().optional(),
  account: z.string().optional(),
  region: z.string().optional(),
  healthy: z.string(),
});

const replaySchema = z.object({
  start: iso,
  end: iso,
  services: z.array(mapServiceSchema),
  links: z.array(z.tuple([z.string(), z.string()])),
  /** A repository and what its merges rolled out to, drawn before the services they deploy. */
  deploys: z.array(z.tuple([z.string(), z.string()])).optional(),
  /** The service each resource the services file lists belongs to, by resource. */
  owners: z.record(z.string(), z.string()).optional(),
  health: z.array(
    z.object({
      service: z.string(),
      from: iso,
      to: iso,
      status: z.enum(['affected', 'failing']),
      text: z.string(),
    }),
  ),
  alerts: z.array(
    z.object({
      /** The stored alert, whose causes can be ranked. */
      id: z.number().int().optional(),
      /** The tool that sent it, such as alertmanager. */
      source: z.string().optional(),
      service: z.string(),
      title: z.string(),
      fired_at: iso,
      resolved_at: iso.optional(),
      /** The latest finding recorded about it. */
      finding: findingSchema.optional(),
    }),
  ),
});

const workloadFields = {
  cluster: z.string(),
  namespace: z.string(),
  workload_kind: z.string(),
  workload: z.string(),
  service: z.string(),
  /** The workload's `app.kubernetes.io/part-of` label. */
  project: z.string().optional(),
  text: z.string(),
};

const alertListSchema = z.object({
  alerts: z.array(
    z.object({
      id: z.number().int(),
      /** The tool that sent it, such as alertmanager. */
      source: z.string().optional(),
      name: z.string(),
      summary: z.string(),
      service: z.string().optional(),
      started_at: iso,
      ended_at: iso.optional(),
      finding: findingSchema.optional(),
    }),
  ),
});

export type RecordedAlert = z.infer<typeof alertListSchema>['alerts'][number];

const healthListSchema = z.object({
  spans: z.array(
    z.object({
      ...workloadFields,
      status: z.enum(['affected', 'failing']),
      from: iso,
      to: iso.optional(),
    }),
  ),
  workloads: z.array(
    z.object({ ...workloadFields, status: z.enum(['healthy', 'affected', 'failing']), since: iso }),
  ),
});

/** Workload health an agent reported: unhealthy spans, and how each is now. */
export type HealthList = z.infer<typeof healthListSchema>;

const noHealth: HealthList = { spans: [], workloads: [] };

const linkListSchema = z.object({
  links: z.array(z.object({ from: z.string(), to: z.string() })),
  projects: z.record(z.string(), z.string()).optional(),
  resources: z.record(z.string(), z.string()).optional(),
});

/** What each service depends on, from the server's services file. */
export type ServiceLink = z.infer<typeof linkListSchema>['links'][number];

/** The app each service is part of, from the services file's `project:` keys. */
export type Projects = Readonly<Record<string, string>>;

/** The group for nodes whose dependents span apps, or that nothing places. */
export const SHARED = 'Shared';

export type Replay = z.infer<typeof replaySchema>;
export type MapService = Replay['services'][number];
export type Alert = Replay['alerts'][number];
export type HealthStatus = 'healthy' | 'affected' | 'failing';

export const ms = (time: string) => Date.parse(time);

/** A service's state at `t`. A span covers its `from` up to, not including, its `to`. */
export function statusAt(
  replay: Replay,
  service: MapService,
  t: number,
): { status: HealthStatus; text: string } {
  // A span still open at the end of the window covers the end too.
  const end = ms(replay.end);
  const span = replay.health.find(
    (s) =>
      s.service === service.id &&
      ms(s.from) <= t &&
      (t < ms(s.to) || (t === end && ms(s.to) === end)),
  );
  return span
    ? { status: span.status, text: span.text }
    : { status: 'healthy', text: service.healthy };
}

/** What happened at a moment of the replay, for the caption and the attention panel. */
export type EventKind = 'change' | 'alert' | 'resolved' | 'failing' | 'affected' | 'recovered';

export interface ReplayEvent {
  at: number;
  kind: EventKind;
  text: string;
  /** Who made a change, as its source names them. */
  who?: string;
  /** The node it happened to, when it lands on one. */
  node?: string;
  /** The first change of a change set. */
  change?: string;
  /** The tool that sent an alert, as people call it. */
  tool?: string;
}

const ALERT_TOOLS: Record<string, string> = {
  alertmanager: 'Alertmanager',
  grafana: 'Grafana',
  pagerduty: 'PagerDuty',
};

/** The tool an alert came from, as people call it, when Tidemark knows it. */
export function alertTool(source: string | undefined): string | undefined {
  return source === undefined ? undefined : ALERT_TOOLS[source];
}

/**
 * Everything that happened in the window, oldest first: each change set,
 * each alert firing and resolving, and each time a node went failing or
 * affected or recovered.
 */
export function eventsOf(replay: Replay, changes: readonly Change[]): ReplayEvent[] {
  const begin = ms(replay.start);
  const end = ms(replay.end);
  const names = new Map(replay.services.map((s) => [s.id, s.name]));
  const events: ReplayEvent[] = [];
  for (const set of groupChangeSets(changes)) {
    const first = set.events[0];
    const node = nodeForSet(replay, set.events)?.id;
    events.push({
      at: ms(set.startedAt),
      kind: 'change',
      text: set.title,
      who: set.actor,
      ...(node === undefined ? {} : { node }),
      ...(first ? { change: first.id } : {}),
    });
  }
  for (const alert of replay.alerts) {
    const tool = alertTool(alert.source);
    const from = tool === undefined ? {} : { tool };
    events.push({
      at: ms(alert.fired_at),
      kind: 'alert',
      text: alert.title,
      node: alert.service,
      ...from,
    });
    if (alert.resolved_at !== undefined)
      events.push({
        at: ms(alert.resolved_at),
        kind: 'resolved',
        text: alert.title,
        node: alert.service,
        ...from,
      });
  }
  for (const span of replay.health) {
    const name = names.get(span.service) ?? span.service;
    events.push({
      at: ms(span.from),
      kind: span.status,
      text: `${name}: ${span.text}`,
      node: span.service,
    });
    const to = ms(span.to);
    const next = replay.health.some((h) => h.service === span.service && ms(h.from) === to);
    if (to < end && !next)
      events.push({ at: to, kind: 'recovered', text: `${name} recovered`, node: span.service });
  }
  return events.filter((e) => e.at >= begin && e.at <= end).sort((a, b) => a.at - b.at);
}

/** The narrowest stretch the timeline shows, so a short incident isn't a sliver. */
const MIN_FIT_MS = 10 * 60 * 1000;

/**
 * The part of the window that holds its events, with room either side, or
 * the whole window when the events fill most of it anyway.
 */
export function fitWindow(
  replay: Replay,
  events: readonly ReplayEvent[],
): { from: number; to: number } {
  const begin = ms(replay.start);
  const end = ms(replay.end);
  const whole = { from: begin, to: end };
  if (events.length === 0) return whole;
  const lo = Math.min(...events.map((e) => e.at));
  const hi = Math.max(...events.map((e) => e.at));
  const pad = Math.max(2 * 60 * 1000, (hi - lo) / 4);
  let from = Math.max(begin, lo - pad);
  let to = Math.min(end, hi + pad);
  const short = MIN_FIT_MS - (to - from);
  if (short > 0) {
    from = Math.max(begin, from - short / 2);
    to = Math.min(end, from + MIN_FIT_MS);
    from = Math.max(begin, to - MIN_FIT_MS);
  }
  return to - from > 0.6 * (end - begin) ? whole : { from, to };
}

/** The alert firing at `t` that fired last, if any. */
export function alertAt(replay: Replay, t: number): Alert | undefined {
  return replay.alerts
    .filter((a) => ms(a.fired_at) <= t && (a.resolved_at === undefined || t < ms(a.resolved_at)))
    .reduce<Alert | undefined>(
      (latest, a) => (latest && ms(latest.fired_at) > ms(a.fired_at) ? latest : a),
      undefined,
    );
}

/**
 * When any alert was firing between `begin` and `end`, as sorted spans that
 * don't overlap: the timeline shades each span once however many alerts
 * fired in it.
 */
export function alertSpans(
  replay: Replay,
  begin: number,
  end: number,
): { from: number; to: number }[] {
  const spans = replay.alerts
    .map((a) => ({
      from: Math.max(begin, ms(a.fired_at)),
      to: Math.min(end, a.resolved_at === undefined ? end : ms(a.resolved_at)),
    }))
    .filter((s) => s.from < s.to)
    .sort((a, b) => a.from - b.from);
  const merged: { from: number; to: number }[] = [];
  for (const span of spans) {
    const last = merged.at(-1);
    if (last && span.from <= last.to) last.to = Math.max(last.to, span.to);
    else merged.push({ ...span });
  }
  return merged;
}

/**
 * The links on a path from one service down to another, following links
 * the way a failure spreads. Empty when there is no such path.
 */
export function chainBetween(
  links: readonly (readonly [string, string])[],
  from: string,
  to: string,
): Set<string> {
  const came = new Map<string, string>([[from, from]]);
  const queue = [from];
  while (queue.length > 0) {
    const at = queue.shift() ?? from;
    if (at === to) break;
    for (const [a, b] of links) {
      if (a === at && !came.has(b)) {
        came.set(b, a);
        queue.push(b);
      }
    }
  }
  const chain = new Set<string>();
  if (from === to || !came.has(to)) return chain;
  for (let at = to; at !== from;) {
    const before = came.get(at) ?? from;
    chain.add(`${before}>${at}`);
    at = before;
  }
  return chain;
}

/**
 * Every service upstream of `id`, each with the path from it down to `id`:
 * `['orders-db-sg', 'orders-db', 'checkout']`. Nearest first.
 */
export function upstreamOf(
  links: readonly (readonly [string, string])[],
  id: string,
): Map<string, string[]> {
  const paths = new Map<string, string[]>([[id, [id]]]);
  const queue = [id];
  while (queue.length > 0) {
    const at = queue.shift() ?? id;
    const path = paths.get(at) ?? [at];
    for (const [a, b] of links) {
      if (b === at && !paths.has(a)) {
        paths.set(a, [a, ...path]);
        queue.push(a);
      }
    }
  }
  paths.delete(id);
  return paths;
}

/**
 * The services the map draws by default: each one unhealthy or alerted on in
 * `around`, else the whole window, what it calls and what calls it, and the
 * repositories that deploy to it. Empty when nothing went wrong, and then
 * the map draws all.
 */
export function worthShowing(replay: Replay, around?: { from: number; to: number }): Set<string> {
  const inside = (from: number, to: number) =>
    around === undefined || (from <= around.to && to >= around.from);
  const troubled = new Set([
    ...replay.health.filter((h) => inside(ms(h.from), ms(h.to))).map((h) => h.service),
    ...replay.alerts
      .filter((a) => inside(ms(a.fired_at), ms(a.resolved_at ?? replay.end)))
      .map((a) => a.service),
  ]);
  const out = new Set(troubled);
  for (const [a, b] of replay.links) {
    if (troubled.has(a)) out.add(b);
    if (troubled.has(b)) out.add(a);
  }
  for (const [repo, to] of replay.deploys ?? []) if (troubled.has(to)) out.add(repo);
  return out;
}

/** The alert that fired last at or before `t`, firing or resolved. */
export function incidentAt(replay: Replay, t: number): Alert | undefined {
  return replay.alerts
    .filter((a) => ms(a.fired_at) <= t)
    .reduce<Alert | undefined>(
      (latest, a) => (latest && ms(latest.fired_at) > ms(a.fired_at) ? latest : a),
      undefined,
    );
}

/**
 * The map node a change belongs to: the node named after the change's target
 * first, then the node for its service. A change matching neither is not drawn
 * on the map.
 */
/**
 * The card a change set belongs on: the latest of its events with a card,
 * preferring one inside a cluster, so a merge's rollout lands on the service
 * it changed rather than on its repository.
 */
export function nodeForSet(replay: Replay, events: readonly Change[]): MapService | undefined {
  const latestFirst = [...events].reverse();
  const inCluster = latestFirst.filter((e) => e.target?.cluster != null);
  for (const event of [...inCluster, ...latestFirst]) {
    const node = nodeFor(replay, event);
    if (node) return node;
  }
  return undefined;
}

export function nodeFor(replay: Replay, change: Change): MapService | undefined {
  const name = targetName(change);
  // A change from elsewhere, such as a likely cause, hasn't had its owner filled in.
  if (change.service === undefined && name !== undefined && replay.owners?.[name] !== undefined)
    return nodeFor(replay, { ...change, service: replay.owners[name] });
  return (
    replay.services.find((s) => s.resource !== undefined && s.resource === name) ??
    replay.services.find(
      (s) => s.resource === undefined && s.service !== undefined && s.service === change.service,
    ) ??
    // A Helm release's Secret joins the node of the service it is named after.
    (change.service === undefined ? replay.services.find((s) => s.id === name) : undefined)
  );
}

const patchOpSchema = z.object({
  op: z.string(),
  path: z.string(),
  value: z.unknown().optional(),
});

const show = (value: unknown) => (typeof value === 'string' ? value : JSON.stringify(value));

/**
 * JSON Patch as before-and-after lines. A `test` op carries the old value of
 * the `replace` that follows it.
 */
export function diffLines(diff: unknown): { sign: '-' | '+'; text: string }[] {
  const ops = z.array(patchOpSchema).safeParse(diff);
  if (!ops.success) return [];
  const lines: { sign: '-' | '+'; text: string }[] = [];
  for (const op of ops.data) {
    const at = op.path.split('/').filter(Boolean).join('.');
    switch (op.op) {
      case 'test':
        lines.push({ sign: '-', text: `${at}: ${show(op.value)}` });
        break;
      case 'remove':
        lines.push({ sign: '-', text: at });
        break;
      case 'add':
      case 'replace':
        lines.push({ sign: '+', text: `${at}: ${show(op.value)}` });
        break;
    }
  }
  return lines;
}

export type ReplayState =
  | { state: 'loading' }
  | {
      state: 'loaded';
      replay: Replay;
      changes: Change[];
      gaps: Gap[];
      health: boolean;
      /** The sample incident, which is the same whatever moment is asked for. */
      demo?: boolean;
    }
  | { state: 'unavailable'; reason: string }
  | { state: 'failed'; reason: string };

/** How much Replay shows when there is no demo to play. */
const WINDOW_MS = 2 * 60 * 60 * 1000;

/** A stretch of time, in milliseconds since the epoch. */
export interface Window {
  from: number;
  to: number;
}

/**
 * The window Replay shows: the last 2 hours, or for a moment older than
 * that, the 2 hours around it.
 */
export function windowFor(at: number | undefined, now: number): Window {
  if (at === undefined || at > now - WINDOW_MS) return { from: now - WINDOW_MS, to: now };
  return { from: at - WINDOW_MS / 2, to: at + WINDOW_MS / 2 };
}

/** Whether a window ends before the last 2 hours begin. */
export const isPast = (window: Window, now: number) => window.to <= now - WINDOW_MS;

/**
 * The query for a window: `since=2h` for the last 2 hours, or its ends,
 * with `until` one millisecond past the end because it is exclusive.
 */
function windowQuery(window: Window, now: number): Record<string, string> {
  return isPast(window, now)
    ? {
        since: new Date(window.from).toISOString(),
        until: new Date(window.to + 1).toISOString(),
      }
    : { since: '2h' };
}

/** Workload health from agents. A server that can't answer has none. */
async function fetchHealth(query: string, init: RequestInit): Promise<HealthList> {
  const response = await fetch(`/v1/health-spans?${query}`, init);
  if (!response.ok) return noHealth;
  return healthListSchema.parse(await response.json());
}

/** Links and apps from the services file. A server that can't answer has none. */
async function fetchLinks(
  init: RequestInit,
): Promise<{ links: ServiceLink[]; projects: Projects; resources: Projects }> {
  const response = await fetch('/v1/service-links', init);
  if (!response.ok) return { links: [], projects: {}, resources: {} };
  const { links, projects = {}, resources = {} } = linkListSchema.parse(await response.json());
  return { links, projects, resources };
}

/**
 * Changes with the service the services file's `resources:` gives them, when
 * their source names none, so an AWS change to a service's security group
 * shows on that service rather than on a node of its own.
 */
export function withOwners(
  changes: readonly Change[],
  owners: Readonly<Record<string, string>>,
): Change[] {
  return changes.map((change) => {
    const name = change.target?.name;
    const owner = name === undefined ? undefined : owners[name];
    return change.service === undefined && owner !== undefined
      ? { ...change, service: owner }
      : change;
  });
}

/**
 * Alerts from Alertmanager, Grafana or PagerDuty. A server that can't answer
 * has none, unless `strict`, when its answer is thrown.
 */
export async function fetchAlerts(
  init: RequestInit,
  query = 'since=2h',
  strict = false,
): Promise<RecordedAlert[]> {
  const response = await fetch(`/v1/alerts?${query}`, init);
  if (!response.ok) {
    if (strict) throw new Error(`the server answered ${String(response.status)}`);
    return [];
  }
  return alertListSchema.parse(await response.json()).alerts;
}

/**
 * A window as recorded: changes, workload health from agents, alerts, and
 * the links the services file names.
 */
async function recorded(init: RequestInit, shown: Window): Promise<ReplayState> {
  const now = Date.now();
  const query = new URLSearchParams(windowQuery(shown, now)).toString();
  const past = isPast(shown, now);
  const [response, gaps, health, { links, projects, resources }, alerts] = await Promise.all([
    fetch(
      `/v1/changes?${new URLSearchParams({ ...windowQuery(shown, now), limit: '1000' }).toString()}`,
      init,
    ),
    fetchGaps(query, init),
    fetchHealth(query, init),
    fetchLinks(init),
    fetchAlerts(init, query),
  ]);
  if (!response.ok) {
    return { state: 'failed', reason: `The server answered ${String(response.status)}` };
  }
  const changes = withOwners(changeListSchema.parse(await response.json()).changes, resources);
  if (
    changes.length === 0 &&
    health.workloads.length === 0 &&
    health.spans.length === 0 &&
    alerts.length === 0
  ) {
    return {
      state: 'unavailable',
      reason: past
        ? `nothing was recorded from ${formatWhen(new Date(shown.from).toISOString())} to ${formatWhen(new Date(shown.to).toISOString())}`
        : 'No changes or alerts in the last 2 hours, and no agent has reported workload health; start the server with --demo to see a sample incident',
    };
  }
  return {
    state: 'loaded',
    replay: {
      ...replayFromChanges(changes, past ? shown.to : now, health, links, alerts, projects),
      owners: resources,
    },
    changes,
    gaps,
    health: health.workloads.length > 0 || health.spans.length > 0,
  };
}

/**
 * Places nodes as a tree that reads left to right, upstream first. Nodes
 * outside the cluster take the first column. Inside it, a node sits one
 * column right of the deepest node it depends on, so every link points
 * right, and one that depends on nothing inside sits just left of the
 * nearest node that depends on it. Within a column, linked nodes come first, ordered by where what
 * they depend on sits, which keeps lines from crossing. Unlinked nodes fill
 * in below, across at least two columns.
 */
export function layOut(
  ids: readonly string[],
  outside: ReadonlySet<string>,
  flow: readonly (readonly [string, string])[],
): Map<string, { column: number; row: number }> {
  const upstream = new Map<string, string[]>();
  for (const [from, to] of flow) upstream.set(to, [...(upstream.get(to) ?? []), from]);
  const linked = new Set(flow.flat());
  const depth = new Map<string, number>();
  const depthOf = (id: string, seen: ReadonlySet<string>): number => {
    const known = depth.get(id);
    if (known !== undefined) return known;
    // A cycle in the services file stops here rather than looping.
    const inside = (upstream.get(id) ?? []).filter((up) => !outside.has(up) && !seen.has(up));
    const d = Math.max(-1, ...inside.map((up) => depthOf(up, new Set([...seen, id])))) + 1;
    depth.set(id, d);
    return d;
  };
  const column = new Map<string, number>();
  for (const id of ids) {
    if (outside.has(id)) column.set(id, 0);
    else if (linked.has(id)) column.set(id, 1 + depthOf(id, new Set()));
  }
  // A node inside that depends on nothing inside sits just left of the
  // nearest node that depends on it, rather than in the first column, so
  // its links don't have to skip columns.
  const downstream = new Map<string, string[]>();
  for (const [from, to] of flow) downstream.set(from, [...(downstream.get(from) ?? []), to]);
  for (const id of ids) {
    if (outside.has(id) || depth.get(id) !== 0) continue;
    const next = (downstream.get(id) ?? []).flatMap((to) => {
      const c = column.get(to);
      return c === undefined || outside.has(to) ? [] : [c];
    });
    if (next.length) column.set(id, Math.max(1, Math.min(...next) - 1));
  }
  const columns = Math.max(2, ...[...column.values()]);
  const place = new Map<string, { column: number; row: number }>();
  const rows: number[] = [];
  const put = (id: string, c: number) => {
    const row = rows[c] ?? 0;
    rows[c] = row + 1;
    place.set(id, { column: c, row });
  };
  for (let c = 0; c <= columns; c++) {
    const here = ids.filter((id) => linked.has(id) && column.get(id) === c);
    const anchor = (id: string) => {
      const placed = (upstream.get(id) ?? []).flatMap((up) => {
        const p = place.get(up);
        return p ? [p.row] : [];
      });
      return placed.length ? placed.reduce((a, b) => a + b, 0) / placed.length : Infinity;
    };
    for (const id of [...here].sort((a, b) => anchor(a) - anchor(b))) put(id, c);
  }
  let next = 0;
  for (const id of ids) {
    if (place.has(id)) continue;
    if (outside.has(id)) put(id, 0);
    // Highest first, which the map draws on the left.
    else put(id, columns - (next++ % columns));
  }
  return place;
}

/**
 * Columns come from the whole map, so every link points the same way, links
 * between apps included. Rows count within each app's box, in the order the
 * whole map gives them.
 */
export function layOutByProject(
  ids: readonly string[],
  outside: ReadonlySet<string>,
  flow: readonly (readonly [string, string])[],
  project: ReadonlyMap<string, string>,
  /** Nodes that start the flow, such as repositories, which all take the first column. */
  starts: ReadonlySet<string> = new Set(),
): Map<string, { column: number; row: number }> {
  const whole = layOut(ids, outside, flow);
  if (starts.size > 0) {
    const first =
      Math.max(0, ...[...whole].filter(([id]) => !starts.has(id)).map(([, p]) => p.column)) + 1;
    for (const id of starts) {
      const p = whole.get(id);
      if (p) whole.set(id, { ...p, column: first });
    }
  }
  if (project.size === 0) return whole;
  // Rows count within each app's box. Going from the first column on, a node
  // takes the row nearest the average of the rows of what leads into it
  // there, so a line runs level where it can rather than through the nodes
  // of another row.
  const neighbours = new Map<string, string[]>();
  for (const [a, b] of flow) {
    neighbours.set(a, [...(neighbours.get(a) ?? []), b]);
    neighbours.set(b, [...(neighbours.get(b) ?? []), a]);
  }
  const column = (id: string) => whole.get(id)?.column ?? 0;
  const place = new Map<string, { column: number; row: number }>();
  for (const app of new Set(ids.map((id) => project.get(id)))) {
    const members = ids.filter((id) => project.get(id) === app);
    const row = new Map<string, number>();
    const columns = [...new Set(members.map(column))].sort((a, b) => b - a);
    for (const c of columns) {
      const near = (id: string) =>
        (neighbours.get(id) ?? []).filter((n) => project.get(n) === app && row.has(n));
      const pull = (id: string) => {
        const placed = near(id).map((n) => row.get(n) ?? 0);
        return placed.length ? placed.reduce((a, b) => a + b, 0) / placed.length : undefined;
      };
      // With nothing placed to lean on, what leads furthest along comes first.
      const reach = (id: string) => Math.max(-1, ...(neighbours.get(id) ?? []).map(column));
      const here = members
        .filter((id) => column(id) === c)
        .sort(
          (a, b) =>
            (pull(a) ?? Infinity) - (pull(b) ?? Infinity) ||
            reach(b) - reach(a) ||
            (whole.get(a)?.row ?? 0) - (whole.get(b)?.row ?? 0),
        );
      let next = 0;
      for (const id of here) {
        const r = Math.max(next, Math.round(pull(id) ?? next));
        row.set(id, r);
        place.set(id, { column: c, row: r });
        next = r + 1;
      }
    }
  }
  return place;
}

/** Helm keeps each release in a Secret named after it; the map shows the release. */
const HELM_RELEASE = /^sh\.helm\.release\.v1\.(.+)\.v\d+$/;

/** The name a change's node goes by: its service, else what it changed. */
export function nodeName(change: Change): string | undefined {
  return change.service ?? targetName(change);
}

/** What a change changed, a Helm release's Secret named as the release. */
function targetName(change: Change): string | undefined {
  const name = change.target?.name;
  return name === undefined ? undefined : (HELM_RELEASE.exec(name)?.[1] ?? name);
}

/**
 * The services unhealthy at `t`, earliest to go unhealthy first. A run of
 * back-to-back spans counts from its first.
 */
export function failureOrder(replay: Replay, t: number): string[] {
  const started = new Map<string, number>();
  for (const service of new Set(replay.health.map((s) => s.service))) {
    const spans = replay.health
      .filter((s) => s.service === service)
      .map((s) => ({ from: ms(s.from), to: ms(s.to) }))
      .sort((a, b) => a.from - b.from);
    const end = ms(replay.end);
    let i = spans.findIndex((s) => s.from <= t && (t < s.to || (t === end && s.to === end)));
    if (i < 0) continue;
    let from = spans[i]?.from ?? t;
    // A span that ends within a second of the next one starting is the same run.
    while (i > 0 && (spans[i - 1]?.to ?? -Infinity) >= from - 1000) {
      i--;
      from = spans[i]?.from ?? from;
    }
    started.set(service, from);
  }
  return [...started].sort(([, a], [, b]) => a - b).map(([service]) => service);
}

/**
 * Each node's app: the one the services file names, else its workload's
 * part-of label, else its namespace. A node with none of those, such as an
 * AWS resource, joins the app of what depends on it when that is one app,
 * and the shared group otherwise. When no node names an app, nothing is
 * grouped.
 */
export function projectsOf(
  ids: readonly string[],
  own: ReadonlyMap<string, string>,
  flow: readonly (readonly [string, string])[],
): Map<string, string> {
  if (!ids.some((id) => own.has(id))) return new Map();
  const found = new Map<string, string>();
  // Follows dependents down a chain, such as a security group to a database
  // to a service. A cycle stops at the node it started from.
  const appOf = (id: string, seen: ReadonlySet<string>): string => {
    const known = own.get(id) ?? found.get(id);
    if (known !== undefined) return known;
    const dependents = flow.filter(([from, to]) => from === id && !seen.has(to));
    const apps = new Set(dependents.map(([, to]) => appOf(to, new Set([...seen, id]))));
    const [only] = apps;
    const app = apps.size === 1 && only !== undefined ? only : SHARED;
    found.set(id, app);
    return app;
  };
  return new Map(ids.map((id) => [id, appOf(id, new Set([id]))]));
}

/**
 * The demo places its nodes by hand. When they name apps, they are laid out
 * again, app by app, the way a recorded replay is.
 */
export function groupedByProject(replay: Replay): Replay {
  const own = new Map(
    replay.services.flatMap((s) => (s.project === undefined ? [] : [[s.id, s.project] as const])),
  );
  if (own.size === 0) return replay;
  const ids = replay.services.map((s) => s.id);
  const deploys = replay.deploys ?? [];
  const deploying = new Set(deploys.map(([repo]) => repo));
  // Every repository starts the flow, whether or not it deployed anything.
  const starts = new Set([
    ...deploying,
    ...replay.services.filter((s) => /^(GitHub|GitLab)$/.test(s.kind)).map((s) => s.id),
  ]);
  const outside = new Set(
    replay.services.filter((s) => s.column === 0 && !starts.has(s.id)).map((s) => s.id),
  );
  // As for a recorded replay: a repository joins the app of what it deploys
  // and starts the flow.
  const project = projectsOf(ids, own, [...replay.links, ...deploys]);
  const place = layOutByProject(
    ids,
    outside,
    [...replay.links, ...deploys.map(([repo, to]): [string, string] => [to, repo])],
    project,
    starts,
  );
  return {
    ...replay,
    services: replay.services.map((s) => ({
      ...s,
      ...place.get(s.id),
      project: project.get(s.id) ?? SHARED,
    })),
  };
}

/** Sources whose changes happen outside the cluster, drawn in the first column. */
const OUTSIDE: ReadonlySet<Change['source']> = new Set(['cloudtrail', 'terraform']);
/** Sources whose nodes are outside the cluster when they name no service: a repository. */
const REPOSITORIES: ReadonlySet<Change['source']> = new Set(['gitlab', 'github']);

/**
 * Each repository and what its merges rolled out to: the other nodes in a
 * change set that holds a change to the repository. A repository's change
 * names no service, so its node is the repository.
 */
export function deploysOf(changes: readonly Change[]): [string, string][] {
  const repoOf = (c: Change) =>
    c.service === undefined && REPOSITORIES.has(c.source) ? nodeName(c) : undefined;
  const found = new Map<string, [string, string]>();
  for (const set of groupChangeSets(changes)) {
    const repos = new Set(set.events.flatMap((e) => repoOf(e) ?? []));
    const targets = new Set(
      set.events.flatMap((e) => (repoOf(e) === undefined ? (nodeName(e) ?? []) : [])),
    );
    for (const repo of repos)
      for (const to of targets) if (to !== repo) found.set(`${repo}\u0000${to}`, [repo, to]);
  }
  return [...found.values()];
}

/**
 * A replay of the 2 hours up to `now` with a node for each service that changed, or
 * for each target when a change names no service, and for each workload an
 * agent reported health for. Workloads are named by service, as changes are.
 * Each link the services file names joins two nodes, adding any it names
 * that nothing else did. An alert that names a service gets a node too; one
 * that names none isn't drawn.
 */
export function replayFromChanges(
  changes: readonly Change[],
  now: number,
  health: HealthList = noHealth,
  links: readonly ServiceLink[] = [],
  alerts: readonly RecordedAlert[] = [],
  projects: Projects = {},
): Replay {
  const nodes = new Map<
    string,
    // No source: only the services file names it.
    {
      service?: string;
      resource?: string;
      source?: Change['source'] | 'alert';
      count: number;
      place?: Pick<MapService, 'cluster' | 'account' | 'region'>;
    }
  >();
  const placeOf = (change: Change): Pick<MapService, 'cluster' | 'account' | 'region'> => {
    const t = change.target;
    return {
      ...(t?.cluster === undefined ? {} : { cluster: t.cluster }),
      ...(t?.aws_account === undefined ? {} : { account: t.aws_account }),
      ...(t?.region === undefined ? {} : { region: t.region }),
    };
  };
  for (const change of [...changes].sort((a, b) => ms(a.occurred_at) - ms(b.occurred_at))) {
    const id = nodeName(change);
    if (id === undefined) continue;
    const node = nodes.get(id);
    if (node) {
      node.count += 1;
      node.place = { ...placeOf(change), ...node.place };
    } else
      nodes.set(id, {
        ...(change.service === undefined ? { resource: id } : { service: id }),
        source: change.source,
        count: 1,
        place: placeOf(change),
      });
  }
  for (const workload of [...health.workloads, ...health.spans]) {
    const node = nodes.get(workload.service);
    if (!node)
      nodes.set(workload.service, {
        service: workload.service,
        source: 'kubernetes',
        count: 0,
        place: { cluster: workload.cluster },
      });
    else node.place = { cluster: workload.cluster, ...node.place };
  }
  const placed = alerts.flatMap((alert) =>
    alert.service === undefined ? [] : [{ ...alert, service: alert.service }],
  );
  for (const alert of placed) {
    if (!nodes.has(alert.service))
      nodes.set(alert.service, { service: alert.service, source: 'alert', count: 0 });
  }
  for (const id of links.flatMap((link) => [link.from, link.to])) {
    if (!nodes.has(id)) nodes.set(id, { service: id, count: 0 });
  }
  // A node's text when no span covers the moment shown. A workload that is
  // unhealthy now has a span saying so, and its text belongs to that span.
  const current = new Map(
    health.workloads.filter((w) => w.status === 'healthy').map((w) => [w.service, w.text]),
  );
  const end = new Date(now).toISOString();
  // Links run upstream to downstream, the way a failure spreads: what a
  // service depends on, then the service.
  const flow = links.map((link): [string, string] => [link.to, link.from]);
  const deploys = deploysOf(changes);
  const deploying = new Set(deploys.map(([repo]) => repo));
  const outside = new Set(
    [...nodes]
      .filter(([, node]) => node.source && node.source !== 'alert' && OUTSIDE.has(node.source))
      .map(([id]) => id),
  );
  // Every repository starts the flow, whether or not it deployed anything.
  const starts = new Set([
    ...deploying,
    ...[...nodes]
      .filter(
        ([, node]) =>
          node.resource !== undefined &&
          node.source !== undefined &&
          node.source !== 'alert' &&
          REPOSITORIES.has(node.source),
      )
      .map(([id]) => id),
  ]);
  // The services file wins over the part-of label, which wins over the namespace.
  const own = new Map<string, string>();
  for (const change of changes) {
    const id = nodeName(change);
    const namespace = change.target?.namespace;
    if (id !== undefined && namespace !== undefined) own.set(id, namespace);
  }
  for (const workload of [...health.workloads, ...health.spans]) {
    own.set(workload.service, workload.namespace);
  }
  for (const workload of [...health.workloads, ...health.spans]) {
    if (workload.project !== undefined) own.set(workload.service, workload.project);
  }
  for (const [service, project] of Object.entries(projects)) own.set(service, project);
  const ids = [...nodes.keys()];
  // A repository joins the app of what it deploys, and sits left of it,
  // where the flow starts.
  const project = projectsOf(ids, own, [
    ...flow,
    ...deploys.map(([repo, to]): [string, string] => [repo, to]),
  ]);
  const place = layOutByProject(
    ids,
    outside,
    [...flow, ...deploys.map(([repo, to]): [string, string] => [to, repo])],
    project,
    starts,
  );
  const services = [...nodes.entries()].map(([id, node]): MapService => {
    const { column, row } = place.get(id) ?? { column: 1, row: 0 };
    return {
      id,
      name: id,
      kind:
        node.source === 'alert'
          ? 'Named in an alert'
          : node.source
            ? sourceLabels[node.source]
            : 'Named in the services file',
      column,
      row,
      ...(node.service === undefined ? {} : { service: node.service }),
      ...(node.resource === undefined ? {} : { resource: node.resource }),
      ...(project.has(id) ? { project: project.get(id) } : {}),
      ...node.place,
      healthy:
        [
          current.get(id),
          node.count === 0
            ? undefined
            : node.count === 1
              ? '1 change'
              : `${String(node.count)} changes`,
        ]
          .filter((part) => part !== undefined)
          .join(' · ') ||
        (node.source === 'alert'
          ? 'Named in an alert'
          : node.source
            ? 'No problems reported'
            : 'Nothing recorded'),
    };
  });
  return {
    start: new Date(now - WINDOW_MS).toISOString(),
    end,
    services,
    links: flow,
    deploys,
    health: health.spans.map((span) => ({
      service: span.service,
      from: span.from,
      to: span.to ?? end,
      status: span.status,
      text: span.text,
    })),
    alerts: placed
      .sort((a, b) => ms(a.started_at) - ms(b.started_at))
      .map((alert) => ({
        id: alert.id,
        ...(alert.source === undefined ? {} : { source: alert.source }),
        service: alert.service,
        title: alert.summary,
        fired_at: alert.started_at,
        ...(alert.ended_at === undefined ? {} : { resolved_at: alert.ended_at }),
        ...(alert.finding === undefined ? {} : { finding: alert.finding }),
      })),
  };
}

const causesSchema = z.object({
  causes: z.array(
    z.object({
      change_set_id: z.string(),
      score: z.number().int(),
      late: z.boolean(),
      reasons: z.array(z.object({ rule: z.string(), points: z.number().int(), text: z.string() })),
      changes: z.array(changeSchema).min(1),
    }),
  ),
});

export type Cause = z.infer<typeof causesSchema>['causes'][number];

export type CausesState =
  { state: 'loading' } | { state: 'loaded'; causes: Cause[] } | { state: 'failed'; reason: string };

/**
 * The cause a finding gives, in words: the summary of the change it names,
 * found among the causes and changes given, else the change's id, then any
 * cause written out.
 */
export function findingCause(
  finding: Finding,
  causes: readonly Cause[],
  changes: readonly Change[] = [],
): string | undefined {
  if (finding.cause_change === undefined) return finding.cause;
  const change = [...causes.flatMap((c) => c.changes), ...changes].find(
    (c) => c.id === finding.cause_change,
  );
  const named = change?.summary ?? `Change ${finding.cause_change}`;
  return finding.cause === undefined ? named : `${named}. ${finding.cause}`;
}

/** A finding to record: the change that caused an alert, the cause in words, or how it was resolved. */
export interface NewFinding {
  cause_change?: string;
  cause?: string;
  resolution?: string;
}

/** Records a finding about a stored alert, as whoever is signed in. */
export async function recordFinding(
  alertId: number,
  finding: NewFinding,
): Promise<{ ok: true; finding: Finding } | { ok: false; reason: string }> {
  try {
    const response = await fetch(`/v1/alerts/${String(alertId)}/findings`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(finding),
    });
    const body: unknown = await response.json();
    if (!response.ok) {
      const error = z.object({ error: z.string() }).safeParse(body);
      return {
        ok: false,
        reason: error.success ? error.data.error : `the server answered ${String(response.status)}`,
      };
    }
    return { ok: true, finding: findingSchema.parse(body) };
  } catch {
    return { ok: false, reason: 'no response from the Tidemark server' };
  }
}

/** The change sets most likely to have caused an alert, best first. */
export async function fetchCauses(alertId: number, signal?: AbortSignal): Promise<CausesState> {
  try {
    const response = await fetch(`/v1/alerts/${String(alertId)}/causes`, signal ? { signal } : {});
    if (!response.ok) {
      return { state: 'failed', reason: `The server answered ${String(response.status)}` };
    }
    return { state: 'loaded', causes: causesSchema.parse(await response.json()).causes };
  } catch (err) {
    return { state: 'failed', reason: err instanceof Error ? err.message : String(err) };
  }
}

export function useCauses(alertId: number | undefined): CausesState {
  const [causes, setCauses] = useState<{ id: number; result: CausesState }>();

  useEffect(() => {
    if (alertId === undefined) return;
    const controller = new AbortController();
    void fetchCauses(alertId, controller.signal).then((result) => {
      if (!controller.signal.aborted) setCauses({ id: alertId, result });
    });
    return () => {
      controller.abort();
    };
  }, [alertId]);

  return causes?.id === alertId && causes ? causes.result : { state: 'loading' };
}

/** The ranked causes of every stored alert, by alert id, as each arrives. */
export function useAllCauses(alertIds: readonly number[]): ReadonlyMap<number, CausesState> {
  const [all, setAll] = useState<ReadonlyMap<number, CausesState>>(new Map());
  const key = alertIds.join(',');
  useEffect(() => {
    const controller = new AbortController();
    for (const id of key === '' ? [] : key.split(',').map(Number)) {
      void fetchCauses(id, controller.signal).then((result) => {
        if (!controller.signal.aborted) setAll((prev) => new Map(prev).set(id, result));
      });
    }
    return () => {
      controller.abort();
    };
  }, [key]);
  return all;
}

/** The demo's replay, else the recorded one for a window. */
export async function fetchReplay(
  signal?: AbortSignal,
  shown: Window = windowFor(undefined, Date.now()),
): Promise<ReplayState> {
  const init = signal ? { signal } : {};
  try {
    const response = await fetch('/v1/demo/replay', init);
    if (response.status === 404) {
      return await recorded(init, shown);
    }
    if (!response.ok) {
      return { state: 'failed', reason: `The server answered ${String(response.status)}` };
    }
    const replay = groupedByProject(replaySchema.parse(await response.json()));
    // `until` is exclusive, so ask for one millisecond past the end.
    const until = new Date(ms(replay.end) + 1).toISOString();
    const query = new URLSearchParams({ since: replay.start, until, limit: '1000' });
    const window = new URLSearchParams({ since: replay.start, until });
    const [changesResponse, gaps] = await Promise.all([
      fetch(`/v1/changes?${query.toString()}`, init),
      fetchGaps(window.toString(), init),
    ]);
    if (!changesResponse.ok) {
      return { state: 'failed', reason: `The server answered ${String(changesResponse.status)}` };
    }
    const { changes } = changeListSchema.parse(await changesResponse.json());
    return { state: 'loaded', replay, changes, gaps, health: true, demo: true };
  } catch (error) {
    if (error instanceof HttpError) return { state: 'failed', reason: error.message };
    if (error instanceof z.ZodError) {
      return { state: 'failed', reason: 'The server sent a replay in an unexpected shape' };
    }
    return { state: 'failed', reason: 'No response from the Tidemark server' };
  }
}

/** The replay of the last 2 hours, or of the 2 hours around an older moment. */
export function useReplay(at?: number): ReplayState {
  const [replay, setReplay] = useState<ReplayState>({ state: 'loading' });

  useEffect(() => {
    const controller = new AbortController();
    void fetchReplay(controller.signal, windowFor(at, Date.now())).then((result) => {
      if (!controller.signal.aborted) setReplay(result);
    });
    return () => {
      controller.abort();
    };
  }, [at]);

  return replay;
}

/** A marker on the timeline's changes lane, before it is given a row. */
export interface Marker {
  /** Its centre, in pixels from the start of the track. */
  x: number;
  /** Its width in pixels, without a count of folded markers. */
  width: number;
  /** Whether it may fold into a marker of its kind it would cover. */
  folds: boolean;
  /** Whether other markers of its kind may fold into it. */
  hosts: boolean;
  /** Markers fold only into their own kind, so an alert never hides a change. */
  kind: string;
}

/** The width a `+N` count of folded markers adds to its host. */
export const foldedWidth = (n: number) => (n === 0 ? 0 : 10 + String(n).length * 7);

/**
 * Gives each marker a row so none covers another. Oldest first, a marker
 * takes the first row where it clears the last one there; with `rows`
 * taken, a marker that folds joins the nearest host of its kind that ends
 * a row, which grows by its count, and anything else opens a row of its own.
 */
export function placeMarkers<T extends Marker>(
  markers: readonly T[],
  rows: number,
): (T & { row: number; more: T[] })[] {
  const GAP = 16;
  const placed: (T & { row: number; more: T[] })[] = [];
  /** The placed marker that ends each row. */
  const last: number[] = [];
  const right = (i: number) => {
    const p = placed[i];
    return p ? p.x + (p.width + foldedWidth(p.more.length)) / 2 : -Infinity;
  };
  for (const marker of [...markers].sort((a, b) => a.x - b.x)) {
    const left = marker.x - marker.width / 2;
    let row = last.findIndex((i) => left >= right(i) + GAP);
    if (row === -1 && last.length < rows) row = last.length;
    if (row === -1 && marker.folds) {
      const hosts = last.filter((i) => placed[i]?.hosts === true && placed[i].kind === marker.kind);
      const host = placed[Math.max(-1, ...hosts)];
      if (host) {
        host.more.push(marker);
        continue;
      }
    }
    if (row === -1) row = last.length;
    last[row] = placed.length;
    placed.push({ ...marker, row, more: [] });
  }
  return placed;
}
