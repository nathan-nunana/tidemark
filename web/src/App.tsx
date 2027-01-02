import { Fragment, useEffect, useRef, useState } from 'react';
import { AgentScreen } from './AgentScreen.tsx';
import { AlertsScreen, keyOf } from './AlertsScreen.tsx';
import { ChangesScreen } from './ChangesScreen.tsx';
import { IncidentsScreen } from './IncidentsScreen.tsx';
import { Logo } from './Logo.tsx';
import { type Me, useMe } from './me.ts';
import { ToolbarSlot } from './page-tools.tsx';
import { type ReplayStart, ReplayScreen } from './ReplayScreen.tsx';
import { useServerHealth, type ServerHealth } from './server-health.ts';
import { type Sidebar, useSidebar } from './sidebar.ts';
import { SourcesScreen } from './SourcesScreen.tsx';
import { TimelineScreen } from './TimelineScreen.tsx';
import { PageTools } from './page-tools.tsx';

const screens = [
  { id: 'replay', label: 'Replay', section: 'Now' },
  { id: 'alerts', label: 'Alerts', section: 'Now' },
  { id: 'changes', label: 'Changes', section: 'History' },
  { id: 'incidents', label: 'Incidents', section: 'History' },
  { id: 'agent', label: 'Ask an agent', section: 'History' },
  { id: 'sources', label: 'Sources', section: 'Setup' },
] as const;

/** Sidebar icons, drawn on a 20 px grid. */
const ICONS: Record<ScreenId, string> = {
  replay: 'M3 4.5h5v4H3zM12 4.5h5v4h-5zM7.5 12.5h5v4h-5zM5.5 8.5v2h9v-2M10 10.5v2',
  alerts: 'M10 3a5 5 0 0 0-5 5v3l-1.5 3h13L15 11V8a5 5 0 0 0-5-5zM8 16a2 2 0 0 0 4 0',
  changes: 'M4 5h12M4 10h12M4 15h8',
  incidents: 'M4 5h12v11H4zM4 8.5h12M7.5 3v3.5M12.5 3v3.5',
  agent: 'M4 4h12v9H9l-4 3v-3H4z',
  sources: 'M7 3v4M13 3v4M5 7h10v3a5 5 0 0 1-10 0zM10 15v2',
};

type ScreenId = (typeof screens)[number]['id'];

/** How Replay shows its window: the timeline of one alert, first, or the service map. */
type ReplayView = 'map' | 'timeline';

/** The screen, and for Replay the view, moment and service, a link opens at. */
function fromLink(): { screen: ScreenId; view: ReplayView; start?: ReplayStart } {
  const params = new URLSearchParams(window.location.search);
  const screen = screens.find((s) => s.id === params.get('screen'))?.id ?? 'replay';
  const view = params.get('view') === 'map' ? 'map' : 'timeline';
  const at = params.get('t');
  const node = params.get('node');
  if (screen !== 'replay' || at === null || Number.isNaN(Date.parse(at))) return { screen, view };
  return { screen, view, start: { at, ...(node === null ? {} : { node }) } };
}

/** The address for Replay at a view and moment, so reloading or sharing opens the same. */
function replayLink(view: ReplayView, start: ReplayStart | undefined): string {
  const params = new URLSearchParams();
  if (view === 'map') params.set('view', 'map');
  if (start) {
    params.set('screen', 'replay');
    params.set('t', start.at);
    if (view === 'timeline' && start.node !== undefined) params.set('node', start.node);
  }
  return `?${params.toString()}`;
}

