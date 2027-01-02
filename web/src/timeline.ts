import {
  type Change,
  type Gap,
  type Tag,
  groupChangeSets,
  headline,
  sourceLabels,
  tagsOf,
} from './changes.ts';
import { type Alert, type Cause, type Replay, alertTool, ms } from './replay.ts';

/** How far before the alert the timeline starts, unless a ranked cause came earlier. */
const LEAD_MS = 15 * 60 * 1000;
/** How far before the alert a ranked cause may pull the start. */
const MAX_LEAD_MS = 60 * 60 * 1000;
/** How long after an alert resolves the timeline keeps going. */
const TAIL_MS = 5 * 60 * 1000;
/** The most service columns drawn; the rest are named in a note. */
export const MAX_COLUMNS = 6;

/** A stretch of time, in milliseconds since the epoch. */
export interface Span {
  from: number;
  to: number;
}

/**
 * The stretch the timeline draws for an alert: from 15 minutes before it
 * fired, or from its earliest top-3 cause when that came sooner (at most an
 * hour before), to 5 minutes after it resolved, or the replay's end while it
 * still fires. Never outside the replay.
 */
export function timelineSpan(replay: Replay, alert: Alert, causes: readonly Cause[]): Span {
  const t0 = ms(alert.fired_at);
  const earliest = Math.min(
    t0 - LEAD_MS,
    ...causes
      .slice(0, 3)
      .map((c) => ms(c.changes[0]?.occurred_at ?? alert.fired_at) - 60_000)
      .filter((t) => t >= t0 - MAX_LEAD_MS),
  );
  const end = ms(replay.end);
  const to = alert.resolved_at === undefined ? end : Math.min(end, ms(alert.resolved_at) + TAIL_MS);
  return { from: Math.max(ms(replay.start), earliest), to: Math.max(to, t0) };
}

/** A time relative to the alert: T0, T−3m48s, T+2m. */
export function offset(t: number, t0: number): string {
  const s = Math.round((t - t0) / 1000);
  if (s === 0) return 'T0';
  const a = Math.abs(s);
  const m = Math.floor(a / 60);
  const rest = a % 60;
  const text =
    m === 0
      ? `${String(rest)}s`
      : rest === 0
        ? `${String(m)}m`
        : `${String(m)}m${String(rest).padStart(2, '0')}s`;
  return `${s < 0 ? 'T−' : 'T+'}${text}`;
}

/** A change set on the timeline: when it started, what it was, and its rank among the causes. */
export interface Row {
  id: string;
  at: number;
  title: string;
  actor: string;
  sources: string;
  /** What is worth flagging about it: made outside CI, who is unknown, late. */
  tags: Tag[];
  /** 1 to 3 when it is one of the alert's top causes. */
  rank?: number;
}

/** Change sets that started inside the span, oldest first, with the rank of each top-3 cause. */
export function rowsOf(changes: readonly Change[], causes: readonly Cause[], span: Span): Row[] {
  const ranks = new Map(causes.slice(0, 3).map((c, i) => [c.change_set_id, i + 1]));
  return groupChangeSets(changes)
    .map((set) => ({ set, at: ms(set.startedAt) }))
    .filter(({ at }) => at >= span.from && at <= span.to)
    .sort((a, b) => a.at - b.at)
    .map(({ set, at }) => {
      const rank = ranks.get(set.id);
      return {
        id: set.id,
        at,
        title: set.title,
        actor: set.actor,
        sources: set.sources.map((s) => sourceLabels[s]).join(', '),
        tags: tagsOf(set),
        ...(rank === undefined ? {} : { rank }),
      };
    });
}

/** Change sets before the span, which the timeline folds into one line. */
export function foldedCount(changes: readonly Change[], span: Span): number {
  return groupChangeSets(changes).filter((set) => ms(set.startedAt) < span.from).length;
}

/**
 * Tops for rows drawn `height` pixels tall, each at its time where it can
 * be, else just below the one before, so close changes never overlap.
 */
export function stack(ys: readonly number[], height: number): number[] {
  const out: number[] = [];
  for (const y of ys) {
    const prev = out.at(-1);
    out.push(prev === undefined ? y : Math.max(y, prev + height));
  }
  return out;
}

export type SegmentStatus = 'healthy' | 'affected' | 'failing';

/** A stretch of one service's health inside the span, in words. */
export interface Segment {
  from: number;
  to: number;
  status: SegmentStatus;
  text: string;
}

/** One service's column: its name, what it depends on, and its health through the span. */
export interface Column {
  id: string;
  name: string;
  /** The names of the services it depends on, from the services file. */
  dependsOn: string[];
  segments: Segment[];
}

/**
 * A column for each service that was unhealthy inside the span, in the order
 * they went unhealthy, with the healthy stretches between spans filled in.
 */
