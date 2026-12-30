import { useEffect, useState } from 'react';
import { z } from 'zod';

const meSchema = z.object({
  signed_in: z.boolean(),
  name: z.string().optional(),
  admin: z.boolean(),
  teams: z.array(z.string()),
});

/** The signed-in user, or `undefined` without sign-in or before it loads. */
export type Me = { name: string; admin: boolean; teams: string[] } | undefined;

export async function fetchMe(signal?: AbortSignal): Promise<Me> {
  try {
    const response = await fetch('/v1/me', signal ? { signal } : {});
    if (!response.ok) return undefined;
    const me = meSchema.parse(await response.json());
    if (!me.signed_in || me.name === undefined) return undefined;
    return { name: me.name, admin: me.admin, teams: me.teams };
  } catch {
    return undefined;
  }
}

export function useMe(): Me {
  const [me, setMe] = useState<Me>(undefined);

  useEffect(() => {
    const controller = new AbortController();
    void fetchMe(controller.signal).then((result) => {
      if (!controller.signal.aborted) setMe(result);
    });
    return () => {
      controller.abort();
    };
  }, []);

  return me;
}