export function App() {
  const [link] = useState(fromLink);
  const [screen, setScreen] = useState<ScreenId>(link.screen);
  const [view, setView] = useState<ReplayView>(link.view);
  /** The alert the Alerts screen opens on, when Replay sent it there. */
  const [alertKey, setAlertKey] = useState<string>();
  // Bumped on each "Replay from here", so the replay starts again at the change.
  const [replayStart, setReplayStart] = useState<{ start?: ReplayStart; key: number }>(() => ({
    ...(link.start ? { start: link.start } : {}),
    key: 0,
  }));
  const open = (id: ScreenId) => {
    setScreen(id);
    // The address names the screen, so reloading or sharing it opens the same one.
    window.history.replaceState(
      null,
      '',
      id === 'replay' ? replayLink(view, undefined) : `?screen=${id}`,
    );
  };
  const health = useServerHealth();
  const me = useMe();
  const sidebar = useSidebar();
  const current = screens.find((s) => s.id === screen) ?? screens[0];
  /** Where each screen puts its filters and time controls, beside its title. */
  const [slot, setSlot] = useState<HTMLElement | null>(null);
  /** A search from the top bar, which opens Changes with it. */
  const [search, setSearch] = useState({ query: '', key: 0 });

  return (
    <div className="grid h-dvh grid-cols-1 print:block print:h-auto grid-rows-[48px_minmax(0,1fr)_auto] md:grid-cols-[212px_minmax(0,1fr)] md:grid-rows-[48px_minmax(0,1fr)]">
      <aside className="bg-side border-line flex print:hidden min-h-0 flex-col gap-3 px-2.5 py-3 max-md:row-start-3 max-md:border-t max-md:p-1 md:row-start-2 md:border-r">
        <nav aria-label="Screens" className="flex flex-col gap-px max-md:flex-row">
          {screens.map((s, i) => (
            <Fragment key={s.id}>
              {s.section !== screens[i - 1]?.section && (
                <p className="text-t3 m-0 px-2.5 pt-3 pb-1 text-[11px] font-semibold max-md:hidden">
                  {s.section}
                </p>
              )}
              <button
                type="button"
                aria-current={s.id === screen ? 'page' : undefined}
                onClick={() => {
                  open(s.id);
                }}
                className="hover:bg-hover aria-[current=page]:bg-tint group relative flex min-h-8 items-center gap-2.5 rounded-sm px-2.5 text-left max-md:min-h-11 max-md:flex-1 max-md:justify-center max-md:px-1"
              >
                {/* The current screen is marked by a bar on its left edge. */}
                <span
                  aria-hidden="true"
                  className="bg-accent absolute top-1 bottom-1 left-0 hidden w-[3px] rounded-r-sm md:group-aria-[current=page]:block"
                />
                <svg
                  aria-hidden="true"
                  viewBox="0 0 20 20"
                  className="stroke-t3 group-aria-[current=page]:stroke-accent size-[17px] shrink-0 fill-none stroke-[1.5] max-md:hidden"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                >
                  <path d={ICONS[s.id]} />
                </svg>
                {s.label}
                <Count sidebar={sidebar} screen={s.id} />
              </button>
            </Fragment>
          ))}
        </nav>
        <Clusters sidebar={sidebar} health={health} />
      </aside>
      <header className="bg-side border-line flex min-w-0 items-center justify-between gap-3 border-b px-4 md:col-span-2 print:hidden">
        <div className="flex min-w-0 items-center gap-4">
          <span className="flex shrink-0 items-center gap-2.5 md:w-[172px]">
            <Logo size={24} />
            <span className="text-title font-semibold max-md:hidden">Tidemark</span>
          </span>
          <nav aria-label="Breadcrumb" className="text-t3 flex min-w-0 items-center gap-2">
            <span className="max-md:hidden">{current.section}</span>
            <span aria-hidden="true" className="max-md:hidden">
              ›
            </span>
            <span className="text-t1 truncate font-semibold">{current.label}</span>
          </nav>
        </div>
        <div className="flex items-center gap-3">
          <Search
            onSearch={(query) => {
              setSearch(({ key }) => ({ query, key: key + 1 }));
              open('changes');
            }}
          />
          <a
            href="https://nathan-nunana.github.io/tidemark/"
            target="_blank"
            rel="noreferrer"
            aria-label="Help"
            title="Help"
            className="border-card-line hover:bg-hover grid size-8 place-items-center rounded-sm border max-md:hidden"
          >
            <svg
              aria-hidden="true"
              viewBox="0 0 16 16"
              className="stroke-t2 size-4 fill-none stroke-[1.5]"
              strokeLinecap="round"
            >
              <path d="M8 2a6 6 0 1 0 0 12A6 6 0 1 0 8 2M6.3 6.2a1.8 1.8 0 1 1 2.4 1.7c-.5.2-.7.6-.7 1.1M8 11.2v.1" />
            </svg>
          </a>
          <HealthBadge health={health} />
          <SignedIn me={me} />
        </div>
      </header>

      <div className="flex min-h-0 min-w-0 flex-col max-md:row-start-2">
        <div className="flex shrink-0 flex-wrap items-center gap-2 px-3 pt-3 pb-2 print:hidden">
          <h1 className="m-0 mr-2 text-[22px] leading-8 font-medium">{current.label}</h1>
          <div ref={setSlot} className="flex flex-1 flex-wrap items-center gap-2" />
        </div>
        <ToolbarSlot.Provider value={slot}>
          {me && !me.admin && me.teams.length === 0 ? (
            <main className="text-t3 flex min-h-0 flex-1 items-center justify-center p-6">
              <p role="status" className="max-w-md text-center">
                No team gives you access yet. Ask an admin to add one of your groups to the teams
                file.
              </p>
            </main>
          ) : screen === 'replay' && view === 'timeline' ? (
            <main className="min-h-0 min-w-0 flex-1 overflow-auto">
              <ViewSwitch
                view={view}
                onView={(v) => {
                  setView(v);
                  window.history.replaceState(null, '', replayLink(v, replayStart.start));
                }}
              />
              <TimelineScreen
                key={replayStart.key}
                start={replayStart.start}
                onPick={(start) => {
                  // Replay follows the alert picked here, so the map shows it too.
                  setReplayStart(({ key }) => ({ start, key }));
                  window.history.replaceState(null, '', replayLink('timeline', start));
                }}
                onMap={() => {
                  setView('map');
                  window.history.replaceState(null, '', replayLink('map', replayStart.start));
                }}
              />
            </main>
          ) : screen === 'replay' ? (
            <main className="min-h-0 min-w-0 flex-1 max-md:overflow-auto">
              <ViewSwitch
                view={view}
                onView={(v) => {
                  setView(v);
                  window.history.replaceState(null, '', replayLink(v, replayStart.start));
                }}
              />
              <ReplayScreen
                key={replayStart.key}
                start={replayStart.start}
                onOpenAlert={(alert) => {
                  setAlertKey(keyOf(alert));
                  open('alerts');
                }}
                onGo={(at) => {
                  const start = at === undefined ? undefined : { at: new Date(at).toISOString() };
                  setReplayStart(({ key }) => ({ ...(start ? { start } : {}), key: key + 1 }));
                  // The address names the moment, so reloading or sharing it opens the same one.
                  window.history.replaceState(null, '', replayLink('map', start));
                }}
              />
            </main>
          ) : screen === 'alerts' ? (
            <main className="min-h-0 min-w-0 flex-1 max-md:overflow-auto">
              <AlertsScreen
                key={alertKey}
                picked={alertKey}
                onOpen={(start) => {
                  setReplayStart(({ key }) => ({ start, key: key + 1 }));
                  setView('timeline');
                  open('replay');
                }}
              />
            </main>
          ) : (
            <main className="min-h-0 flex-1 overflow-auto print:overflow-visible">
              {screen === 'changes' ? (
                <ChangesScreen
                  key={search.key}
                  query={search.query}
                  onReplay={(start) => {
                    setReplayStart(({ key }) => ({ start, key: key + 1 }));
                    // A change may have no alert to follow, so it opens on the map.
                    setView('map');
                    open('replay');
                  }}
                />
              ) : screen === 'incidents' ? (
                <IncidentsScreen
                  onOpen={(start) => {
                    setReplayStart(({ key }) => ({ start, key: key + 1 }));
                    setView('timeline');
                    open('replay');
                  }}
                />
              ) : screen === 'sources' ? (
                <SourcesScreen />
              ) : (
                <AgentScreen />
              )}
            </main>
          )}
        </ToolbarSlot.Provider>
      </div>
    </div>
  );
}

