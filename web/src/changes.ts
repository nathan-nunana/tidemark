import { useEffect, useState } from 'react';
import { z } from 'zod';

export const sources = [
  'kubernetes',
  'cloudtrail',
  'gitlab',
  'github',
  'terraform',
  'argocd',
  'flux',
  'helm',
] as const;

export type Source = (typeof sources)[number];

export const sourceLabels: Record<Source, string> = {
  kubernetes: 'Kubernetes',
  cloudtrail: 'AWS',
  gitlab: 'GitLab',
  github: 'GitHub',
  terraform: 'Terraform',
  argocd: 'Argo CD',
  flux: 'Flux',
  helm: 'Helm',
};

/** The fields of a `ChangeEvent` the UI uses. */
export const changeSchema = z.object({
  id: z.string(),
  occurred_at: z.iso.datetime(),
  observed_at: z.iso.datetime(),
  source: z.enum(sources),
  kind: z.string(),
  action: z.string(),
  actor: z.string(),
  target: z
    .object({
      name: z.string().optional(),
      namespace: z.string().optional(),
      cluster: z.string().optional(),
      resource_type: z.string().optional(),
      aws_account: z.string().optional(),
      region: z.string().optional(),
    })
    .optional(),
  service: z.string().optional(),
  summary: z.string(),
  diff: z.unknown().optional(),
  /** Exact IDs it shares with related events; any one joins a change set. */
  revisions: z.array(z.string()).optional(),
  /** The collector found it after the fact, so `occurred_at` may be late. */
  found_late: z.boolean().optional(),
  change_set_id: z.string(),
});

export type Change = z.infer<typeof changeSchema>;

export const changeListSchema = z.object({ changes: z.array(changeSchema) });

/** A time an agent wasn't heard from, so changes may be missing. */
export const gapSchema = z.object({
  cluster: z.string(),
  from: z.iso.datetime(),
  /** Absent while the agent still isn't heard from. */
  to: z.iso.datetime().optional(),
});

export type Gap = z.infer<typeof gapSchema>;

export const gapListSchema = z.object({ gaps: z.array(gapSchema) });

export function describeGap(gap: Gap): string {
  return gap.to === undefined
    ? `The agent for ${gap.cluster} has been offline since ${formatClock(gap.from)}.`
    : `The agent for ${gap.cluster} was offline from ${formatClock(gap.from)} to ${formatClock(gap.to)}.`;
}

export interface ChangeSet {
  id: string;
  /** The summary of its headline event. */
  title: string;
  actor: string;
  startedAt: string;
  sources: Source[];
  outsideCi: boolean;
  /** Some event was found after the fact. */
  foundLate: boolean;
  /** Oldest first. */
  events: Change[];
}

/** Events received this long after they happened are labelled late. */
const LATE_MS = 2 * 60 * 1000;

const time = (iso: string) => Date.parse(iso);

export function isLate(change: Change): boolean {
  return time(change.observed_at) - time(change.occurred_at) >= LATE_MS;
}

/**
 * A change made by a named person or role without going through CI: no event
 * carries a commit, image or pipeline revision, and every actor is known and
 * is not a Kubernetes system account such as the autoscaler.
 */
export function isOutsideCi(events: readonly Change[]): boolean {
  return events.every(
    (e) =>
      (e.revisions ?? []).length === 0 &&
      e.actor.trim() !== '' &&
      e.actor !== 'unknown' &&
      !e.actor.startsWith('system:'),
  );
}

/**
 * The event that names a change set: the merge it started from, as people
 * know a change by its merge request, else its first event. Oldest first in.
 */
export function headline(events: readonly Change[]): Change | undefined {
  return events.find((e) => e.action === 'merge') ?? events[0];
}

/** Groups events into change sets, newest set first. */
export function groupChangeSets(changes: readonly Change[]): ChangeSet[] {
  const bySet = new Map<string, Change[]>();
  for (const change of [...changes].sort((a, b) => time(a.occurred_at) - time(b.occurred_at))) {
    const events = bySet.get(change.change_set_id);
    if (events) events.push(change);
    else bySet.set(change.change_set_id, [change]);
  }
  return [...bySet.entries()]
    .map(([id, events]): ChangeSet => {
      const first = events[0];
      const named = headline(events);
      if (!first || !named) throw new Error('a change set always has an event');
      return {
        id,
        title: named.summary,
        actor: named.actor,
        startedAt: first.occurred_at,
        sources: [...new Set(events.map((e) => e.source))],
        outsideCi: isOutsideCi(events),
        foundLate: events.some((e) => e.found_late === true),
        events,
      };
    })
    .sort((a, b) => time(b.startedAt) - time(a.startedAt));
}

const clockFormat = new Intl.DateTimeFormat(undefined, {
  hour: '2-digit',
  minute: '2-digit',
  hourCycle: 'h23',
});

/** Local wall-clock time, such as 02:11. */
export function formatClock(iso: string): string {
  return clockFormat.format(time(iso));
}

const dayFormat = new Intl.DateTimeFormat(undefined, { day: 'numeric', month: 'short' });

/** The time for today, such as 02:11, or the day and time for another day. */
export function formatWhen(iso: string, now = Date.now()): string {
  const at = new Date(time(iso));
  return at.toDateString() === new Date(now).toDateString()
    ? formatClock(iso)
    : `${dayFormat.format(at)}, ${formatClock(iso)}`;
}

/**
 * Labels for timeline ticks: times alone within one day, or the day and time
 * on every tick when the window spans days.
 */
