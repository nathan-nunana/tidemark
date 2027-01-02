import { type ReactNode, useEffect, useState } from 'react';
import {
  type Change,
  formatClock,
  formatWhen,
  headline,
  shortActor,
  sourceLabels,
} from './changes.ts';
import {
  type Alert,
  type Cause,
  type CausesState,
  type Finding,
  type NewFinding,
  type Replay,
  type ReplayEvent,
  alertTool,
  eventsOf,
  findingCause,
  fitWindow,
  ms,
  nodeForSet,
  recordFinding,
  statusAt,
  useAllCauses,
  useReplay,
} from './replay.ts';
import { EventGlyph, type ReplayStart, ServiceMap, kindIcon } from './ReplayScreen.tsx';
import { PageTools, Variable } from './page-tools.tsx';
import { WarningIcon } from './Panel.tsx';

/** Every alert in the window with its likely causes, the answer first. */
export function AlertsScreen({
  picked,
  onOpen,
}: {
  /** The alert to show first, by `keyOf`; the latest without one. */
  picked?: string | undefined;
  onOpen: (start: ReplayStart) => void;
}) {
  const loaded = useReplay();
  switch (loaded.state) {
    case 'loading':
      return <Message>Loading alerts</Message>;
    case 'failed':
      return (
        <Message>
          <span role="status" className="text-failing">
            Could not load alerts: {loaded.reason}
          </span>
        </Message>
      );
    case 'unavailable':
      return <Message>No alerts in the last 2 hours.</Message>;
    case 'loaded':
      return loaded.replay.alerts.length === 0 ? (
        <Message>
          No alerts in the last 2 hours. Point Alertmanager, Grafana or PagerDuty at Tidemark and
          they show up here with their likely causes.
        </Message>
      ) : (
        <Alerts replay={loaded.replay} changes={loaded.changes} picked={picked} onOpen={onOpen} />
      );
  }
}

function Message({ children }: { children: ReactNode }) {
  return (
    <div className="text-t3 flex h-full items-center justify-center p-6 text-center">
      {children}
    </div>
  );
}

const minutes = (from: number, to: number) => Math.max(0, Math.round((to - from) / 60000));

/** The change a cause is named by: the merge it started from, else its first. */
const lead = (cause: Cause | undefined): Change | undefined =>
  cause ? headline(cause.changes) : undefined;

const changeIcon = (change: Change) => kindIcon(`${change.kind} ${sourceLabels[change.source]}`);

