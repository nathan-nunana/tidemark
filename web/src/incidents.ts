import { useEffect, useState } from 'react';
import { type Finding, type RecordedAlert, fetchAlerts, ms } from './replay.ts';

/**
 * Alerts on one service whose firing times overlap, as one incident, so an
 * outage that sets off three alerts counts once.
 */
export interface Incident {
  /** The first alert's id, which names the incident. */
  id: number;
  /** The service the alerts are about, else the first alert's name. */
  service: string;
  /** Oldest first. */
  alerts: RecordedAlert[];
  from: number;
  /** When its last alert resolved; missing while any still fires. */
  to: number | undefined;
  /** The latest finding recorded about any of its alerts. */
  finding: Finding | undefined;
}

/** Groups alerts into incidents, oldest first. */
export function incidentsOf(alerts: readonly RecordedAlert[]): Incident[] {
  const incidents: Incident[] = [];
  const open = new Map<string, Incident>();
  for (const alert of [...alerts].sort((a, b) => ms(a.started_at) - ms(b.started_at))) {
    const service = alert.service ?? alert.name;
    const from = ms(alert.started_at);
    const to = alert.ended_at === undefined ? undefined : ms(alert.ended_at);
    const current = open.get(service);
    if (current && (current.to === undefined || from <= current.to)) {
      current.alerts.push(alert);
      current.to =
        current.to === undefined || to === undefined ? undefined : Math.max(current.to, to);
      current.finding = latest(current.finding, alert.finding);
      continue;
    }
    const incident: Incident = {
      id: alert.id,
      service,
      alerts: [alert],
      from,
      to,
      finding: alert.finding,
    };
    incidents.push(incident);
    open.set(service, incident);
  }
  return incidents.sort((a, b) => a.from - b.from || a.id - b.id);
}

const latest = (a: Finding | undefined, b: Finding | undefined) =>
  a === undefined || (b !== undefined && ms(b.recorded_at) > ms(a.recorded_at)) ? b : a;

/**
 * A month's days in weeks that start on Monday, with `undefined` for the
 * days of the weeks that fall outside it. `month` counts from 0.
 */
export function monthWeeks(year: number, month: number): (Date | undefined)[][] {
  const first = new Date(year, month, 1);
  const days = new Date(year, month + 1, 0).getDate();
  const lead = (first.getDay() + 6) % 7;
  const cells = [
    ...Array.from({ length: lead }, () => undefined),
    ...Array.from({ length: days }, (_, i) => new Date(year, month, i + 1)),
  ];
  while (cells.length % 7 !== 0) cells.push(undefined);
  return Array.from({ length: cells.length / 7 }, (_, w) => cells.slice(w * 7, w * 7 + 7));
}

export type IncidentsState =
  | { state: 'loading' }
  | { state: 'loaded'; incidents: Incident[] }
  | { state: 'failed'; reason: string };

/** The incidents with an alert firing at any time in a month, in local time. */
export function useIncidents(year: number, month: number): IncidentsState {
  const [result, setResult] = useState<{ key: string; state: IncidentsState }>();
  const key = `${String(year)}-${String(month)}`;
  useEffect(() => {
    const controller = new AbortController();
    const query = new URLSearchParams({
      since: new Date(year, month, 1).toISOString(),
      until: new Date(year, month + 1, 1).toISOString(),
    });
    fetchAlerts({ signal: controller.signal }, query.toString(), true)
      .then((alerts) => {
        if (!controller.signal.aborted)
          setResult({ key, state: { state: 'loaded', incidents: incidentsOf(alerts) } });
      })
      .catch((error: unknown) => {
        if (!controller.signal.aborted)
          setResult({
            key,
            state: {
              state: 'failed',
              reason:
                error instanceof Error ? error.message : 'no response from the Tidemark server',
            },
          });
      });
    return () => {
      controller.abort();
    };
  }, [key, year, month]);
  return result?.key === key ? result.state : { state: 'loading' };
}