/** Replay's switch between the service map and the timeline of one alert. */
function ViewSwitch({ view, onView }: { view: ReplayView; onView: (view: ReplayView) => void }) {
  return (
    <PageTools>
      <div
        role="group"
        aria-label="View"
        className="border-card-line flex min-h-8 rounded-sm border"
      >
        {(['timeline', 'map'] as const).map((v) => (
          <button
            key={v}
            type="button"
            aria-pressed={view === v}
            onClick={() => {
              onView(v);
            }}
            className="aria-pressed:bg-accent aria-pressed:text-on-accent bg-surface hover:bg-hover px-3 font-medium first:rounded-l-sm last:rounded-r-sm aria-pressed:hover:bg-accent"
          >
            {v === 'map' ? 'Map' : 'Timeline'}
          </button>
        ))}
      </div>
    </PageTools>
  );
}

/** The top bar's search, which searches changes; Cmd or Ctrl and K focuses it. */
function Search({ onSearch }: { onSearch: (query: string) => void }) {
  const [query, setQuery] = useState('');
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        input.current?.focus();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('keydown', onKey);
    };
  }, []);
  return (
    <form
      role="search"
      className="bg-page border-card-line text-t3 focus-within:border-accent flex min-h-8 w-[340px] items-center gap-2 rounded-sm border px-2.5 max-lg:hidden"
      onSubmit={(e) => {
        e.preventDefault();
        onSearch(query.trim());
      }}
    >
      <svg
        aria-hidden="true"
        viewBox="0 0 16 16"
        className="size-4 shrink-0 fill-none stroke-current stroke-[1.5]"
        strokeLinecap="round"
      >
        <path d="M7 2.5a4.5 4.5 0 1 0 0 9a4.5 4.5 0 1 0 0-9M10.5 10.5L14 14" />
      </svg>
      <input
        ref={input}
        type="search"
        aria-label="Search all changes"
        placeholder="Search changes, services or people"
        value={query}
        onChange={(e) => {
          setQuery(e.target.value);
        }}
        className="text-t1 placeholder:text-t3 min-w-0 flex-1 bg-transparent outline-none"
      />
      <kbd className="border-card-line rounded-sm border px-1 font-sans text-[11px]">⌘K</kbd>
    </form>
  );
}