function Alerts({
  replay,
  changes,
  picked,
  onOpen,
}: {
  replay: Replay;
  changes: Change[];
  picked: string | undefined;
  onOpen: (start: ReplayStart) => void;
}) {
  const all = [...replay.alerts].sort((a, b) => ms(b.fired_at) - ms(a.fired_at));
  const tools = [...new Set(all.map((a) => toolOf(a)))].sort();
  const [state, setState] = useState('');
  const [tool, setTool] = useState('');
  const alerts = all.filter(
    (a) =>
      (state === '' || (state === 'firing') === (a.resolved_at === undefined)) &&
      (tool === '' || toolOf(a) === tool),
  );
  const [pickedKey, setPicked] = useState(() => picked ?? keyOf(all[0]));
  const alert = alerts.find((a) => keyOf(a) === pickedKey) ?? alerts[0];
  const causesById = useAllCauses(alerts.flatMap((a) => (a.id === undefined ? [] : [a.id])));
  const causesOf = (a: Alert | undefined): CausesState | undefined =>
    a?.id === undefined ? undefined : causesById.get(a.id);

  return (
    <div className="grid h-full min-h-0 grid-cols-1 gap-2 px-3 pb-3 md:grid-cols-[340px_minmax(0,1fr)]">
      <PageTools>
        <Variable label="State" value={state} onChange={setState}>
          <option value="">All</option>
          <option value="firing">Firing</option>
          <option value="resolved">Resolved</option>
        </Variable>
        <Variable label="Tool" value={tool} onChange={setTool}>
          <option value="">All</option>
          {tools.map((t) => (
            <option key={t} value={t}>
              {t}
            </option>
          ))}
        </Variable>
      </PageTools>
      <section
        aria-label="Alerts"
        className="bg-panel border-line min-h-0 overflow-auto rounded-md border"
      >
        <p className="m-0 flex min-h-9 items-center gap-2 px-3 text-[13px] font-medium">
          Alert list{' '}
          <span className="text-t3 font-normal">
            {alerts.length === all.length
              ? `${String(all.length)} in the last 2 hours`
              : `${String(alerts.length)} of ${String(all.length)} in the last 2 hours`}
          </span>
        </p>
        {alerts.length === 0 && (
          <p className="text-t3 border-line m-0 border-t px-3 py-2.5">
            No alerts match these filters.
          </p>
        )}
        <ul className="m-0 grid list-none p-0">
          {alerts.map((a) => {
            return (
              <li key={keyOf(a)} className="border-line border-t">
                <button
                  type="button"
                  aria-current={a === alert ? 'true' : undefined}
                  onClick={() => {
                    setPicked(keyOf(a));
                  }}
                  className="hover:bg-hover aria-[current=true]:bg-tint grid w-full grid-cols-[auto_minmax(0,1fr)] items-start gap-x-2.5 gap-y-0.5 px-3 py-2.5 text-left aria-[current=true]:shadow-[inset_3px_0_var(--color-accent)]"
                >
                  <StateTag alert={a} />
                  <span className="grid min-w-0 gap-0.5">
                    <b className="truncate font-medium">{a.title}</b>
                    <span className="text-t3 truncate">
                      {[
                        alertTool(a.source),
                        a.service,
                        a.resolved_at === undefined
                          ? `fired ${formatWhen(a.fired_at)}`
                          : `${formatWhen(a.fired_at)} to ${formatWhen(a.resolved_at)}`,
                      ]
                        .filter(Boolean)
                        .join(' · ')}
                    </span>
                  </span>
                </button>
              </li>
            );
          })}
        </ul>
      </section>
      {alert && (
        <AlertDetail
          key={keyOf(alert)}
          replay={replay}
          changes={changes}
          alert={alert}
          causes={causesOf(alert)}
          onOpen={onOpen}
        />
      )}
    </div>
  );
}

/** The tool that sent an alert, for the Tool filter. */
const toolOf = (a: Alert) => alertTool(a.source) ?? 'Other';

/** Whether an alert still fires, in words and the colour that goes with them. */
function StateTag({ alert }: { alert: Alert }) {
  return alert.resolved_at === undefined ? (
    <span className="bg-failing-bg text-failing rounded-sm px-1.5 text-[12px] leading-5 font-medium">
      Firing
    </span>
  ) : (
    <span className="bg-healthy-bg text-healthy rounded-sm px-1.5 text-[12px] leading-5 font-medium">
      Resolved
    </span>
  );
}

export const keyOf = (a: Alert | undefined) => (a ? `${a.service}@${a.fired_at}` : '');

function Icon({ d, className = 'size-4' }: { d: string; className?: string }) {
  return (
    <svg
      aria-hidden="true"
      viewBox="0 0 16 16"
      className={`stroke-t2 shrink-0 fill-none stroke-[1.4] ${className}`}
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d={d} />
    </svg>
  );
}