export function tickLabels(ticks: number[]): string[] {
  const days = new Set(ticks.map((t) => new Date(t).toDateString()));
  return ticks.map((t) => {
    const iso = new Date(t).toISOString();
    return days.size > 1 ? `${dayFormat.format(t)}, ${formatClock(iso)}` : formatClock(iso);
  });
}

export type ChangesState =
  | { state: 'loading' }
  | { state: 'loaded'; changes: Change[]; gaps: Gap[] }
  | { state: 'failed'; reason: string };

/** Gaps in a window, as `since` and `until` query parameters. */
export async function fetchGaps(query: string, init: RequestInit): Promise<Gap[]> {
  const response = await fetch(`/v1/gaps?${query}`, init);
  if (!response.ok) throw new HttpError(response.status);
  return gapListSchema.parse(await response.json()).gaps;
}

/** A response that wasn't a success, with the reason in words. */
export class HttpError extends Error {
  constructor(status: number) {
    super(
      status === 401
        ? 'Your sign-in has ended. Reload the page to sign in again'
        : `The server answered ${String(status)}`,
    );
  }
}

/** How far back the Changes screen looks. */
export type Since = '2h' | '24h';

export async function fetchChanges(
  signal?: AbortSignal,
  since: Since = '2h',
): Promise<ChangesState> {
  const init = signal ? { signal } : {};
  try {
    const [response, gaps] = await Promise.all([
      fetch(`/v1/changes?since=${since}&limit=1000`, init),
      fetchGaps(`since=${since}`, init),
    ]);
    if (!response.ok) throw new HttpError(response.status);
    const { changes } = changeListSchema.parse(await response.json());
    return { state: 'loaded', changes, gaps };
  } catch (error) {
    if (error instanceof HttpError) return { state: 'failed', reason: error.message };
    if (error instanceof z.ZodError) {
      return { state: 'failed', reason: 'The server sent changes in an unexpected shape' };
    }
    return { state: 'failed', reason: 'No response from the Tidemark server' };
  }
}

export function useChanges(since: Since = '2h'): ChangesState {
  const [changes, setChanges] = useState<{ since: Since; result: ChangesState }>();

  useEffect(() => {
    const controller = new AbortController();
    void fetchChanges(controller.signal, since).then((result) => {
      if (!controller.signal.aborted) setChanges({ since, result });
    });
    return () => {
      controller.abort();
    };
  }, [since]);

  return changes?.since === since ? changes.result : { state: 'loading' };
}

/** Where a change happened: its namespace and cluster, or its AWS account and region. */
export function placeOf(change: Change): string {
  const t = change.target;
  if (!t) return '';
  if (t.aws_account !== undefined)
    return t.region === undefined ? t.aws_account : `${t.aws_account}, ${t.region}`;
  if (t.namespace !== undefined && t.cluster !== undefined) return `${t.namespace} on ${t.cluster}`;
  return t.cluster ?? t.namespace ?? '';
}

/** A label on a change set, with the tone it is drawn in. */
export interface Tag {
  text: string;
  tone: 'plain' | 'late' | 'failing';
}

/** What is worth flagging about a change set, in words. */
export function tagsOf(set: ChangeSet): Tag[] {
  const tags: Tag[] = [];
  if (set.events.some((e) => /fail/i.test(e.action) || /\bfailed\b/i.test(e.summary)))
    tags.push({ text: 'Failed', tone: 'failing' });
  if (set.outsideCi) tags.push({ text: 'Made outside CI', tone: 'plain' });
  if (set.actor === 'unknown') tags.push({ text: 'Who is unknown', tone: 'plain' });
  if (set.foundLate) tags.push({ text: 'Found late', tone: 'late' });
  else {
    const late = Math.max(
      0,
      ...set.events.filter(isLate).map((e) => time(e.observed_at) - time(e.occurred_at)),
    );
    if (late > 0)
      tags.push({ text: `Arrived ${String(Math.round(late / 60000))} min late`, tone: 'late' });
  }
  if (set.events.some((e) => e.summary.includes('[redacted]')))
    tags.push({ text: 'Masked', tone: 'plain' });
  return tags;
}

/** One path a change touched: its old value, its new one, or that it changed. */
export interface DiffRow {
  path: string;
  old?: string;
  new?: string;
}

const shown = (value: unknown) => (typeof value === 'string' ? value : JSON.stringify(value));

/**
 * JSON Patch as rows of path, old and new. A `test` op carries the old value
 * of the op on its path that follows. A value the source keeps back, as Helm
 * values are, leaves both out, which reads as "changed".
 */
export function diffRows(diff: unknown): DiffRow[] {
  const ops = z
    .array(z.object({ op: z.string(), path: z.string(), value: z.unknown().optional() }))
    .safeParse(diff);
  if (!ops.success) return [];
  const rows: DiffRow[] = [];
  const old = new Map<string, string>();
  for (const { op, path, value } of ops.data) {
    if (op === 'test') {
      if (value !== undefined) old.set(path, shown(value));
      continue;
    }
    const before = old.get(path);
    const row: DiffRow = { path, ...(before === undefined ? {} : { old: before }) };
    if (op === 'remove') rows.push({ ...row, new: 'removed' });
    else rows.push({ ...row, ...(value === undefined ? {} : { new: shown(value) }) });
  }
  return rows;
}

/**
 * An actor short enough for a card: the role or user an AWS ARN names, or
 * the actor as given. The full actor belongs in a tooltip or the panel.
 */
export function shortActor(actor: string): string {
  const role = /:assumed-role\/([^/]+)/.exec(actor);
  if (role?.[1]) return role[1];
  const user = /^arn:aws:iam::\d+:user\/(.+)$/.exec(actor);
  if (user?.[1]) return user[1];
  return actor;
}