/** How many alerts, changes or sources the last 2 hours hold. */
function Count({ sidebar, screen }: { sidebar: Sidebar; screen: ScreenId }) {
  const count =
    screen === 'alerts'
      ? sidebar.alerts
      : screen === 'changes'
        ? sidebar.changes
        : screen === 'sources'
          ? sidebar.sources
          : undefined;
  if (count === undefined) return null;
  return (
    <span className="text-t3 ml-auto text-[11px] font-semibold tabular-nums max-md:hidden">
      {count}
    </span>
  );
}

/** Each watched cluster and how its agent is, then the server's version. */
function Clusters({ sidebar, health }: { sidebar: Sidebar; health: ServerHealth }) {
  return (
    <section
      aria-label="Clusters"
      className="text-secondary mt-auto grid gap-1 px-2.5 max-md:hidden"
    >
      {sidebar.clusters.length > 0 && (
        <>
          <h2 className="text-t3 m-0 pb-0.5 text-[11px] font-semibold">Clusters</h2>
          <ul className="m-0 grid list-none gap-1 p-0">
            {sidebar.clusters.map((c) => (
              <li
                key={c.name}
                className="grid min-w-0 grid-cols-[7px_minmax(0,1fr)] items-center gap-x-2"
              >
                <span
                  aria-hidden="true"
                  className={`size-[7px] rounded-full ${
                    c.offline ? 'bg-failing' : c.gap ? 'bg-affected' : 'bg-healthy'
                  }`}
                />
                <span className="text-t1 truncate" title={c.name}>
                  {c.name}
                </span>
                <span
                  className={`col-start-2 truncate text-[11.5px] ${
                    c.offline ? 'text-failing' : c.gap ? 'text-affected' : 'text-healthy'
                  }`}
                >
                  {c.status}
                </span>
              </li>
            ))}
          </ul>
        </>
      )}
      {health.state === 'reachable' && (
        <p className="text-t3 m-0 pt-1">
          {health.demo && 'Sample data. '}Server {health.version}
        </p>
      )}
    </section>
  );
}

function SignedIn({ me }: { me: Me }) {
  if (!me) return null;
  return (
    <form method="post" action="/auth/logout" className="text-secondary flex items-center gap-2">
      <span className="text-t3">{me.name}</span>
      <button type="submit" className="hover:bg-hover min-h-8 rounded-lg px-2">
        Sign out
      </button>
    </form>
  );
}

function HealthBadge({ health }: { health: ServerHealth }) {
  switch (health.state) {
    case 'checking':
      return <span className="text-secondary text-t3">Checking server</span>;
    case 'reachable':
      return (
        // The sidebar names the version; on a phone it is hidden, so the bar does.
        <span className="text-secondary text-t3 md:hidden">
          {health.demo && 'Sample data · '}Server v{health.version}
        </span>
      );
    case 'unreachable':
      return (
        <span role="status" className="text-secondary text-failing">
          Unreachable: {health.reason}
        </span>
      );
  }
}