export function columnsOf(replay: Replay, span: Span): Column[] {
  const inSpan = replay.health.filter((h) => ms(h.from) < span.to && ms(h.to) > span.from);
  const first = new Map<string, number>();
  for (const h of inSpan) {
    const t = Math.max(ms(h.from), span.from);
    first.set(h.service, Math.min(first.get(h.service) ?? t, t));
  }
  return [...first.entries()]
    .sort((a, b) => a[1] - b[1] || a[0].localeCompare(b[0]))
    .map(([id]) => {
      const node = replay.services.find((s) => s.id === id);
      const spans = inSpan
        .filter((h) => h.service === id)
        .map((h) => ({
          from: Math.max(ms(h.from), span.from),
          to: Math.min(ms(h.to), span.to),
          status: h.status,
          text: h.text,
        }))
        .sort((a, b) => a.from - b.from);
      const healthy = (from: number, to: number): Segment => ({
        from,
        to,
        status: 'healthy',
        text: node?.healthy ?? 'Healthy',
      });
      const segments: Segment[] = [];
      let at = span.from;
      for (const s of spans) {
        if (s.from > at) segments.push(healthy(at, s.from));
        segments.push(s);
        at = Math.max(at, s.to);
      }
      if (at < span.to) segments.push(healthy(at, span.to));
      const dependsOn = replay.links
        .filter(([, to]) => to === id)
        .map(([from]) => replay.services.find((s) => s.id === from)?.name ?? from);
      return { id, name: node?.name ?? id, dependsOn, segments };
    });
}

/** An alert that fired inside the span, drawn as a line across the timeline. */
export interface AlertLine {
  at: number;
  label: string;
  /** The alert the timeline is for. */
  current: boolean;
}

export function alertLines(replay: Replay, alert: Alert, span: Span): AlertLine[] {
  return replay.alerts
    .filter((a) => ms(a.fired_at) >= span.from && ms(a.fired_at) <= span.to)
    .map((a) => ({
      at: ms(a.fired_at),
      label: a.title,
      current: a.fired_at === alert.fired_at && a.service === alert.service,
    }))
    .sort((a, b) => a.at - b.at);
}

/** The stretches inside the span when a cluster's agent wasn't heard from. */
export function gapsIn(
  gaps: readonly Gap[],
  span: Span,
  now: number,
): (Span & { cluster: string })[] {
  return gaps
    .map((g) => ({
      cluster: g.cluster,
      from: Math.max(ms(g.from), span.from),
      to: Math.min(g.to === undefined ? now : ms(g.to), span.to),
    }))
    .filter((g) => g.to > g.from);
}

/** What the timeline has picked: a change set, or one stretch of a service's health. */
export type Pick =
  { kind: 'change'; id: string } | { kind: 'health'; service: string; from: number };

export function samePick(a: Pick | undefined, b: Pick | undefined): boolean {
  if (a === undefined || b === undefined) return false;
  if (a.kind === 'change') return b.kind === 'change' && a.id === b.id;
  return b.kind === 'health' && a.service === b.service && a.from === b.from;
}

export type LogKind =
  'change' | 'failing' | 'affected' | 'recovered' | 'alert' | 'resolved' | 'agent';

/** One line of the event log: every change event, health change, alert and agent return. */
export interface LogLine {
  at: number;
  kind: LogKind;
  source: string;
  object: string;
  text: string;
  /** Who made it, for a change. */
  actor?: string;
  /** What picking the line shows: its change set, or the health stretch it starts. */
  pick?: Pick;
  /** For a change, what is worth flagging about its change set. */
  tags?: Tag[];
}

/** Every event inside the span, oldest first, as the event log lists them. */
export function logOf(
  replay: Replay,
  changes: readonly Change[],
  gaps: readonly Gap[],
  span: Span,
): LogLine[] {
  const inside = (t: number) => t >= span.from && t <= span.to;
  const name = (id: string) => replay.services.find((s) => s.id === id)?.name ?? id;
  const lines: LogLine[] = [];
  const tags = new Map(groupChangeSets(changes).map((set) => [set.id, tagsOf(set)]));
  for (const c of changes) {
    const at = ms(c.occurred_at);
    if (!inside(at)) continue;
    const object = [c.target?.namespace, c.target?.name ?? c.service].filter(Boolean).join('/');
    lines.push({
      at,
      kind: 'change',
      source: sourceLabels[c.source],
      object: object === '' ? c.kind : object,
      text: c.summary,
      actor: c.actor,
      pick: { kind: 'change', id: c.change_set_id },
      tags: tags.get(c.change_set_id) ?? [],
    });
  }
  for (const h of replay.health) {
    const from = ms(h.from);
    const to = ms(h.to);
    const continues = replay.health.some((o) => o.service === h.service && ms(o.from) === to);
    if (inside(from)) {
      lines.push({
        at: from,
        kind: h.status,
        source: 'Health',
        object: name(h.service),
        text: `${h.status}: ${h.text}`,
        pick: { kind: 'health', service: h.service, from },
      });
    }
    if (inside(to) && to < ms(replay.end) && !continues) {
      lines.push({
        at: to,
        kind: 'recovered',
        source: 'Health',
        object: name(h.service),
        text: 'healthy again',
        pick: { kind: 'health', service: h.service, from: to },
      });
    }
  }
  for (const a of replay.alerts) {
    const tool = alertTool(a.source) ?? 'Alert';
    if (inside(ms(a.fired_at))) {
      lines.push({
        at: ms(a.fired_at),
        kind: 'alert',
        source: tool,
        object: name(a.service),
        text: `fired: ${a.title}`,
      });
    }
    if (a.resolved_at !== undefined && inside(ms(a.resolved_at))) {
      lines.push({
        at: ms(a.resolved_at),
        kind: 'resolved',
        source: tool,
        object: name(a.service),
        text: `resolved: ${a.title}`,
      });
    }
  }
  for (const g of gaps) {
    if (g.to !== undefined && inside(ms(g.to))) {
      lines.push({
        at: ms(g.to),
        kind: 'agent',
        source: 'Agent',
        object: g.cluster,
        text: 'back online; changes from the gap may be late',
      });
    }
  }
  return lines.sort((a, b) => a.at - b.at);
}