function AlertDetail({
  replay,
  changes,
  alert,
  causes,
  onOpen,
}: {
  replay: Replay;
  changes: Change[];
  alert: Alert;
  causes: CausesState | undefined;
  onOpen: (start: ReplayStart) => void;
}) {
  const ranked = causes?.state === 'loaded' ? causes.causes.slice(0, 3) : [];
  const [picked, setPicked] = useState(0);
  const cause = ranked[picked] ?? ranked[0];
  const top = lead(ranked[0]);
  const fired = ms(alert.fired_at);
  const events = eventsOf(replay, changes);

  return (
    <div className="min-h-0 overflow-auto">
      <div className="flex flex-col gap-2 pb-2">
        <header
          className={`flex flex-wrap items-start justify-between gap-3 rounded-md border-l-4 px-3 py-2.5 ${
            alert.resolved_at === undefined
              ? 'bg-failing-bg border-lane-failing'
              : 'bg-panel border-healthy'
          }`}
        >
          {alert.resolved_at === undefined && <WarningIcon className="text-failing" />}
          <div className="min-w-0 flex-1">
            <div className="flex flex-wrap items-center gap-2">
              <h2 className="text-title m-0 font-semibold">{alert.title}</h2>
              <StateTag alert={alert} />
            </div>
            <p className="text-t2 mt-0.5 mb-0">
              {[
                alert.service,
                alertTool(alert.source),
                alert.resolved_at === undefined
                  ? `fired ${formatWhen(alert.fired_at)}, still firing`
                  : `fired ${formatWhen(alert.fired_at)}, resolved ${formatWhen(alert.resolved_at)}`,
              ]
                .filter(Boolean)
                .join(' · ')}
            </p>
          </div>
          <button
            type="button"
            onClick={() => {
              const change = lead(cause);
              onOpen(
                change
                  ? { at: alert.fired_at, change }
                  : { at: alert.fired_at, node: alert.service },
              );
            }}
            className="bg-surface border-card-line hover:bg-hover min-h-8 rounded-sm border px-3 font-medium"
          >
            Open in Replay
          </button>
        </header>

        <Answer alert={alert} causes={causes} />

        {alert.id !== undefined && (
          <WhatHappened
            alertId={alert.id}
            recorded={alert.finding}
            causes={causes?.state === 'loaded' ? causes.causes : []}
            changes={changes}
          />
        )}

        <Spread
          events={events}
          names={new Map(replay.services.map((s) => [s.id, s.name]))}
          alert={alert}
          cause={ranked[0]}
        />

        <MapPanel
          replay={replay}
          changes={changes}
          events={events}
          alert={alert}
          cause={cause}
          causeIndex={ranked.indexOf(cause ?? ranked[0] ?? ({} as Cause))}
        />

        {ranked.length > 0 && top && (
          <section
            aria-labelledby="ranked-causes"
            className="bg-panel border-line rounded-md border px-3 py-2.5"
          >
            <h3 id="ranked-causes" className="m-0 mb-2 text-[13px] font-semibold">
              Likely causes, ranked
            </h3>
            <ol aria-labelledby="ranked-causes" className="m-0 grid list-none gap-2 p-0">
              {ranked.map((c, i) => (
                <li key={c.change_set_id}>
                  <CauseRow
                    replay={replay}
                    alert={alert}
                    cause={c}
                    rank={i + 1}
                    pressed={c === cause}
                    fired={fired}
                    onPick={() => {
                      setPicked(i);
                    }}
                  />
                </li>
              ))}
            </ol>
          </section>
        )}
      </div>
    </div>
  );
}

