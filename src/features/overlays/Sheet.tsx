import { closeSheet } from "../../commands/navigation";

export function Sheet({
  title,
  children,
  wide,
}: {
  title: string;
  children: React.ReactNode;
  wide?: boolean;
}) {
  return (
    <div
      role="presentation"
      className="fixed inset-0 z-30 bg-scrim"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) closeSheet();
      }}
    >
      <dialog
        open
        aria-modal="true"
        aria-label={title}
        // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- scrollable dialog must be keyboard-focusable (WCAG 2.1.1)
        tabIndex={0}
        className={`fade-in absolute top-16 left-1/2 m-0 max-h-sheet-max -translate-x-1/2 overflow-y-auto rounded-lg border-0 bg-bg px-8 py-5 text-text shadow-float outline-none ${wide ? "w-sheet-wide" : "w-sheet"}`}
      >
        <div className="mb-4 text-title font-semibold">{title}</div>
        {children}
      </dialog>
    </div>
  );
}

export function Toggle({
  on,
  onChange,
  label,
}: {
  on: boolean;
  onChange: (on: boolean) => void;
  label: string;
}) {
  return (
    <button
      role="switch"
      aria-checked={on}
      aria-label={label}
      onClick={() => onChange(!on)}
      className={`relative h-5 w-9 rounded-full transition-colors ${on ? "bg-accent" : "bg-border"}`}
    >
      <span
        className={`absolute top-0.5 h-4 w-4 rounded-full bg-bg transition-all ${on ? "left-4.5" : "left-0.5"}`}
      />
    </button>
  );
}
