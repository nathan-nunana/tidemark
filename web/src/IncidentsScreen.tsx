import { type ReactNode, useState } from 'react';
import { formatClock, formatWhen, headline } from './changes.ts';
import { type Incident, monthWeeks, useIncidents } from './incidents.ts';
import { WhatHappened } from './AlertsScreen.tsx';
import { type CausesState, type Finding, findingCause, useAllCauses } from './replay.ts';
import type { ReplayStart } from './ReplayScreen.tsx';

const monthFormat = new Intl.DateTimeFormat(undefined, { month: 'long', year: 'numeric' });
const dateFormat = new Intl.DateTimeFormat(undefined, {
  day: 'numeric',
  month: 'short',
  year: 'numeric',
});
const WEEKDAYS = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'];

const iso = (at: number) => new Date(at).toISOString();

/** How long something lasted, such as 25 min or 3 h 20 min. */
export function lasted(from: number, to: number): string {
  const minutes = Math.max(1, Math.round((to - from) / 60_000));
  const hours = Math.floor(minutes / 60);
  if (hours === 0) return `${String(minutes)} min`;
  return minutes % 60 === 0
    ? `${String(hours)} h`
    : `${String(hours)} h ${String(minutes % 60)} min`;
}

/** What caused an incident, and whether someone recorded it or it is the ranking's guess. */
function causeOf(
  incident: Incident,
  causes: CausesState | undefined,
): { recorded: boolean; text: string } {
  const ranked = causes?.state === 'loaded' ? causes.causes : [];
  const said = incident.finding ? findingCause(incident.finding, ranked) : undefined;
  if (said !== undefined) return { recorded: true, text: said };
  if (causes === undefined || causes.state === 'loading') {
    return { recorded: false, text: 'Ranking the changes before it' };
  }
  if (causes.state === 'failed') return { recorded: false, text: 'Could not rank the changes' };
  const top = ranked[0] ? headline(ranked[0].changes) : undefined;
  return { recorded: false, text: top?.summary ?? 'No recorded change came before it' };
}

/**
 * A month of incidents on a calendar, the picked one's cause and resolution
 * beside it, and a report of the month to print or save as a PDF.
 */
