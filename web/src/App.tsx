import { useState } from 'react';
import { Logo } from './Logo.tsx';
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

      <main className="bg-panel text-t3 flex items-center justify-center rounded-2xl">
        No changes recorded yet. Connect a source to start the timeline.
      </main>
    </div>
  );
}

function HealthBadge({ health }: { health: ServerHealth }) {
  switch (health.state) {
    case 'checking':
      return <span className="text-secondary text-t3">Checking server</span>;
    case 'reachable':
      return <span className="text-secondary text-t3">Server v{health.version}</span>;
    case 'unreachable':
      return (
        <span role="status" className="text-secondary text-failing">
          Unreachable: {health.reason}
        </span>
      );
  }
}