/**
 * How long after a change set its service first went unhealthy, or undefined
 * when it didn't. Says whether the change and the trouble line up.
 */
export function troubleAfter(events: readonly Change[], replay: Replay): number | undefined {
  const head = headline(events);
  if (head?.service === undefined) return undefined;
  const at = ms(head.occurred_at);
  const next = replay.health
    .filter((h) => h.service === head.service && ms(h.from) >= at)
    .map((h) => ms(h.from))
    .sort((a, b) => a - b)[0];
  return next === undefined ? undefined : next - at;
}

const utcDay = (t: number) => new Date(t).toISOString().slice(0, 10);
const utcTime = (t: number) => new Date(t).toISOString().slice(11, 19);
/**
 * Text from a source (an alert title, a change summary, an actor) as plain
 * Markdown text on one line. Whoever can set that text, by naming a merge
 * request, say, must not be able to add an image that loads from their
 * server, a link, HTML, a heading or a table cell to the postmortem, so
 * line breaks become spaces, backslashes and Markdown's punctuation are
 * escaped, and bare addresses stop turning into links.
 */
export function plain(text: string): string {
  return text
    .replace(/\s*[\r\n]+\s*/g, ' ')
    .replace(/[\\`*_[\]()!#|~<>&{}]/g, (c) => `\\${c}`)
    .replace(/:\/\//g, '\\://')
    .replace(/\bwww\./gi, (w) => `${w.slice(0, 3)}\\.`);
}

/**
 * The alert's story as Markdown for a postmortem or an audit: when it fired
 * and resolved, the ranked causes, and every event in the stretch as a
 * table. Times are in UTC, since postmortems are read in many time zones.
 */
export function postmortemOf(
  alert: Alert,
  causes: readonly Cause[],
  lines: readonly LogLine[],
  link: string,
): string {
  const t0 = ms(alert.fired_at);
  const stamp = (t: number) => `${utcDay(t)} ${utcTime(t)} UTC`;
  const oneDay = lines.every((l) => utcDay(l.at) === utcDay(t0));
  const out = [`## ${plain(alert.title)}`, '', `- Fired: ${stamp(t0)}`];
  out.push(
    alert.resolved_at === undefined
      ? '- Resolved: still firing when this was copied'
      : `- Resolved: ${stamp(ms(alert.resolved_at))} (${offset(ms(alert.resolved_at), t0)})`,
  );
  const top = causes.slice(0, 3);
  if (top.length > 0) {
    out.push('- Likely causes, as Tidemark ranked them (a ranking, not a confirmed cause):');
    top.forEach((c, i) => {
      const head = headline(c.changes);
      if (head === undefined) return;
      out.push(
        `  ${String(i + 1)}. ${plain(head.summary)}, ${String(c.score)} points, by ${plain(head.actor)}, ${offset(ms(head.occurred_at), t0)}`,
      );
    });
  }
  out.push(`- Replay: ${link}`, '');
  out.push(
    `| ${oneDay ? 'Time (UTC)' : 'Date and time (UTC)'} | T | Source | Object | Event | Who | Labels |`,
  );
  out.push('| --- | --- | --- | --- | --- | --- | --- |');
  for (const l of lines) {
    const when = oneDay ? utcTime(l.at) : `${utcDay(l.at)} ${utcTime(l.at)}`;
    const labels = (l.tags ?? []).map((t) => t.text).join(', ');
    const from = [l.source, l.object, l.text, l.actor ?? '', labels].map(plain);
    out.push(`| ${[when, offset(l.at, t0), ...from].join(' | ')} |`);
  }
  return `${out.join('\n')}\n`;
}
