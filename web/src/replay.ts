import { useEffect, useState } from 'react';
import { z } from 'zod';
import { type Change, changeListSchema } from './changes.ts';

const iso = z.iso.datetime();

const mapServiceSchema = z.object({
  id: z.string(),
  name: z.string(),
  kind: z.string(),
  column: z.number().int().min(0).max(2),
  row: z.number().int().min(0).max(3),
  service: z.string().optional(),
  resource: z.string().optional(),
  healthy: z.string(),
});

const replaySchema = z.object({
  start: iso,
  end: iso,
  services: z.array(mapServiceSchema),
  links: z.array(z.tuple([z.string(), z.string()])),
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
      service: z.string(),
      title: z.string(),
      fired_at: iso,
      resolved_at: iso.optional(),
    }),
  ),
});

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
  const span = replay.health.find(
    (s) => s.service === service.id && ms(s.from) <= t && t < ms(s.to),
  );
  return span
    ? { status: span.status, text: span.text }
    : { status: 'healthy', text: service.healthy };
}

/** The alert firing at `t`, if any. */
export function alertAt(replay: Replay, t: number): Alert | undefined {
  return replay.alerts.find(
    (a) => ms(a.fired_at) <= t && (a.resolved_at === undefined || t < ms(a.resolved_at)),
  );
}

/**
 * The map node a change belongs to: the node named after the change's target
 * first, then the node for its service. A change matching neither is not drawn
 * on the map.
 */
export function nodeFor(replay: Replay, change: Change): MapService | undefined {
  const name = change.target?.name;
  return (
    replay.services.find((s) => s.resource !== undefined && s.resource === name) ??
    replay.services.find(
      (s) => s.resource === undefined && s.service !== undefined && s.service === change.service,
    )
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
  | { state: 'loaded'; replay: Replay; changes: Change[] }
  | { state: 'unavailable'; reason: string }
  | { state: 'failed'; reason: string };

const errorSchema = z.object({ error: z.string() });

export async function fetchReplay(signal?: AbortSignal): Promise<ReplayState> {
  const init = signal ? { signal } : {};
  try {
    const response = await fetch('/v1/demo/replay', init);
    if (response.status === 404) {
      const body = errorSchema.safeParse(await response.json().catch(() => null));
      return {
        state: 'unavailable',
        reason: body.success ? body.data.error : 'There is nothing to replay yet',
      };
    }
    if (!response.ok) {
      return { state: 'failed', reason: `The server answered ${String(response.status)}` };
    }
    const replay = replaySchema.parse(await response.json());
    // `until` is exclusive, so ask for one millisecond past the end.
    const until = new Date(ms(replay.end) + 1).toISOString();
    const query = new URLSearchParams({ since: replay.start, until, limit: '1000' });
    const changesResponse = await fetch(`/v1/changes?${query.toString()}`, init);
    if (!changesResponse.ok) {
      return { state: 'failed', reason: `The server answered ${String(changesResponse.status)}` };
    }
    const { changes } = changeListSchema.parse(await changesResponse.json());
    return { state: 'loaded', replay, changes };
  } catch (error) {
    if (error instanceof z.ZodError) {
      return { state: 'failed', reason: 'The server sent a replay in an unexpected shape' };
    }
    return { state: 'failed', reason: 'No response from the Tidemark server' };
  }
}

export function useReplay(): ReplayState {
  const [replay, setReplay] = useState<ReplayState>({ state: 'loading' });

  useEffect(() => {
    const controller = new AbortController();
    void fetchReplay(controller.signal).then((result) => {
      if (!controller.signal.aborted) setReplay(result);
    });
    return () => {
      controller.abort();
    };
  }, []);

  return replay;
}
