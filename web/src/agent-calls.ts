import { useEffect, useState } from 'react';
import { z } from 'zod';
import { HttpError } from './changes.ts';
import { formatWhen } from './sources.ts';

const readSchema = z.object({
  at: z.iso.datetime({ offset: true }),
  path: z.string(),
  status: z.number(),
  /** The JSON the agent got back, or null when it was too large to keep or has expired. */
  answer: z.unknown().nullable(),
  answer_bytes: z.number(),
});

const callSchema = z.object({
  at: z.iso.datetime({ offset: true }),
  agent: z.string(),
  /** The MCP tool `tm` served; absent when the agent read the API itself. */
  tool: z.string().optional(),
  /** Oldest first. */
  reads: z.array(readSchema),
});

export type AgentRead = z.infer<typeof readSchema>;
export type AgentCall = z.infer<typeof callSchema>;

export type AgentCallsState =
  | { state: 'loading' }
  | { state: 'loaded'; calls: AgentCall[]; truncated: boolean }
  | { state: 'admins-only' }
  | { state: 'failed'; reason: string };

export async function fetchAgentCalls(signal?: AbortSignal): Promise<AgentCallsState> {
  try {
    const response = await fetch('/v1/agent-calls?since=24h', signal ? { signal } : {});
    if (response.status === 403) return { state: 'admins-only' };
    if (!response.ok) throw new HttpError(response.status);
    const body = z
      .object({ calls: z.array(callSchema), truncated: z.boolean() })
      .parse(await response.json());
    return { state: 'loaded', calls: body.calls, truncated: body.truncated };
  } catch (error) {
    if (error instanceof HttpError) return { state: 'failed', reason: error.message };
    if (error instanceof z.ZodError) {
      return { state: 'failed', reason: 'The server sent agent calls in an unexpected shape' };
    }
    return { state: 'failed', reason: 'No response from the Tidemark server' };
  }
}

export function useAgentCalls(): AgentCallsState {
  const [state, setState] = useState<AgentCallsState>({ state: 'loading' });
  useEffect(() => {
    const controller = new AbortController();
    void fetchAgentCalls(controller.signal).then((result) => {
      if (!controller.signal.aborted) setState(result);
    });
    return () => {
      controller.abort();
    };
  }, []);
  return state;
}

function query(path: string): URLSearchParams {
  const at = path.indexOf('?');
  return new URLSearchParams(at === -1 ? '' : path.slice(at + 1));
}

function field(value: unknown, key: string): unknown {
  return typeof value === 'object' && value !== null
    ? (value as Record<string, unknown>)[key]
    : undefined;
}

function text(value: unknown): string | undefined {
  return typeof value === 'string' && value !== '' ? value : undefined;
}

function list(value: unknown, key: string): unknown[] | undefined {
  const found = field(value, key);
  return Array.isArray(found) ? found : undefined;
}

const filterNames: [string, string][] = [
  ['service', 'service'],
  ['namespace', 'namespace'],
  ['cluster', 'cluster'],
  ['aws_account', 'account'],
  ['source', 'source'],
  ['actor', 'by'],
];

/** What the agent asked, in words, from its tool and the reads it made. */
export function describeQuestion(call: AgentCall): string {
  const first = call.reads[0];
  const last = call.reads.at(-1);
  if (first === undefined || last === undefined) return 'Asked nothing';
  const params = query(first.path);
  switch (call.tool) {
    case 'list_changes': {
      const filters = filterNames.flatMap(([key, name]) => {
        const value = params.get(key);
        return value === null ? [] : [`${name} ${value}`];
      });
      const resource = params.get('resource');
      if (resource !== null) filters.unshift(resource);
      const since = params.get('since') ?? '2h';
      const where = filters.length > 0 ? ` in ${filters.join(', ')}` : '';
      return `What changed${where} in the last ${since}?`;
    }
    case 'get_change':
      return `What is change ${first.path.split('?')[0]?.split('/').at(-1) ?? ''}?`;
    case 'changes_before_alert': {
      if (!last.path.includes('/causes')) return 'Which alerts fired in the last day?';
      const name = text(field(field(last.answer, 'alert'), 'name'));
      const id = /\/alerts\/(\d+)\//.exec(last.path)?.[1] ?? '';
      return `What changed before ${name ?? `alert ${id}`}?`;
    }
    case 'who_changed':
      return `Who changed ${params.get('resource') ?? 'it'}?`;
    default:
      return `Read ${first.path}`;
  }
}