/** The most likely cause, in one card, with its score in points. */
function Answer({ alert, causes }: { alert: Alert; causes: CausesState | undefined }) {
  let body: ReactNode;
  if (alert.id === undefined) {
    body = (
      <p className="text-t3 m-0">
        This alert wasn&apos;t stored, so its causes can&apos;t be ranked.
      </p>
    );
  } else if (causes === undefined || causes.state === 'loading') {
    body = <p className="text-t3 m-0">Ranking the changes before the alert</p>;
  } else if (causes.state === 'failed') {
    body = <p className="text-t3 m-0">Could not rank the changes: {causes.reason}</p>;
  } else {
    const top = causes.causes[0];
    const change = lead(top);
    if (!top || !change) {
      body = <p className="text-t3 m-0">No changes you can see came before the alert.</p>;
    } else {
      const before = minutes(ms(change.occurred_at), ms(alert.fired_at));
      const next = causes.causes[1];
      return (
        <section aria-label="Most likely cause" className="grid gap-2 md:grid-cols-[2fr_1fr]">
          <div className={card}>
            <h3 className="m-0 mb-1.5 text-[13px] font-medium">Most likely cause</h3>
            <div className="flex items-start gap-3">
              <span className="bg-tint grid size-9 shrink-0 place-items-center rounded-sm">
                <Icon d={changeIcon(change)} className="stroke-accent size-4" />
              </span>
              <span className="flex min-w-0 flex-1 flex-col">
                <b className="text-[14px] font-medium">{change.summary}</b>
                <span className="text-t3">
                  {sourceLabels[change.source]} · {formatClock(change.occurred_at)},{' '}
                  {ms(change.occurred_at) > ms(alert.fired_at)
                    ? 'just after the alert'
                    : `${String(before)} min before the alert`}{' '}
                  ·{' '}
                  {change.actor === 'unknown' ? 'who is unknown' : `by ${shortActor(change.actor)}`}
                </span>
              </span>
            </div>
            {top.reasons.length > 0 && (
              <p className="text-t3 m-0 mt-2 leading-snug">
                {top.reasons
                  .map((r) => `${r.text} ${r.points > 0 ? '+' : ''}${String(r.points)}`)
                  .join(' · ')}
              </p>
            )}
          </div>
          <div className={card}>
            <h3 className="m-0 mb-1.5 text-[13px] font-medium">Score</h3>
            <div className="flex items-center gap-3" aria-label={`${String(top.score)} points`}>
              <b className="text-accent text-[36px] leading-none font-medium tabular-nums">
                {top.score}
              </b>
              <span className="flex min-w-0 flex-1 flex-col gap-1.5">
                <span aria-hidden="true" className="bg-tile block h-2.5 overflow-hidden rounded-sm">
                  <span
                    className="bg-accent block h-full"
                    style={{ width: `${String(Math.min(100, top.score))}%` }}
                  />
                </span>
                <span className="text-t3">
                  points{next ? `, next best ${String(next.score)}` : ''}
                </span>
              </span>
            </div>
          </div>
        </section>
      );
    }
  }
  return (
    <section aria-label="Most likely cause" className={card}>
      {body}
    </section>
  );
}

const card = 'bg-panel border-line rounded-md border px-3 py-2.5';

/**
 * What people or agents recorded about the alert afterwards, the latest
 * first, and a form to record what caused it and how it was resolved.
 */
