import { describe, expect, it } from 'vitest';
import { spreadOf } from './AlertsScreen.tsx';
import { type Alert, type ReplayEvent, ms } from './replay.ts';

describe('spreadOf', () => {
  const alert: Alert = {
    service: 'craverite',
    title: 'CPU throttling',
    fired_at: '2026-12-31T14:56:00Z',
  };
  const change = (at: string, node: string, text: string): ReplayEvent => ({
    at: ms(at),
    kind: 'change',
    text,
    node,
  });

  it("keeps changes after an open alert fired only on the alert's service", () => {
    const chain = spreadOf(
      [
        { at: ms(alert.fired_at), kind: 'alert', text: alert.title, node: 'craverite' },
        change('2027-01-01T00:11:00Z', 'trivy', 'Secret scan-vulnerabilityreport written'),
        change('2027-01-01T16:35:00Z', 'craverite', 'CPU limit removed'),
      ],
      alert,
      undefined,
    );
    expect(chain.map((e) => e.text)).toEqual(['CPU throttling', 'CPU limit removed']);
  });
});
