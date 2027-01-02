import type { ReactNode } from 'react';

/**
 * A bordered panel with a title row, as dashboards draw them: the title, a
 * quiet note beside it, and actions on the right.
 */
export function Panel({
  title,
  info,
  actions,
  label,
  level = 2,
  className = '',
  body = 'min-h-0 flex-1 px-3 pb-3',
  children,
}: {
  title: ReactNode;
  info?: ReactNode;
  actions?: ReactNode;
  /** Names the panel for assistive tech when the title alone doesn't. */
  label?: string;
  /** The title's heading level, where the page has a heading above the panels. */
  level?: 2 | 3;
  className?: string;
  /** Classes for the part under the title row. */
  body?: string;
  children: ReactNode;
}) {
  const Title = level === 2 ? 'h2' : 'h3';
  return (
    <section
      aria-label={label}
      className={`bg-panel border-line flex min-h-0 min-w-0 flex-col rounded-md border ${className}`}
    >
      <header className="flex min-h-8 shrink-0 flex-wrap items-center gap-x-2 py-1 pr-2 pl-3">
        <Title className="m-0 text-[13px] font-semibold">{title}</Title>
        {info !== undefined && <span className="text-secondary text-t3">{info}</span>}
        {actions !== undefined && (
          <div className="ml-auto flex flex-wrap items-center gap-2">{actions}</div>
        )}
      </header>
      <div className={body}>{children}</div>
    </section>
  );
}

/** The triangle an alert strip starts with, in the colour of what is wrong. */
export function WarningIcon({ className }: { className: string }) {
  return (
    <svg
      aria-hidden="true"
      viewBox="0 0 16 16"
      className={`mt-0.5 size-4 shrink-0 fill-none stroke-current stroke-[1.5] ${className}`}
    >
      <path d="M8 2l6.5 11.5h-13zM8 6.5v3M8 11.5v.1" strokeLinejoin="round" />
    </svg>
  );
}