export function WhatHappened({
  alertId,
  recorded,
  causes,
  changes,
  onSaved,
}: {
  alertId: number;
  recorded: Finding | undefined;
  causes: readonly Cause[];
  changes: readonly Change[];
  onSaved?: (finding: Finding) => void;
}) {
  const [finding, setFinding] = useState(recorded);
  const [editing, setEditing] = useState(false);
  const picks = causes.slice(0, 5).flatMap((c) => {
    const change = lead(c);
    return change ? [change] : [];
  });
  const [cause, setCause] = useState<string>(
    () => finding?.cause_change ?? (finding?.cause === undefined ? '' : 'other'),
  );
  const [words, setWords] = useState(finding?.cause ?? '');
  const [resolution, setResolution] = useState(finding?.resolution ?? '');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string>();
  const said = finding ? findingCause(finding, causes, changes) : undefined;

  const save = async () => {
    const next: NewFinding = {
      ...(cause !== '' && cause !== 'other' ? { cause_change: cause } : {}),
      ...(cause === 'other' && words.trim() !== '' ? { cause: words.trim() } : {}),
      ...(resolution.trim() === '' ? {} : { resolution: resolution.trim() }),
    };
    setSaving(true);
    const result = await recordFinding(alertId, next);
    setSaving(false);
    if (result.ok) {
      setFinding(result.finding);
      onSaved?.(result.finding);
      setEditing(false);
      setError(undefined);
    } else {
      setError(result.reason);
    }
  };

  return (
    <section
      aria-label="Cause and resolution"
      className="bg-panel border-line grid gap-3 rounded-md border px-3 py-2.5"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="m-0 text-[13px] font-semibold">Cause and resolution</h3>
        {!editing && (
          <button
            type="button"
            onClick={() => {
              setEditing(true);
            }}
            className="border-line hover:bg-hover min-h-8 rounded-lg border px-3 font-medium"
          >
            Record what happened
          </button>
        )}
      </div>
      {!editing &&
        (finding ? (
          <dl className="m-0 grid grid-cols-[max-content_minmax(0,1fr)] gap-x-4 gap-y-1">
            <dt className="text-t3">Cause</dt>
            <dd className="m-0">{said ?? 'Not recorded'}</dd>
            <dt className="text-t3">Resolution</dt>
            <dd className="m-0">{finding.resolution ?? 'Not recorded'}</dd>
            <dd className="text-t3 col-span-2 m-0">
              Recorded by {finding.recorded_by}, {formatWhen(finding.recorded_at)}
            </dd>
          </dl>
        ) : (
          <p className="text-t3 m-0">
            Nobody has recorded what caused this or how it was resolved yet. The likely cause is a
            guess from what changed; record what you found so later checks start from it.
          </p>
        ))}
      {editing && (
        <form
          className="grid gap-3"
          onSubmit={(e) => {
            e.preventDefault();
            void save();
          }}
        >
          <fieldset className="m-0 grid gap-1.5 border-0 p-0">
            <legend className="text-t2 mb-1.5 font-medium">What caused it</legend>
            {[
              ...picks.map((change) => ({ value: change.id, label: change.summary })),
              { value: 'other', label: 'Something else' },
              { value: '', label: 'Not known yet' },
            ].map((option) => (
              <label key={option.value} className="flex items-center gap-2">
                <input
                  type="radio"
                  name={`cause-${String(alertId)}`}
                  value={option.value}
                  checked={cause === option.value}
                  onChange={() => {
                    setCause(option.value);
                  }}
                  className="accent-accent"
                />
                {option.label}
              </label>
            ))}
          </fieldset>
          {cause === 'other' && (
            <label className="grid gap-1">
              <span className="text-t2 font-medium">The cause in words</span>
              <textarea
                value={words}
                maxLength={2000}
                rows={2}
                onChange={(e) => {
                  setWords(e.target.value);
                }}
                className="bg-surface border-line rounded-lg border px-2.5 py-1.5"
              />
            </label>
          )}
          <label className="grid gap-1">
            <span className="text-t2 font-medium">How it was resolved</span>
            <textarea
              value={resolution}
              maxLength={2000}
              rows={3}
              onChange={(e) => {
                setResolution(e.target.value);
              }}
              className="bg-surface border-line rounded-lg border px-2.5 py-1.5"
            />
          </label>
          {error !== undefined && (
            <p role="alert" className="text-failing m-0">
              Could not save: {error}
            </p>
          )}
          <div className="flex gap-2">
            <button
              type="submit"
              disabled={saving}
              className="bg-accent text-on-accent min-h-8 rounded-lg px-3 font-semibold disabled:opacity-60"
            >
              {saving ? 'Saving' : 'Save'}
            </button>
            <button
              type="button"
              onClick={() => {
                setEditing(false);
                setError(undefined);
              }}
              className="hover:bg-hover min-h-8 rounded-lg px-3 font-medium"
            >
              Cancel
            </button>
          </div>
        </form>
      )}
    </section>
  );
}

/**
 * The few events that tell how the alert came about: the likely cause,
 * services going failing or affected, the alert, what was done to the
 * alerting service before it resolved, and the resolve. Changes elsewhere
 * while it fired are left out, as an alert open for hours would collect
 * every background change in the cluster.
 */
