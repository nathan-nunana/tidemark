import { useState } from 'react';
import { ChangesScreen } from './ChangesScreen.tsx';
import { Logo } from './Logo.tsx';
import { type ReplayStart, ReplayScreen } from './ReplayScreen.tsx';
import { useServerHealth, type ServerHealth } from './server-health.ts';

const screens = [
  { id: 'replay', label: 'Replay' },
  { id: 'changes', label: 'Changes' },
  { id: 'agent', label: 'Ask an agent' },
  { id: 'sources', label: 'Sources' },
] as const;

type ScreenId = (typeof screens)[number]['id'];

export function App() {
  const [screen, setScreen] = useState<ScreenId>('replay');
  // Bumped on each "Replay from here", so the replay starts again at the change.
  const [replayStart, setReplayStart] = useState<{ start?: ReplayStart; key: number }>({
    key: 0,
  });
  const health = useServerHealth();
  const current = screens.find((s) => s.id === screen) ?? screens[0];

  return (
    <div className="grid h-screen grid-cols-[190px_minmax(0,1fr)] grid-rows-[60px_minmax(0,1fr)] gap-x-2.5 px-2.5 pb-2.5">
      <div className="flex items-center gap-2.5 px-2">
        <Logo size={28} />
        <span className="text-title font-semibold">Tidemark</span>
      </div>
      <header className="flex items-center justify-between">
        <h1 className="text-heading m-0 font-semibold">{current.label}</h1>
        <HealthBadge health={health} />
      </header>

      <nav aria-label="Screens" className="flex flex-col gap-1">
        {screens.map((s) => (
          <button
            key={s.id}
            type="button"
            aria-current={s.id === screen ? 'page' : undefined}
            onClick={() => {
              setScreen(s.id);
            }}
            className="hover:bg-hover aria-[current=page]:bg-tint aria-[current=page]:text-accent min-h-9 rounded-lg px-3 text-left"
          >
            {s.label}
          </button>
        ))}
      </nav>

      {screen === 'replay' ? (
        <main className="min-h-0 min-w-0">
          <ReplayScreen key={replayStart.key} start={replayStart.start} />
        </main>
      ) : (
        <main className="bg-panel min-h-0 overflow-auto rounded-2xl">
          {screen === 'changes' ? (
            <ChangesScreen
              onReplay={(start) => {
                setReplayStart(({ key }) => ({ start, key: key + 1 }));
                setScreen('replay');
              }}
            />
          ) : (
            <div className="text-t3 flex h-full items-center justify-center p-6">
              {current.label} is not built yet.
            </div>
          )}
        </main>
      )}
    </div>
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
