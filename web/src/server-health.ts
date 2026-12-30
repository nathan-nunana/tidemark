import { useEffect, useState } from 'react';
import { z } from 'zod';

const healthSchema = z.object({
  status: z.literal('ok'),
  version: z.string(),
  demo: z.boolean().default(false),
});

export type ServerHealth =
  | { state: 'checking' }
  | { state: 'reachable'; version: string; demo: boolean }
  | { state: 'unreachable'; reason: string };

export async function fetchHealth(signal?: AbortSignal): Promise<ServerHealth> {
  try {
    const response = await fetch('/healthz', signal ? { signal } : {});
    if (!response.ok) {
      return { state: 'unreachable', reason: `Server answered ${String(response.status)}` };
    }
    const health = healthSchema.parse(await response.json());
    return { state: 'reachable', version: health.version, demo: health.demo };
  } catch (error) {
    if (error instanceof z.ZodError) {
      return { state: 'unreachable', reason: 'Server sent an unexpected health response' };
    }
    return { state: 'unreachable', reason: 'No response from the Tidemark server' };
  }
}

export function useServerHealth(): ServerHealth {
  const [health, setHealth] = useState<ServerHealth>({ state: 'checking' });

  useEffect(() => {
    const controller = new AbortController();
    void fetchHealth(controller.signal).then((result) => {
      if (!controller.signal.aborted) setHealth(result);
    });
    return () => {
      controller.abort();
    };
  }, []);

  return health;
}
