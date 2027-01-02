// A rewind arrow around a wave: the time slider going back, and the tide.
// A white mark on a solid tile in the accent blue, the same in light and
// dark, like the UI's primary buttons.
export function Logo({ size }: { size: number }) {
  return (
    <svg aria-hidden="true" width={size} height={size} viewBox="0 0 64 64">
      <rect width="64" height="64" rx="10" className="fill-brand" />
      <path
        d="M14.3 36A18 18 0 1 0 25 16.4"
        className="stroke-white"
        fill="none"
        strokeWidth="6"
        strokeLinecap="round"
      />
      <path
        d="M14.5 22.5L20 10.5L27.5 23.5Z"
        className="fill-white stroke-white"
        strokeWidth="3"
        strokeLinejoin="round"
      />
      <path
        d="M24 35.2c2.7-3.4 5.3-3.4 8 0s5.3 3.4 8 0"
        className="stroke-white"
        fill="none"
        strokeWidth="5.5"
        strokeLinecap="round"
      />
    </svg>
  );
}