export function spreadOf(
  events: readonly ReplayEvent[],
  alert: Alert,
  cause: Cause | undefined,
): ReplayEvent[] {
  const fired = ms(alert.fired_at);
  const end = alert.resolved_at === undefined ? Infinity : ms(alert.resolved_at);
  const ids = new Set(cause?.changes.map((c) => c.id) ?? []);
  // Without a ranked cause, what went wrong in the 15 minutes before tells it.
  const causeAt = cause
    ? Math.min(...cause.changes.map((c) => ms(c.occurred_at)))
    : fired - 15 * 60000;
  const begin = Math.min(causeAt, fired);
  const chain = events.filter((e) => {
    if (e.at < begin || e.at > end) return false;
    if (e.kind === 'change')
      return (
        (e.change !== undefined && ids.has(e.change)) || (e.at > fired && e.node === alert.service)
      );
    if (e.kind === 'alert' || e.kind === 'resolved')
      return e.node === alert.service && e.text === alert.title;
    return e.kind === 'failing' || e.kind === 'affected';
  });
  // Keep the first time each node turned bad, so the chain stays short.
  const seen = new Set<string>();
  return chain
    .filter((e) => {
      if (e.kind !== 'failing' && e.kind !== 'affected') return true;
      const key = e.node ?? e.text;
      if (seen.has(key)) return false;
      seen.add(key);
      return true;
    })
    .slice(0, 8);
}

/** A step's name in bold, and what happened, as the mock's chain reads. */
function stepWords(e: ReplayEvent, names: ReadonlyMap<string, string>): [string, string] {
  const name = e.node === undefined ? 'Change' : (names.get(e.node) ?? e.node);
  switch (e.kind) {
    case 'alert':
      return ['Alert', e.text];
    case 'resolved':
      return ['Alert', `Resolved: ${e.text}`];
    case 'change':
      return [
        name,
        `${e.text}, ${e.who === undefined || e.who === 'unknown' ? 'who is unknown' : `by ${shortActor(e.who)}`}`,
      ];
    default:
      return [name, e.text.startsWith(`${name}: `) ? e.text.slice(name.length + 2) : e.text];
  }
}

function Spread({
  events,
  names,
  alert,
  cause,
}: {
  events: readonly ReplayEvent[];
  names: ReadonlyMap<string, string>;
  alert: Alert;
  cause: Cause | undefined;
}) {
  const chain = spreadOf(events, alert, cause);
  if (chain.length === 0) return null;
  return (
    <section
      aria-labelledby="how-it-spread"
      className="bg-panel border-line rounded-md border px-3 py-2.5"
    >
      <h3 id="how-it-spread" className="m-0 mb-2 text-[13px] font-semibold">
        How it spread
      </h3>
      <ol className="m-0 flex list-none items-stretch gap-2 overflow-x-auto p-0 pb-1">
        {chain.map((e, i) => (
          <li
            key={`${String(e.at)}-${e.kind}-${e.text}`}
            className="flex shrink-0 items-center gap-2"
          >
            {i > 0 && (
              <svg
                aria-hidden="true"
                viewBox="0 0 24 12"
                className="stroke-t3 w-5 fill-none stroke-[1.5]"
                strokeLinecap="round"
                strokeLinejoin="round"
              >
                <path d="M0 6h20M16 2l4 4-4 4" />
              </svg>
            )}
            <span
              className={`bg-panel flex h-full w-[190px] flex-col gap-0.5 rounded-sm border px-3 py-2 ${
                e.kind === 'failing' || e.kind === 'alert'
                  ? 'border-failing/50'
                  : e.kind === 'affected'
                    ? 'border-affected/50'
                    : 'border-line'
              }`}
            >
              <span className="text-t3 flex items-center gap-1.5 tabular-nums">
                <EventGlyph kind={e.kind} />
                {formatWhen(new Date(e.at).toISOString())}
              </span>
              <b className="truncate font-semibold">{stepWords(e, names)[0]}</b>
              <span className="text-t2 line-clamp-2 leading-snug" title={stepWords(e, names)[1]}>
                {stepWords(e, names)[1]}
              </span>
            </span>
          </li>
        ))}
      </ol>
    </section>
  );
}

