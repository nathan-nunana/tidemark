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
  target: z.object({ name: z.string().optional(), namespace: z.string().optional() }).optional(),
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
  /** The summary of the set's first event. */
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
      if (!first) throw new Error('a change set always has an event');
      return {
        id,
        title: first.summary,
        actor: first.actor,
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

export async function fetchChanges(signal?: AbortSignal): Promise<ChangesState> {
  const init = signal ? { signal } : {};
  try {
    const [response, gaps] = await Promise.all([
      fetch('/v1/changes?since=2h&limit=1000', init),
      fetchGaps('since=2h', init),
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

export function useChanges(): ChangesState {
  const [changes, setChanges] = useState<ChangesState>({ state: 'loading' });

  useEffect(() => {
    const controller = new AbortController();
    void fetchChanges(controller.signal).then((result) => {
      if (!controller.signal.aborted) setChanges(result);
    });
    return () => {
      controller.abort();
    };
  }, []);

  return changes;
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
