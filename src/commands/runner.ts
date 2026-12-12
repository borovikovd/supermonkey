import { useSyncExternalStore } from "react";

import { context, isView, subscribeCtx, type Ctx } from "./context";
import { bindingChips, bindingText, chordMatches, parseBinding, type Binding } from "./keymap";
import { measure } from "./meter";
import {
  COMMANDS,
  GROUPS,
  command,
  type Command,
  type CommandId,
  type PaletteTarget,
  type Scope,
} from "./table";

export { command, type Command, type CommandId, type PaletteTarget };

export const labelOf = (cmd: Command, c: Ctx) => cmd.dynamicLabel?.(c) ?? cmd.label;

export const keyText = (cmd: Command) => (cmd.bindings[0] ? bindingText(cmd.bindings[0]) : "");

export const keyChips = (cmd: Command) => (cmd.bindings[0] ? bindingChips(cmd.bindings[0]) : []);

export const accountChips = (n: number) => bindingChips(parseBinding(`Control+${n}`));

function titleOf(cmd: Command): string {
  const name = cmd.button ?? cmd.label;
  const keys = keyText(cmd);
  return keys ? `${name} (${keys})` : name;
}

export const hintOf = (cmd: Command) => `${keyText(cmd)} ${cmd.hint ?? cmd.label}`;

export const shortHintOf = (cmd: Command) => `${keyChips(cmd).join("")} ${cmd.hint ?? cmd.label}`;

export function paletteCommands(c: Ctx): Command[] {
  return COMMANDS.filter(
    (cmd) =>
      cmd.palette !== undefined &&
      cmd.when(c) &&
      (c.composer === null) === (cmd.scope !== "compose"),
  );
}

export function runFromPalette(cmd: Command, target: PaletteTarget) {
  if (typeof cmd.palette === "function") cmd.palette(target);
  else cmd.run(context(), undefined, target);
}

export function hints(c: Ctx): Command[] {
  const ids: CommandId[] =
    c.composer !== null
      ? ["send", "compose-escape", "compose-k"]
      : c.signedOut
        ? ["signin", "palette"]
        : c.searchField
          ? ["search-results", "search-close"]
          : c.screen === "conversation"
            ? ["done", "reply", "replyall", "palette"]
            : isView(c, "drafts")
              ? ["open-draft", "compose", "palette"]
              : ["done", "snooze", "palette"];
  return ids.map(command).filter((cmd) => cmd.when(c));
}

export function sheet(): { group: (typeof GROUPS)[number]; commands: Command[] }[] {
  return GROUPS.map((group) => ({
    group,
    commands: COMMANDS.filter((cmd) => cmd.group === group && cmd.bindings.length > 0),
  }));
}

export function useCommand(id: CommandId) {
  const cmd = command(id);
  const enabled = useSyncExternalStore(subscribeCtx, () => cmd.when(context()));
  return { title: titleOf(cmd), enabled, run: () => cmd.run(context()) };
}

type Chord = Binding[number];

let prefix: Chord | null = null;
let prefixTimer: ReturnType<typeof setTimeout> | undefined;

const sameChord = (a: Chord, b: Chord) =>
  a.key === b.key &&
  a.meta === b.meta &&
  a.shift === b.shift &&
  a.ctrl === b.ctrl &&
  a.alt === b.alt;

function runCommand(cmd: Command, c: Ctx, e: KeyboardEvent, start: number) {
  cmd.run(c, e);
  const meter = typeof cmd.meter === "function" ? cmd.meter(c) : cmd.meter;
  if (meter) measure(meter, start);
}

export function runKey(scope: Scope, e: KeyboardEvent, c: Ctx, start: number): boolean {
  const inScope = COMMANDS.filter((cmd) => cmd.scope === scope);
  if (prefix !== null && scope === "mail") {
    if (e.repeat) {
      e.preventDefault();
      return true;
    }
    const first = prefix;
    prefix = null;
    clearTimeout(prefixTimer);
    e.preventDefault();
    const cmd = inScope.find(
      (x) =>
        x.when(c) &&
        x.bindings.some(
          (b) => b[0] !== undefined && sameChord(b[0], first) && b[1] && chordMatches(b[1], e),
        ),
    );
    if (cmd) runCommand(cmd, c, e, start);
    return true;
  }
  const starts = inScope.flatMap((x) =>
    x.when(c) ? x.bindings.filter((b) => b.length === 2 && b[0] && chordMatches(b[0], e)) : [],
  );
  const opener = starts[0]?.[0];
  if (opener) {
    e.preventDefault();
    prefix = opener;
    clearTimeout(prefixTimer);
    prefixTimer = setTimeout(() => {
      prefix = null;
    }, 1500);
    return true;
  }
  const matching = inScope.filter((x) =>
    x.bindings.some((b) => b.length === 1 && b[0] && chordMatches(b[0], e)),
  );
  const cmd = matching.find((x) => x.when(c));
  if (cmd) {
    e.preventDefault();
    runCommand(cmd, c, e, start);
    return true;
  }
  if (scope === "mail" && matching.length > 0 && !e.metaKey && !e.ctrlKey && !e.altKey) {
    e.preventDefault();
    return true;
  }
  return false;
}