export function IncidentsScreen({ onOpen }: { onOpen: (start: ReplayStart) => void }) {
  const [today] = useState(() => new Date());
  const [shown, setShown] = useState({ year: today.getFullYear(), month: today.getMonth() });
  const loaded = useIncidents(shown.year, shown.month);
  /** Findings recorded here since the month loaded, by incident. */
  const [saved, setSaved] = useState<ReadonlyMap<number, Finding>>(new Map());
  const incidents = (loaded.state === 'loaded' ? loaded.incidents : []).map((i) => {
    const finding = saved.get(i.id);
    return finding ? { ...i, finding } : i;
  });
  const causes = useAllCauses(incidents.map((i) => i.id));
  const [picked, setPicked] = useState<number>();
  /** The day whose every incident shows, when it has more than fit. */
  const [opened, setOpened] = useState<string>();
  const incident = incidents.find((i) => i.id === picked);
  const monthStart = new Date(shown.year, shown.month, 1).getTime();
  const name = monthFormat.format(monthStart);
  const current = shown.year === today.getFullYear() && shown.month === today.getMonth();
  const move = (by: number) => {
    const next = new Date(shown.year, shown.month + by, 1);
    setShown({ year: next.getFullYear(), month: next.getMonth() });
    setPicked(undefined);
    setOpened(undefined);
  };
  // An incident that began before the month shows on its first day.
  const startsOn = (i: Incident) => new Date(Math.max(i.from, monthStart)).toDateString();

  let body: ReactNode;
  if (loaded.state === 'loading') {
    body = <p className="text-t3 m-0">Loading incidents</p>;
  } else if (loaded.state === 'failed') {
    body = (
      <p role="status" className="text-failing m-0">
        Could not load incidents: {loaded.reason}
      </p>
    );
  } else {
    body = (
      <table aria-label="Calendar" className="w-full table-fixed border-collapse">
        <thead>
          <tr>
            {WEEKDAYS.map((day) => (
              <th key={day} scope="col" className="text-t3 pb-1.5 text-left font-medium">
                {day}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {monthWeeks(shown.year, shown.month).map((week, w) => (
            <tr key={w}>
              {week.map((day, d) => (
                <td
                  key={day?.toDateString() ?? `blank-${String(w)}-${String(d)}`}
                  className="border-line h-24 overflow-hidden border p-1.5 align-top"
                >
                  {day && (
                    <>
                      <span
                        className={`tabular-nums ${
                          day.toDateString() === today.toDateString()
                            ? 'text-accent font-semibold'
                            : 'text-t3'
                        }`}
                      >
                        {day.getDate()}
                      </span>
                      <DayIncidents
                        incidents={incidents.filter((i) => startsOn(i) === day.toDateString())}
                        picked={picked}
                        open={opened === day.toDateString()}
                        onPick={setPicked}
                        onOpen={(open) => {
                          setOpened(open ? day.toDateString() : undefined);
                        }}
                      />
                    </>
                  )}
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    );
  }

  return (
    <>
      <div className="mx-auto flex max-w-[1180px] flex-col gap-4 px-6 pt-5 pb-10 print:hidden">
        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            aria-label="Previous month"
            onClick={() => {
              move(-1);
            }}
            className="border-line hover:bg-hover min-h-8 rounded-lg border px-2.5"
          >
            ‹
          </button>
          <h2 className="text-heading m-0 min-w-44 text-center font-semibold">{name}</h2>
          <button
            type="button"
            aria-label="Next month"
            disabled={current}
            onClick={() => {
              move(1);
            }}
            className="border-line hover:bg-hover min-h-8 rounded-lg border px-2.5 disabled:opacity-40"
          >
            ›
          </button>
          {!current && (
            <button
              type="button"
              onClick={() => {
                setShown({ year: today.getFullYear(), month: today.getMonth() });
                setPicked(undefined);
                setOpened(undefined);
              }}
              className="hover:bg-hover text-accent min-h-8 rounded-lg px-2.5 font-semibold"
            >
              This month
            </button>
          )}
          <span className="text-t3 ml-2">
            {loaded.state === 'loaded' && incidentCount(incidents.length)}
          </span>
          <button
            type="button"
            disabled={loaded.state !== 'loaded'}
            onClick={() => {
              window.print();
            }}
            className="border-line hover:bg-hover ml-auto min-h-8 rounded-lg border px-3 font-medium disabled:opacity-50"
          >
            Print or save as PDF
          </button>
        </div>
        <div className="grid gap-5 xl:grid-cols-[minmax(0,1fr)_340px]">
          <div className="min-w-0">{body}</div>
          <Detail
            incident={incident}
            causes={incident ? causes.get(incident.id) : undefined}
            empty={loaded.state === 'loaded' && incidents.length === 0}
            month={name}
            onOpen={onOpen}
            onSaved={(id, finding) => {
              setSaved((prev) => new Map(prev).set(id, finding));
            }}
          />
        </div>
      </div>
      {loaded.state === 'loaded' && (
        <Report month={name} incidents={incidents} causes={causes} printed={today} />
      )}
    </>
  );
}

/** A day with more incidents than this shows one fewer and a button for the rest. */
const FITS = 3;

/** A day's incidents, one line each, with the overflow behind a button. */
function DayIncidents({
  incidents,
  picked,
  open,
  onPick,
  onOpen,
}: {
  incidents: Incident[];
  picked: number | undefined;
  open: boolean;
  onPick: (id: number) => void;
  onOpen: (open: boolean) => void;
}) {
  if (incidents.length === 0) return null;
  const shown = open || incidents.length <= FITS ? incidents : incidents.slice(0, FITS - 1);
  const rest = incidents.length - shown.length;
  return (
    <ul className="@container m-0 mt-1 grid list-none grid-cols-[minmax(0,1fr)] gap-0.5 p-0">
      {shown.map((i) => (
        <li key={i.id}>
          <button
            type="button"
            aria-pressed={i.id === picked}
            title={`${i.service}, ${formatClock(iso(i.from))}`}
            onClick={() => {
              onPick(i.id);
            }}
            className="bg-tile hover:bg-hover aria-pressed:bg-tint aria-pressed:text-accent flex w-full min-w-0 items-baseline gap-1.5 rounded px-1.5 py-px text-left text-[12px]"
          >
            <span className="min-w-0 flex-1 truncate font-medium">{i.service}</span>
            {i.to === undefined ? (
              <span className="text-failing shrink-0 font-semibold">firing</span>
            ) : (
              // In a narrow cell the name keeps the room; the time is in the title and the detail.
              <span className="text-t3 shrink-0 tabular-nums @max-[7rem]:hidden">
                {formatClock(iso(i.from))}
              </span>
            )}
          </button>
        </li>
      ))}
      {incidents.length > FITS && (
        <li>
          <button
            type="button"
            aria-expanded={open}
            onClick={() => {
              onOpen(!open);
            }}
            className="text-accent hover:bg-hover w-full rounded px-1.5 py-px text-left text-[12px] font-semibold"
          >
            {open ? 'Show fewer' : `${String(rest)} more`}
          </button>
        </li>
      )}
    </ul>
  );
}

const incidentCount = (n: number) => (n === 1 ? '1 incident' : `${String(n)} incidents`);

function Detail({
  incident,
  causes,
  empty,
  month,
  onOpen,
  onSaved,
}: {
  incident: Incident | undefined;
  causes: CausesState | undefined;
  empty: boolean;
  month: string;
  onOpen: (start: ReplayStart) => void;
  onSaved: (id: number, finding: Finding) => void;
}) {
  if (!incident) {
    return (
      <p className="text-t3 m-0">
        {empty
          ? `No incidents in ${month}. Alerts that Alertmanager, Grafana or PagerDuty send show up here, grouped by service.`
          : 'Pick an incident to see what caused it and how it was resolved.'}
      </p>
    );
  }
  const cause = causeOf(incident, causes);
  return (
    <section
      aria-label="Incident"
      className="bg-panel border-line grid content-start gap-3 rounded-2xl border px-5 py-4"
    >
      <div>
        <h3 className="text-title m-0 font-semibold">{incident.service}</h3>
        <p className="text-t3 m-0">
          Started {formatWhen(iso(incident.from))}
          {incident.to === undefined ? (
            <>
              , <span className="text-failing font-semibold">still firing</span>
            </>
          ) : (
            `, resolved ${formatWhen(iso(incident.to))} after ${lasted(incident.from, incident.to)}`
          )}
        </p>
      </div>
      {!cause.recorded && (
        <p className="m-0">
          <span className="text-t3">Likely cause, not confirmed: </span>
          {cause.text}
        </p>
      )}
      <WhatHappened
        key={incident.id}
        alertId={incident.id}
        recorded={incident.finding}
        causes={causes?.state === 'loaded' ? causes.causes : []}
        changes={[]}
        onSaved={(finding) => {
          onSaved(incident.id, finding);
        }}
      />
      <dl className="m-0 grid gap-1">
        <dt className="text-t3">Alerts</dt>
        <dd className="m-0">
          <ul className="m-0 list-none p-0">
            {incident.alerts.map((a) => (
              <li key={a.id}>
                {a.summary} <span className="text-t3 tabular-nums">{formatWhen(a.started_at)}</span>
              </li>
            ))}
          </ul>
        </dd>
      </dl>
      <button
        type="button"
        onClick={() => {
          onOpen({ at: iso(incident.from), node: incident.service });
        }}
        className="border-line hover:bg-hover min-h-8 justify-self-start rounded-lg border px-3 font-medium"
      >
        Open in Replay
      </button>
    </section>
  );
}

/** The month's incidents as a plain report, shown only when printing. */
function Report({
  month,
  incidents,
  causes,
  printed,
}: {
  month: string;
  incidents: Incident[];
  causes: ReadonlyMap<number, CausesState>;
  printed: Date;
}) {
  const recorded = incidents.filter((i) => i.finding !== undefined).length;
  return (
    <section aria-label="Report" className="hidden text-black print:block">
      <h1 className="m-0 text-2xl font-semibold">Incidents, {month}</h1>
      <p className="mt-1 mb-4">
        {incidentCount(incidents.length)}. {String(recorded)} with a recorded cause; the rest show
        the change Tidemark ranked most likely, which nobody has confirmed. Printed{' '}
        {dateFormat.format(printed)} from Tidemark.
      </p>
      {incidents.length > 0 && (
        <table className="w-full border-collapse text-left text-[11px]">
          <thead>
            <tr>
              {['Started', 'Service', 'Lasted', 'Alerts', 'Cause', 'Resolution'].map((h) => (
                <th key={h} scope="col" className="border-b border-black py-1 pr-2 align-bottom">
                  {h}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {incidents.map((i) => {
              const cause = causeOf(i, causes.get(i.id));
              return (
                <tr key={i.id} className="break-inside-avoid">
                  <td className="border-b border-gray-300 py-1 pr-2 align-top whitespace-nowrap">
                    {dateFormat.format(i.from)}, {formatClock(iso(i.from))}
                  </td>
                  <td className="border-b border-gray-300 py-1 pr-2 align-top">{i.service}</td>
                  <td className="border-b border-gray-300 py-1 pr-2 align-top whitespace-nowrap">
                    {i.to === undefined ? 'Still firing' : lasted(i.from, i.to)}
                  </td>
                  <td className="border-b border-gray-300 py-1 pr-2 align-top">
                    {i.alerts.map((a) => a.summary).join('; ')}
                  </td>
                  <td className="border-b border-gray-300 py-1 pr-2 align-top">
                    {cause.recorded ? cause.text : `Likely: ${cause.text}`}
                    {i.finding && ` (recorded by ${i.finding.recorded_by})`}
                  </td>
                  <td className="border-b border-gray-300 py-1 pr-2 align-top">
                    {i.finding?.resolution ?? 'Not recorded'}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}
    </section>
  );
}