const TICK_MS = 100;
/** Replay time per second of playing: a minute, as Replay plays at 1×. */
const SPEED = 60;

/**
 * The map cut down to the alerting service's app and the cause's, at a
 * moment a small player moves through the incident.
 */
function MapPanel({
  replay,
  changes,
  events,
  alert,
  cause,
  causeIndex,
}: {
  replay: Replay;
  changes: Change[];
  events: ReplayEvent[];
  alert: Alert;
  cause: Cause | undefined;
  causeIndex: number;
}) {
  const fired = ms(alert.fired_at);
  const causeNode = cause ? nodeForSet(replay, cause.changes) : undefined;
  const alerted = replay.services.find((s) => s.id === alert.service);
  const apps = new Set([alerted?.project, causeNode?.project].filter((p) => p !== undefined));
  const crop: Replay =
    apps.size === 0
      ? replay
      : (() => {
          const kept = replay.services.filter(
            (s) => s.project !== undefined && apps.has(s.project),
          );
          const ids = new Set(kept.map((s) => s.id));
          return {
            ...replay,
            services: kept,
            links: replay.links.filter(([a, b]) => ids.has(a) && ids.has(b)),
          };
        })();
  const near = events.filter(
    (e) => e.at >= fired - 30 * 60000 && e.at <= ms(alert.resolved_at ?? replay.end),
  );
  const { from, to } = fitWindow(replay, near);
  const [t, setT] = useState(fired);
  const [playing, setPlaying] = useState(false);
  useEffect(() => {
    if (!playing) return;
    const timer = setInterval(() => {
      setT((now) => {
        const next = now + SPEED * TICK_MS;
        if (next >= to) {
          setPlaying(false);
          return to;
        }
        return next;
      });
    }, TICK_MS);
    return () => {
      clearInterval(timer);
    };
  }, [playing, to]);
  const [selected, setSelected] = useState(alert.service);
  const now = alerted ? statusAt(replay, alerted, t).status : 'healthy';
  const offApp =
    causeNode?.project !== undefined && causeNode.project !== alerted?.project
      ? `Cause ${String(causeIndex + 1)} is in ${causeNode.project}.`
      : '';
  const step = (dir: 1 | -1) => {
    const next =
      dir > 0 ? near.find((e) => e.at > t + 500) : [...near].reverse().find((e) => e.at < t - 500);
    if (next) setT(next.at);
  };

  return (
    <section
      aria-label="What happened"
      className="bg-panel border-line flex flex-col overflow-hidden rounded-md border"
    >
      <div className="flex flex-wrap items-center justify-between gap-2 px-4 py-2.5">
        <h3 className="m-0 font-semibold">
          {alert.service} is {now === 'healthy' ? 'healthy' : now} at{' '}
          {formatClock(new Date(t).toISOString())}
        </h3>
        <span className="text-t3">{offApp}</span>
      </div>
      <div className="border-line flex h-[380px] min-h-0 flex-col border-y">
        <ServiceMap
          replay={crop}
          changes={changes}
          t={t}
          selected={selected}
          alerted={alert.service}
          cause={causeNode?.id}
          events={events}
          onSelect={setSelected}
          bare
        />
      </div>
      <div className="flex items-center gap-2 px-3 py-2">
        <button
          type="button"
          aria-label="Previous event"
          onClick={() => {
            step(-1);
          }}
          className="hover:bg-hover grid size-8 place-items-center rounded-lg"
        >
          <Icon d="M4 3v10M13 3L6 8l7 5z" />
        </button>
        <button
          type="button"
          aria-label={playing ? 'Pause' : 'Play'}
          onClick={() => {
            if (!playing && t >= to) setT(from);
            setPlaying(!playing);
          }}
          className="bg-accent text-on-accent grid size-8 place-items-center rounded-lg"
        >
          <svg aria-hidden="true" viewBox="0 0 16 16" className="size-4 fill-current">
            <path d={playing ? 'M4 3h3v10H4zM9 3h3v10H9z' : 'M5 3l8 5-8 5z'} />
          </svg>
        </button>
        <button
          type="button"
          aria-label="Next event"
          onClick={() => {
            step(1);
          }}
          className="hover:bg-hover grid size-8 place-items-center rounded-lg"
        >
          <Icon d="M12 3v10M3 3l7 5-7 5z" />
        </button>
        <input
          type="range"
          aria-label="Time"
          aria-valuetext={formatClock(new Date(t).toISOString())}
          min={from}
          max={to}
          step={1000}
          value={Math.min(to, Math.max(from, t))}
          onChange={(e) => {
            setPlaying(false);
            setT(Number(e.target.value));
          }}
          className="accent-accent min-w-0 flex-1"
        />
        <span className="text-t3 tabular-nums">{formatClock(new Date(t).toISOString())}</span>
      </div>
    </section>
  );
}