const plural = (n: number, one: string, many: string) => `${String(n)} ${n === 1 ? one : many}`;

function kilobytes(bytes: number): string {
  return `${String(Math.round(bytes / 1024))} KB`;
}

/** What one read answered, in a few words. */
export function describeAnswer(read: AgentRead): string {
  if (read.status >= 400) {
    const reason = text(field(read.answer, 'error'));
    return `Refused with ${String(read.status)}${reason === undefined ? '' : `: ${reason}`}`;
  }
  if (read.answer === null) {
    return `${kilobytes(read.answer_bytes)} answer, not kept`;
  }
  const causes = list(read.answer, 'causes');
  if (causes !== undefined) {
    return causes.length === 0
      ? 'No changes before it'
      : plural(causes.length, 'likely cause', 'likely causes');
  }
  const changes = list(read.answer, 'changes');
  if (changes !== undefined) return plural(changes.length, 'change', 'changes');
  const alerts = list(read.answer, 'alerts');
  if (alerts !== undefined) return plural(alerts.length, 'alert', 'alerts');
  const summary = text(field(read.answer, 'summary'));
  return summary ?? 'An answer';
}

/** The lines worth showing from an answer: causes, changes or alerts. */
export interface AnswerLine {
  key: string;
  lead: string;
  text: string;
  detail?: string;
}

function when(value: unknown): string {
  const iso = text(value);
  return iso === undefined || Number.isNaN(Date.parse(iso)) ? '' : formatWhen(iso);
}

function changeLine(change: unknown, index: number): AnswerLine {
  return {
    key: text(field(change, 'id')) ?? String(index),
    lead: when(field(change, 'occurred_at')),
    text: text(field(change, 'summary')) ?? 'A change',
    detail: `By ${text(field(change, 'actor')) ?? 'unknown'}`,
  };
}

export function answerLines(read: AgentRead): AnswerLine[] {
  if (read.status >= 400 || read.answer === null) return [];
  const causes = list(read.answer, 'causes');
  if (causes !== undefined) {
    return causes.map((cause, index) => {
      const changes = list(cause, 'changes') ?? [];
      const first = changes[0];
      const more =
        changes.length > 1
          ? ` and ${plural(changes.length - 1, 'more change', 'more changes')}`
          : '';
      const reasons = (list(cause, 'reasons') ?? [])
        .map((reason) => text(field(reason, 'text')))
        .filter((reason) => reason !== undefined);
      const score = field(cause, 'score');
      return {
        key: text(field(cause, 'change_set_id')) ?? String(index),
        lead: `${typeof score === 'number' ? String(score) : '?'} points`,
        text: `${text(field(first, 'summary')) ?? 'A change'}${more}`,
        detail: reasons.join('. '),
      };
    });
  }
  const changes = list(read.answer, 'changes');
  if (changes !== undefined) return changes.map(changeLine);
  const alerts = list(read.answer, 'alerts');
  if (alerts !== undefined) {
    return alerts.map((alert, index) => ({
      key: JSON.stringify(field(alert, 'id') ?? index),
      lead: when(field(alert, 'started_at')),
      text: text(field(alert, 'name')) ?? 'An alert',
      detail: text(field(alert, 'summary')) ?? '',
    }));
  }
  if (text(field(read.answer, 'summary')) !== undefined) return [changeLine(read.answer, 0)];
  return [];
}
