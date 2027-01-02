// A rewind arrow around a wave: the time slider going back, and the tide.
// An outlined tile in the theme's panel and accent colours, so it follows
// light and dark like the rest of the UI.
export function Logo({ size }: { size: number }) {
  return (
    <svg aria-hidden="true" width={size} height={size} viewBox="0 0 64 64">
      <rect
        x="1.5"
        y="1.5"
        width="61"
        height="61"
        rx="8"
        className="fill-panel stroke-accent"
        strokeWidth="3"
      />
      <path
        d="M14.3 36A18 18 0 1 0 25 16.4"
        className="stroke-accent"
        fill="none"
        strokeWidth="6"
        strokeLinecap="round"
      />
      <path
        d="M14.5 22.5L20 10.5L27.5 23.5Z"
        className="fill-accent stroke-accent"
        strokeWidth="3"
        strokeLinejoin="round"
      />
      <path
        d="M24 35.2c2.7-3.4 5.3-3.4 8 0s5.3 3.4 8 0"
        className="stroke-accent"
        fill="none"
        strokeWidth="5.5"
        strokeLinecap="round"
      />
    </svg>
  );
}