/** One ranked cause: its points as a bar of reasons, and each reason as a chip. */
function CauseRow({
  replay,
  alert,
  cause,
  rank,
  pressed,
  fired,
  onPick,
}: {
  replay: Replay;
  alert: Alert;
  cause: Cause;
  rank: number;
  pressed: boolean;
  fired: number;
  onPick: () => void;
}) {
  const change = lead(cause);
  if (!change) return null;
  const node = nodeForSet(replay, cause.changes);
  const alerted = replay.services.find((s) => s.id === alert.service);
  const elsewhere =
    node?.project !== undefined && node.project !== alerted?.project ? `, in ${node.project}` : '';
  const positive = cause.reasons.filter((r) => r.points > 0);
  // The bar is 100 points wide, or as wide as the reasons when they add up to more.
  const scale = Math.max(
    100,
    positive.reduce((sum, r) => sum + r.points, 0),
  );
  const before = minutes(ms(change.occurred_at), fired);
  return (
    <button
      type="button"
      aria-pressed={pressed}
      onClick={onPick}
      className="bg-panel border-line hover:bg-hover aria-pressed:ring-accent grid w-full gap-2 rounded-sm border px-4 py-3 text-left aria-pressed:ring-2"
    >
      <span className="flex min-w-0 items-center gap-2.5">
        <span className="text-accent font-semibold tabular-nums">{rank}</span>
        <Icon d={changeIcon(change)} />
        <b className="min-w-0 flex-1 truncate font-semibold">{change.summary}</b>
      </span>
      <span className="flex items-center gap-3" aria-label={`${String(cause.score)} points`}>
        <span aria-hidden="true" className="bg-tile flex h-2 flex-1 overflow-hidden rounded-sm">
          {positive.map((r, i) => (
            <i
              key={r.rule}
              className="bg-accent block h-full"
              style={{
                width: `${String((r.points / scale) * 100)}%`,
                opacity: Math.max(0.35, 1 - i * 0.2),
              }}
            />
          ))}
        </span>
        <span aria-hidden="true" className="w-8 text-right font-semibold tabular-nums">
          {cause.score}
        </span>
      </span>
      <span className="flex flex-wrap gap-1.5">
        {cause.reasons.map((r) => (
          <span key={r.rule} className="bg-tile text-t2 rounded-sm px-2 leading-6">
            {r.text}{' '}
            <b className="text-t1 tabular-nums">
              {r.points > 0 ? '+' : ''}
              {r.points}
            </b>
          </span>
        ))}
        {cause.late && (
          <span className="border-line text-t2 rounded-sm border px-2 leading-6">Arrived late</span>
        )}
      </span>
      <span className="text-t3">
        {formatClock(change.occurred_at)}, {before > 0 ? `${String(before)} min before, ` : ''}
        {change.actor === 'unknown' ? 'who is unknown' : `by ${shortActor(change.actor)}`}
        {elsewhere}
      </span>
    </button>
  );
}
