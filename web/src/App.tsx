import { useState } from 'react';
import { AgentScreen } from './AgentScreen.tsx';
import { ChangesScreen } from './ChangesScreen.tsx';
import { Logo } from './Logo.tsx';
import { type Me, useMe } from './me.ts';
import { type ReplayStart, ReplayScreen } from './ReplayScreen.tsx';
import { useServerHealth, type ServerHealth } from './server-health.ts';
import { SourcesScreen } from './SourcesScreen.tsx';

const screens = [
  { id: 'replay', label: 'Replay' },
  { id: 'changes', label: 'Changes' },
  { id: 'agent', label: 'Ask an agent' },
  { id: 'sources', label: 'Sources' },
] as const;

type ScreenId = (typeof screens)[number]['id'];

/** The screen, and for Replay the moment and service, a link opens at. */
function fromLink(): { screen: ScreenId; start?: ReplayStart } {
  const params = new URLSearchParams(window.location.search);
  const screen = screens.find((s) => s.id === params.get('screen'))?.id ?? 'replay';
  const at = params.get('t');
  const node = params.get('node');
  if (screen !== 'replay' || at === null || Number.isNaN(Date.parse(at))) return { screen };
  return { screen, start: { at, ...(node === null ? {} : { node }) } };
}

export function App() {
  const [link] = useState(fromLink);
  const [screen, setScreen] = useState<ScreenId>(link.screen);
  // Bumped on each "Replay from here", so the replay starts again at the change.
  const [replayStart, setReplayStart] = useState<{ start?: ReplayStart; key: number }>(() => ({
    ...(link.start ? { start: link.start } : {}),
    key: 0,
  }));
  const open = (id: ScreenId) => {
    setScreen(id);
    // The address names the screen, so reloading or sharing it opens the same one.
    window.history.replaceState(null, '', id === 'replay' ? '?' : `?screen=${id}`);
  };
  const health = useServerHealth();
  const me = useMe();
  const current = screens.find((s) => s.id === screen) ?? screens[0];

  return (
    <div className="grid h-dvh grid-cols-1 grid-rows-[52px_minmax(0,1fr)_auto] gap-x-2.5 px-2.5 md:grid-cols-[190px_minmax(0,1fr)] md:grid-rows-[60px_minmax(0,1fr)] md:pb-2.5">
      <div className="flex items-center gap-2.5 px-2 max-md:hidden">
        <Logo size={28} />
        <span className="text-title font-semibold">Tidemark</span>
      </div>
      <header className="flex min-w-0 items-center justify-between gap-3">
        <h1 className="text-heading m-0 flex items-center gap-2 font-semibold">
          <span className="md:hidden">
            <Logo size={24} />
          </span>
          {current.label}
        </h1>
        <div className="flex items-center gap-4">
          <HealthBadge health={health} />
          <SignedIn me={me} />
        </div>
      </header>

      <nav
        aria-label="Screens"
        className="flex flex-col gap-1 max-md:row-start-3 max-md:flex-row max-md:py-1.5"
      >
        {screens.map((s) => (
          <button
            key={s.id}
            type="button"
            aria-current={s.id === screen ? 'page' : undefined}
            onClick={() => {
              open(s.id);
            }}
            className="hover:bg-hover aria-[current=page]:bg-tint aria-[current=page]:text-accent min-h-9 rounded-lg px-3 text-left max-md:min-h-11 max-md:flex-1 max-md:px-1 max-md:text-center"
          >
            {s.label}
          </button>
        ))}
      </nav>

      {me && !me.admin && me.teams.length === 0 ? (
        <main className="bg-panel text-t3 flex min-h-0 items-center justify-center rounded-2xl p-6 max-md:row-start-2">
          <p role="status" className="max-w-md text-center">
            No team gives you access yet. Ask an admin to add one of your groups to the teams file.
          </p>
        </main>
      ) : screen === 'replay' ? (
        <main className="min-h-0 min-w-0 max-md:row-start-2 max-md:overflow-auto">
          <ReplayScreen key={replayStart.key} start={replayStart.start} />
        </main>
      ) : (
        <main className="bg-panel min-h-0 overflow-auto rounded-2xl max-md:row-start-2">
          {screen === 'changes' ? (
            <ChangesScreen
              onReplay={(start) => {
                setReplayStart(({ key }) => ({ start, key: key + 1 }));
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
    </div>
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
        <span className="text-secondary text-t3">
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
