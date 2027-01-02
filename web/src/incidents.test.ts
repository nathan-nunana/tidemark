import { describe, expect, it } from 'vitest';
import { incidentsOf, monthWeeks, type Incident } from './incidents.ts';
import type { RecordedAlert } from './replay.ts';

const alert = (
  id: number,
  service: string | undefined,
  from: string,
  to?: string,
  finding?: RecordedAlert['finding'],
): RecordedAlert => ({
  id,
  name: `Alert${String(id)}`,
  summary: `alert ${String(id)}`,
  ...(service === undefined ? {} : { service }),
  started_at: from,
  ...(to === undefined ? {} : { ended_at: to }),
  ...(finding === undefined ? {} : { finding }),
});

const ids = (incidents: Incident[]) => incidents.map((i) => i.alerts.map((a) => a.id));

describe('incidentsOf', () => {
  it('joins alerts on one service whose firing overlaps, and keeps others apart', () => {
    const incidents = incidentsOf([
      alert(3, 'orders', '2026-12-30T10:10:00Z', '2026-12-30T10:40:00Z'),
      alert(1, 'orders', '2026-12-30T10:00:00Z', '2026-12-30T10:20:00Z'),
      alert(2, 'payments', '2026-12-30T10:05:00Z', '2026-12-30T10:15:00Z'),
      alert(4, 'orders', '2026-12-30T11:00:00Z', '2026-12-30T11:05:00Z'),
    ]);
    expect(ids(incidents)).toEqual([[1, 3], [2], [4]]);
    expect(incidents[0]).toMatchObject({
      id: 1,
      service: 'orders',
      from: Date.parse('2026-12-30T10:00:00Z'),
      to: Date.parse('2026-12-30T10:40:00Z'),
    });
  });

  it('keeps an incident open while any of its alerts fires, and names one without a service by the alert', () => {
    const incidents = incidentsOf([
      alert(1, 'orders', '2026-12-30T10:00:00Z'),
      alert(2, 'orders', '2026-12-30T12:00:00Z', '2026-12-30T12:10:00Z'),
      alert(3, undefined, '2026-12-30T10:00:00Z', '2026-12-30T10:01:00Z'),
    ]);
    expect(ids(incidents)).toEqual([[1, 2], [3]]);
    expect(incidents[0]?.to).toBeUndefined();
    expect(incidents[1]?.service).toBe('Alert3');
  });

  it('carries the latest finding of any of its alerts', () => {
    const at = (iso: string) => ({ recorded_by: 'ana', recorded_at: iso });
    const [incident] = incidentsOf([
      alert(1, 'orders', '2026-12-30T10:00:00Z', '2026-12-30T10:30:00Z', {
        cause: 'old',
        ...at('2026-12-30T11:00:00Z'),
      }),
      alert(2, 'orders', '2026-12-30T10:10:00Z', '2026-12-30T10:20:00Z', {
        cause: 'new',
        ...at('2026-12-30T12:00:00Z'),
      }),
    ]);
    expect(incident?.finding?.cause).toBe('new');
  });
});

describe('monthWeeks', () => {
  it('lays a month out in weeks from Monday, with blanks outside it', () => {
    // December 2026 starts on a Tuesday and ends on a Thursday.
    const weeks = monthWeeks(2026, 11);
    expect(weeks).toHaveLength(5);
    expect(weeks[0]?.map((d) => d?.getDate())).toEqual([undefined, 1, 2, 3, 4, 5, 6]);
    expect(weeks[4]?.map((d) => d?.getDate())).toEqual([
      28,
      29,
      30,
      31,
      undefined,
      undefined,
      undefined,
    ]);
  });
});
