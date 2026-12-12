import { keyText, sheet as shortcutSheet } from "../../commands/runner";
import { Sheet } from "./Sheet";

export function ShortcutsSheet() {
  return (
    <Sheet title="Keyboard shortcuts" wide>
      <div className="grid grid-cols-2 gap-x-8 gap-y-5">
        {shortcutSheet().map(({ group, commands }) => (
          <div key={group}>
            <div className="mb-1 text-hint font-medium text-text-3 uppercase">{group}</div>
            {commands.map((cmd) => (
              <div
                key={cmd.id}
                className="flex min-h-7 items-center justify-between gap-3 border-b border-border-2 py-1 text-row"
              >
                <span className="text-text-2">{cmd.label}</span>
                <kbd className="shrink-0 rounded-sm bg-fill px-1.5 text-hint font-medium text-text-2">
                  {keyText(cmd)}
                </kbd>
              </div>
            ))}
          </div>
        ))}
      </div>
    </Sheet>
  );
}
