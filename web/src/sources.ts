import { useEffect, useState } from 'react';
import { z } from 'zod';
import { HttpError, type Source, formatClock, sourceLabels, sources } from './changes.ts';

const sourceRowSchema = z.object({
  source: z.enum(sources),
  name: z.string().optional(),
  names_who: z.boolean().nullable(),
  how: z.string(),
  last_event: z.string().nullable(),
  last_heard: z.string().optional(),
  offline: z.boolean(),
  extra_permissions: z.array(z.string()).optional(),
  retention_days: z.number(),
});

export type SourceRow = z.infer<typeof sourceRowSchema>;

export type SourcesState =
  | { state: 'loading' }
  | { state: 'loaded'; sources: SourceRow[] }
  | { state: 'failed'; reason: string };

export async function fetchSources(signal?: AbortSignal): Promise<SourcesState> {
  try {
    const response = await fetch('/v1/sources', signal ? { signal } : {});
    if (!response.ok) throw new HttpError(response.status);
    const body = z.object({ sources: z.array(sourceRowSchema) }).parse(await response.json());
    return { state: 'loaded', sources: body.sources };
  } catch (error) {
    if (error instanceof HttpError) return { state: 'failed', reason: error.message };
    if (error instanceof z.ZodError) {
      return { state: 'failed', reason: 'The server sent sources in an unexpected shape' };
    }
    return { state: 'failed', reason: 'No response from the Tidemark server' };
  }
}

export function useSources(): SourcesState {
  const [state, setState] = useState<SourcesState>({ state: 'loading' });
  useEffect(() => {
    const controller = new AbortController();
    void fetchSources(controller.signal).then((result) => {
      if (!controller.signal.aborted) setState(result);
    });
    return () => {
      controller.abort();
    };
  }, []);
  return state;
}

/** What a row is called: the cluster or account, after its source. */
export function sourceTitle(row: SourceRow): string {
  const label: Record<Source, string> = { ...sourceLabels, cloudtrail: 'AWS account' };
  if (row.name !== undefined) return `${label[row.source]} ${row.name}`;
  return row.source === 'cloudtrail' ? 'AWS CloudTrail' : sourceLabels[row.source];
}

const dayFormat = new Intl.DateTimeFormat(undefined, { day: 'numeric', month: 'short' });

/** A time as a clock if it is today, or with its date if not. */
export function formatWhen(iso: string, now: Date = new Date()): string {
  const at = new Date(iso);
  const today = at.toDateString() === now.toDateString();
  return today ? formatClock(iso) : `${dayFormat.format(at)}, ${formatClock(iso)}`;
}

export function describeNamesWho(row: SourceRow): string {
  // Only an agent leaves it unsaid; elsewhere it depends on each change.
  if (row.names_who === null) return row.source === 'kubernetes' ? 'Not reported' : 'Sometimes';
  return row.names_who ? 'Yes' : 'No';
}

const writeVerbs = ['create', 'update', 'patch', 'delete', 'deletecollection'];
const readVerbs = ['get', 'list', 'watch'];

/**
 * What an agent can do beyond reading, in words, or null when nothing.
 * Resources it can fully write or read are named once, so a wide role
 * doesn't list every verb.
 */
/** What the agent reports when some namespace couldn't be checked. */
const unchecked = 'could not check every namespace';

export function describeExtraPermissions(row: SourceRow): string | null {
  const extra = row.extra_permissions ?? [];
  if (extra.length === 0) return null;
  const verbs = new Map<string, string[]>();
  // Entries such as `read secrets in ledger` or `and 3 more` are already
  // words, so they are shown as sent.
  const whole: string[] = [];
  for (const permission of extra) {
    if (permission === unchecked) continue;
    const words = permission.split(' ');
    if (words.length !== 2) {
      whole.push(permission);
      continue;
    }
    const [verb = '', resource = ''] = words;
    verbs.set(resource, [...(verbs.get(resource) ?? []), verb]);
  }
  const writes: string[] = [];
  const reads: string[] = [];
  const others: string[] = [];
  for (const [resource, has] of verbs) {
    const all = (wanted: string[]) => wanted.every((verb) => has.includes(verb));
    if (all(writeVerbs)) writes.push(resource);
    else if (all(readVerbs)) reads.push(resource);
    else others.push(...has.map((verb) => `${verb} ${resource}`));
  }
  const groups = [
    writes.length > 0 ? `write ${writes.join(', ')}` : '',
    reads.length > 0 ? `read ${reads.join(', ')}` : '',
    others.join(', '),
    whole.join(', '),
  ].filter((group) => group !== '');
  const sentences =
    groups.length > 0
      ? [
          `Agent can also ${groups.join('; ')}.`,
          'It only needs to read; remove these from its service account.',
        ]
      : [];
  if (extra.includes(unchecked)) {
    sentences.push("Agent couldn't check its access in every namespace; see its log.");
  }
  return sentences.join(' ');
}
