import { type ReactNode, createContext, useContext } from 'react';
import { createPortal } from 'react-dom';

/** The page toolbar beside the screen's title, where a screen puts its filters and time controls. */
export const ToolbarSlot = createContext<HTMLElement | null>(null);

/**
 * Puts its children in the page toolbar, wherever in the screen they are
 * rendered, so a control keeps its state where it is used. Without a
 * toolbar, as in a test of one screen, they render in place.
 */
export function PageTools({ children }: { children: ReactNode }) {
  const slot = useContext(ToolbarSlot);
  return slot ? createPortal(children, slot) : children;
}

/** A labelled dropdown, as a dashboard's variables are drawn. */
export function Variable({
  label,
  value,
  onChange,
  className = '',
  children,
}: {
  label: string;
  value: string;
  onChange: (value: string) => void;
  className?: string;
  children: ReactNode;
}) {
  return (
    <label className={`flex min-h-8 ${className}`}>
      <span className="bg-surface border-card-line text-t2 flex items-center rounded-l-sm border border-r-0 px-2.5 font-medium">
        {label}
      </span>
      <select
        aria-label={label}
        value={value}
        onChange={(e) => {
          onChange(e.target.value);
        }}
        className="bg-page border-card-line min-w-24 rounded-r-sm border px-2"
      >
        {children}
      </select>
    </label>
  );
}

/** A toolbar button, in the surface colour with a thin edge. */
export const toolButton =
  'bg-surface border-card-line hover:bg-hover inline-flex min-h-8 items-center gap-1.5 rounded-sm border px-3 font-medium whitespace-nowrap disabled:opacity-50';
