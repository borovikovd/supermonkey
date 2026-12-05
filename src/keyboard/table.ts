import { useSyncExternalStore } from "react";

import {
  markDone,
  removeViewLabel,
  returnToInbox,
  spam,
  targetsOf,
  toggleRead,
  toggleStar,
  trash,
  undo,
} from "../commands";
import {
  blurComposer,
  closeComposerOnScreen,
  composeState,
  composerKind,
  discardOnScreen,
  mountedComposer,
  sendOnScreen,
  subscribeCompose,
  useComposeState,
  type ComposeState,
} from "../compose/session";
import { notSent, resumeDraftById, startCompose, startReply } from "../compose/start";
import { addAccount, act, subIdFor } from "../ipc/bridge";
import type { View } from "../ipc/types";
import {
  closeConversation,
  closeSearch,
  closeSheet,
  goTo,
  goToSplit,
  openConversation,
  openPalette,
  openSearch,
  openSheet,
  showSearchResults,
  switchAccountAt,
} from "../navigation";
import { useChrome } from "../store/chrome";
import { conversationData, listKey } from "../store/current";
import { useMirror } from "../store/mirror";
import {
  accountSummary,
  appState,
  undoTarget,
  viewLabel,
  viewList,
  type MirrorState,
} from "../store/mirror-core";
import { STATIC_VIEWS, type StaticViewCommand } from "../store/views";
import { reportSignIn, signInAgainOnScreen } from "../ui/AuthScreens";
import { bindingChips, bindingText, chordMatches, parseBinding, type Binding } from "./keymap";
import { clearLink, cycleLink, openLink } from "./links";
import {
  extendSelection,
  jumpSplit,
  moveHighlight,
  selectAll,
  selectMessage,
  toggleExpand,
  toggleExpandAll,
  toggleSelect,
} from "./nav";
import { measure } from "./meter";

export type Ctx = {
  account: number | null;
  signedOut: boolean;
  screen: "list" | "conversation";
  composer: "inline" | "screen" | null;
  composeBlurred: boolean;
  view: View | null;
  sheet: boolean;
  searchOpen: boolean;
  searchField: boolean;
  targets: boolean;
  rows: boolean;
  highlight: boolean;
  splits: number;
  link: boolean;
  selection: boolean;
  loaded: boolean;
  gone: boolean;
  undo: boolean;
  labels: boolean;
  accounts: number;
  muted: boolean;
};

type ChromeState = ReturnType<typeof useChrome.getState>;

let cached: { chrome: ChromeState; mirror: MirrorState; compose: ComposeState; ctx: Ctx } | null =
  null;

function contextOf(chrome: ChromeState, mirror: MirrorState, compose: ComposeState): Ctx {
  if (cached?.chrome === chrome && cached.mirror === mirror && cached.compose === compose) {
    return cached.ctx;
  }
  const { account } = chrome;
  const cur = account === null ? undefined : chrome.perAccount[account];
  const app = appState(mirror);
  const summary = account === null ? null : accountSummary(mirror, account);
  const subId = account !== null && cur ? subIdFor(listKey(account, cur.where)) : undefined;
  const entries = subId ? viewList(mirror, subId).ids : [];
  const shown = new Set(entries.map((e) => e.key));
  const view = cur?.where.kind === "view" ? cur.where.view : null;
  const screen = cur?.screen ?? { kind: "list" as const };
  const highlight = cur?.highlight != null && shown.has(cur.highlight);
  const targets =
    cur !== undefined &&
    targetsOf(
      screen.kind === "conversation" ? screen.thread : null,
      chrome.selection,
      cur.highlight,
      shown,
      view?.kind === "drafts",
    ).length > 0;
  const splits = new Set(entries.map((e) => e.split).filter((s) => s !== null)).size;
  const open =
    screen.kind === "conversation"
      ? conversationData(mirror, screen.thread, screen.trashMode)
      : null;
  const ctx: Ctx = {
    account,
    signedOut: app?.accounts.find((a) => a.id === account)?.needsSignin ?? false,
    screen: screen.kind,
    composer: composerKind(compose),
    composeBlurred: compose.blurred,
    view,
    sheet: chrome.sheet !== null,
    searchOpen: chrome.search !== null,
    searchField: chrome.search?.focus === "field",
    targets,
    rows: entries.length > 0,
    highlight,
    splits: view?.kind === "inbox" ? splits : 0,
    link: chrome.link !== null,
    selection: chrome.selection.length > 0,
    loaded: open !== null,
    gone: open?.gone ?? false,
    undo: account !== null && undoTarget(mirror, account) !== null,
    labels: summary?.labels.some((l) => !l.system) ?? false,
    accounts: app?.accounts.length ?? 0,
    muted: summary?.account.muted ?? false,
  };
  cached = { chrome, mirror, compose, ctx };
  return ctx;
}

export function context(): Ctx {
  return contextOf(useChrome.getState(), useMirror.getState(), composeState());
}

export function useCtx(): Ctx {
  const chrome = useChrome((s) => s);
  const mirror = useMirror((s) => s);
  const compose = useComposeState((s) => s);
  return contextOf(chrome, mirror, compose);
}

const mailScreen = (c: Ctx) => c.account !== null && !c.signedOut && c.composer === null;
const onList = (c: Ctx) => mailScreen(c) && c.screen === "list";
const inConversation = (c: Ctx) => mailScreen(c) && c.screen === "conversation";
const replies = (c: Ctx) => inConversation(c) && !c.gone;
const acts = (c: Ctx) => mailScreen(c) && c.targets;
const accountScreen = (c: Ctx) => c.account !== null && !c.signedOut;
const anyScreen = (c: Ctx) => c.account !== null;
const composing = (c: Ctx) => c.composer !== null;

const isView = (c: Ctx, kind: View["kind"]) => c.view?.kind === kind;

type Scope = "global" | "sheet" | "compose" | "search" | "mail";

const GROUPS = ["Navigate", "Act", "Write", "Go to"] as const;

export type PaletteTarget = { threads: number[]; highlight: string | null };

type Def = {
  label: string;
  dynamicLabel?: (c: Ctx) => string;
  button?: string;
  keys?: string | readonly string[];
  scope?: Scope;
  group?: (typeof GROUPS)[number];
  palette?: true | ((target: PaletteTarget) => void);
  hint?: string;
  when: (c: Ctx) => boolean;
  run: (c: Ctx, e?: KeyboardEvent, target?: PaletteTarget) => void;
  meter?: string | ((c: Ctx) => string);
};

const STATIC_VIEW_COMMANDS: readonly Command[] = STATIC_VIEWS.map((v) =>
  toCommand(v.command, {
    label: `Go to ${v.title}`,
    ...("button" in v ? { button: v.button } : {}),
    ...("key" in v ? { keys: v.key, group: "Go to" as const } : {}),
    palette: true,
    when: accountScreen,
    run: () => goTo({ kind: v.kind }),
    meter: "view",
  }),
);

const COMPOSE_FOCUS = [
  ["focus-to", "To", "Meta+Shift+O", "to"],
  ["focus-cc", "Cc", "Meta+Shift+C", "cc"],
  ["focus-bcc", "Bcc", "Meta+Shift+B", "bcc"],
  ["focus-subject", "Subject", "Meta+Shift+S", "subject"],
  ["focus-body", "Message", "Meta+Shift+M", "body"],
] as const;

type ComposeFocusCommand = (typeof COMPOSE_FOCUS)[number][0];

const COMPOSE_FOCUS_COMMANDS: readonly Command[] = COMPOSE_FOCUS.map(([id, label, keys, field]) =>
  toCommand(id, {
    label,
    keys,
    scope: "compose",
    group: "Write",
    when: composing,
    run: () => mountedComposer()?.focus(field),
  }),
);

function escape(c: Ctx) {
  if (c.link) clearLink();
  else if (c.screen === "conversation") closeConversation();
  else if (c.selection) useChrome.getState().setSelection([]);
  else if (c.searchOpen) closeSearch();
}

const DEFS = {
  "close-sheet": {
    label: "Close the sheet",
    keys: "Escape",
    scope: "sheet",
    when: (c) => c.sheet,
    run: closeSheet,
  },

  signin: {
    label: "Sign in again",
    keys: "Enter",
    group: "Navigate",
    palette: true,
    hint: "to sign in",
    when: (c) => c.signedOut && c.composer === null,
    run: signInAgainOnScreen,
  },

  done: {
    label: "Mark done",
    button: "Mark Done",
    keys: "e",
    group: "Act",
    palette: true,
    hint: "to Mark Done",
    when: (c) => acts(c) && !isView(c, "done"),
    run: (_c, _e, t) => markDone(t?.threads),
    meter: "e",
  },
  inbox: {
    label: "Return to inbox",
    keys: "Shift+E",
    group: "Act",
    palette: true,
    when: (c) => acts(c) && !isView(c, "inbox"),
    run: (_c, _e, t) => returnToInbox(t?.threads),
    meter: "e",
  },
  snooze: {
    label: "Snooze",
    keys: "h",
    group: "Act",
    palette: true,
    hint: "to snooze",
    when: acts,
    run: (_c, _e, t) => openPalette({ kind: "snooze" }, t?.threads),
  },
  trash: {
    label: "Trash",
    keys: "#",
    group: "Act",
    palette: true,
    when: (c) => acts(c) && !isView(c, "trash"),
    run: (_c, _e, t) => trash(t?.threads),
    meter: "#",
  },
  spam: {
    label: "Mark as spam",
    keys: "!",
    group: "Act",
    palette: (t) => openPalette({ kind: "spam" }, t.threads),
    when: (c) => acts(c) && !isView(c, "spam"),
    run: (_c, _e, t) => spam(t?.threads),
    meter: "!",
  },
  block: {
    label: "Block",
    palette: true,
    when: acts,
    run: (_c, _e, t) => openPalette({ kind: "block" }, t?.threads),
  },
  blocked: {
    label: "Blocked senders",
    palette: true,
    when: mailScreen,
    run: () => openPalette({ kind: "blocked" }),
  },
  star: {
    label: "Star or unstar",
    keys: "s",
    group: "Act",
    palette: true,
    when: acts,
    run: (_c, _e, t) => toggleStar(t?.threads),
    meter: "s",
  },
  unsubscribe: {
    label: "Unsubscribe",
    keys: "Meta+U",
    group: "Act",
    palette: true,
    when: acts,
    run: (_c, _e, t) => openPalette({ kind: "unsubscribe" }, t?.threads),
  },
  read: {
    label: "Mark read or unread",
    keys: "u",
    group: "Act",
    palette: true,
    when: acts,
    run: (_c, _e, t) => toggleRead(t?.threads),
    meter: "u",
  },
  "select-all": {
    label: "Select all",
    keys: "Meta+Shift+A",
    group: "Navigate",
    palette: true,
    when: (c) => onList(c) && c.rows,
    run: () => selectAll(false),
    meter: "x",
  },
  "select-from-here": {
    label: "Select all from here",
    keys: "Meta+A",
    group: "Navigate",
    palette: true,
    when: (c) => onList(c) && c.highlight,
    run: () => selectAll(true),
    meter: "x",
  },
  label: {
    label: "Add or remove label",
    keys: "l",
    group: "Act",
    palette: true,
    when: acts,
    run: (_c, _e, t) => openPalette({ kind: "labels" }, t?.threads),
  },
  unlabel: {
    label: "Remove current label",
    keys: "y",
    group: "Act",
    palette: true,
    when: (c) => acts(c) && c.view !== null && c.view.kind !== "sent" && viewLabel(c.view) !== null,
    run: (_c, _e, t) => removeViewLabel(t?.threads),
    meter: "e",
  },
  undo: {
    label: "Undo",
    keys: "z",
    group: "Act",
    palette: true,
    when: (c) => mailScreen(c) && c.undo,
    run: undo,
    meter: "z",
  },

  reply: {
    label: "Reply",
    keys: "r",
    group: "Write",
    palette: true,
    hint: "to Reply",
    when: (c) => replies(c) || (onList(c) && c.highlight && !isView(c, "drafts")),
    run: (_c, _e, t) => startReply("reply", t?.highlight),
    meter: (c) => (c.screen === "conversation" ? "replyInline" : "replyFromList"),
  },
  replyall: {
    label: "Reply all",
    keys: "Enter",
    group: "Write",
    palette: true,
    hint: "to Reply all",
    when: (c) => replies(c) && !c.link,
    run: (_c, _e, t) => startReply("replyAll", t?.highlight),
    meter: "replyInline",
  },
  forward: {
    label: "Forward",
    keys: "f",
    group: "Write",
    palette: true,
    when: (c) => replies(c) || (onList(c) && c.highlight && !isView(c, "drafts")),
    run: (_c, _e, t) => startReply("forward", t?.highlight),
    meter: (c) => (c.screen === "conversation" ? "replyInline" : "replyFromList"),
  },
  compose: {
    label: "Compose",
    keys: "c",
    group: "Write",
    palette: true,
    hint: "to compose",
    when: mailScreen,
    run: startCompose,
  },
  search: {
    label: "Search",
    keys: "/",
    group: "Navigate",
    palette: true,
    when: mailScreen,
    run: openSearch,
    meter: "search",
  },

  "g-imp": {
    label: "Go to Important",
    keys: "g i",
    group: "Go to",
    palette: true,
    when: accountScreen,
    run: () => goToSplit("important"),
    meter: "view",
  },
  "g-other": {
    label: "Go to Other",
    keys: "g o",
    group: "Go to",
    palette: true,
    when: accountScreen,
    run: () => goToSplit("other"),
    meter: "view",
  },
  "g-label": {
    label: "Go to label",
    keys: "g l",
    group: "Go to",
    palette: true,
    when: (c) => accountScreen(c) && c.labels,
    run: () => openPalette({ kind: "goLabel" }),
  },

  "split-add": {
    label: "Add to split",
    palette: true,
    when: acts,
    run: (_c, _e, t) => openPalette({ kind: "addToSplit" }, t?.threads),
  },
  "split-imp": {
    label: "Move to Important",
    palette: true,
    when: acts,
    run: (_c, _e, t) => openPalette({ kind: "addToSplit", preset: "important" }, t?.threads),
  },
  "split-other": {
    label: "Move to Other",
    palette: true,
    when: acts,
    run: (_c, _e, t) => openPalette({ kind: "addToSplit", preset: "other" }, t?.threads),
  },
  "split-settings": {
    label: "Split Inbox settings",
    palette: true,
    when: mailScreen,
    run: () => openSheet("splits"),
  },
  switch: {
    label: "Switch account",
    palette: true,
    when: (c) => c.accounts > 1,
    run: () => openPalette({ kind: "switchAccount" }),
  },
  "account-n": {
    label: "Switch account",
    keys: "Control+1…9",
    scope: "global",
    group: "Navigate",
    when: anyScreen,
    run: (_c, e) => {
      if (e) switchAccountAt(Number(e.code.slice(5)) - 1);
    },
    meter: "account",
  },
  "add-account": {
    label: "Add account",
    palette: true,
    when: anyScreen,
    run: () => reportSignIn(addAccount()),
  },
  mute: {
    label: "Mute notifications",
    dynamicLabel: (c) => (c.muted ? "Unmute notifications" : "Mute notifications"),
    palette: true,
    when: anyScreen,
    run: (c) => {
      if (c.account !== null)
        act({ type: "setSetting", setting: "muted", account: c.account, on: !c.muted });
    },
  },
  settings: {
    label: "Settings",
    keys: "Meta+,",
    scope: "global",
    group: "Navigate",
    palette: true,
    when: anyScreen,
    run: () => openSheet("settings"),
  },
  shortcuts: {
    label: "Keyboard shortcuts",
    keys: "?",
    group: "Navigate",
    palette: true,
    when: mailScreen,
    run: () => openSheet("shortcuts"),
  },
  palette: {
    label: "Commands",
    keys: "Meta+K",
    group: "Navigate",
    hint: "for commands",
    when: (c) => anyScreen(c) && c.composer === null,
    run: () => openPalette({ kind: "commands" }),
    meter: "palette",
  },

  next: {
    label: "Next conversation",
    keys: "j",
    group: "Navigate",
    when: (c) => mailScreen(c) && c.rows,
    run: () => moveHighlight(1),
    meter: (c) => (c.screen === "conversation" ? "open" : "j"),
  },
  prev: {
    label: "Previous conversation",
    keys: "k",
    group: "Navigate",
    when: (c) => mailScreen(c) && c.rows,
    run: () => moveHighlight(-1),
    meter: (c) => (c.screen === "conversation" ? "open" : "k"),
  },
  open: {
    label: "Open conversation",
    keys: "Enter",
    group: "Navigate",
    when: (c) => onList(c) && c.highlight && !isView(c, "drafts"),
    run: () => {
      const highlight = useChrome.getState().current()?.highlight;
      if (highlight != null) openConversation(Number(highlight));
    },
    meter: "open",
  },
  "open-draft": {
    label: "Open draft",
    keys: "Enter",
    group: "Navigate",
    hint: "to open draft",
    when: (c) => onList(c) && c.highlight && isView(c, "drafts"),
    run: () => {
      const highlight = useChrome.getState().current()?.highlight;
      if (highlight != null) resumeDraftById(highlight);
    },
  },
  escape: {
    label: "Back to the list, or close",
    keys: "Escape",
    group: "Navigate",
    when: (c) =>
      mailScreen(c) && (c.link || c.screen === "conversation" || c.selection || c.searchOpen),
    run: escape,
  },
  back: {
    label: "Back",
    when: (c) => c.composer === "screen" || (c.account !== null && c.screen === "conversation"),
    run: (c) => (c.composer === "screen" ? closeComposerOnScreen() : closeConversation()),
  },
  "next-split": {
    label: "Next split",
    keys: "Tab",
    group: "Navigate",
    when: (c) => onList(c) && c.splits > 1,
    run: () => jumpSplit(1),
  },
  "prev-split": {
    label: "Previous split",
    keys: "Shift+Tab",
    group: "Navigate",
    when: (c) => onList(c) && c.splits > 1,
    run: () => jumpSplit(-1),
  },
  "next-link": {
    label: "Next link in the conversation",
    keys: "Tab",
    group: "Navigate",
    when: inConversation,
    run: () => cycleLink(false),
  },
  "prev-link": {
    label: "Previous link",
    keys: "Shift+Tab",
    group: "Navigate",
    when: inConversation,
    run: () => cycleLink(true),
  },
  "open-link": {
    label: "Open the link",
    keys: "Enter",
    group: "Navigate",
    when: (c) => inConversation(c) && c.link,
    run: openLink,
  },
  "next-message": {
    label: "Next message",
    keys: "n",
    group: "Navigate",
    when: (c) => inConversation(c) && c.loaded,
    run: (c) => withConversation(c, (d) => selectMessage(d, 1)),
  },
  "prev-message": {
    label: "Previous message",
    keys: "p",
    group: "Navigate",
    when: (c) => inConversation(c) && c.loaded,
    run: (c) => withConversation(c, (d) => selectMessage(d, -1)),
  },
  "toggle-message": {
    label: "Expand or collapse message",
    keys: "o",
    group: "Navigate",
    when: (c) => inConversation(c) && c.loaded,
    run: (c) => withConversation(c, toggleExpand),
  },
  "expand-all": {
    label: "Expand everything",
    keys: "Shift+O",
    group: "Navigate",
    when: inConversation,
    run: toggleExpandAll,
  },
  select: {
    label: "Select",
    keys: "x",
    group: "Navigate",
    when: (c) => onList(c) && c.highlight,
    run: toggleSelect,
    meter: "x",
  },
  "extend-down": {
    label: "Extend the selection down",
    keys: "Shift+J",
    group: "Navigate",
    when: (c) => onList(c) && c.rows,
    run: () => extendSelection(1),
    meter: "x",
  },
  "extend-up": {
    label: "Extend the selection up",
    keys: "Shift+K",
    group: "Navigate",
    when: (c) => onList(c) && c.rows,
    run: () => extendSelection(-1),
    meter: "x",
  },

  "search-results": {
    label: "See results",
    keys: ["Enter", "ArrowDown"],
    scope: "search",
    group: "Navigate",
    hint: "to see results",
    when: (c) => c.searchField,
    run: showSearchResults,
  },
  "search-close": {
    label: "Close search",
    keys: "Escape",
    scope: "search",
    group: "Navigate",
    hint: "to close search",
    when: (c) => c.searchOpen,
    run: closeSearch,
  },

  send: {
    label: "Send",
    keys: "Meta+Enter",
    scope: "compose",
    group: "Write",
    palette: true,
    hint: "to Send",
    when: composing,
    run: () => sendOnScreen(notSent),
  },
  attach: {
    label: "Attach a file",
    button: "Attach",
    keys: "Meta+Shift+A",
    scope: "compose",
    group: "Write",
    palette: true,
    when: composing,
    run: () => mountedComposer()?.attach(),
  },
  discard: {
    label: "Discard draft",
    button: "Discard",
    keys: "Meta+Shift+,",
    scope: "compose",
    group: "Write",
    palette: true,
    when: composing,
    run: discardOnScreen,
  },
  from: {
    label: "From",
    keys: "Meta+Shift+F",
    scope: "compose",
    group: "Write",
    when: composing,
    run: () => openPalette({ kind: "from" }),
  },
  "compose-k": {
    label: "Insert a link, or draft actions",
    keys: "Meta+K",
    scope: "compose",
    group: "Write",
    hint: "for commands",
    when: composing,
    run: (c) => {
      const handle = mountedComposer();
      if (!c.composeBlurred && handle?.editorFocused()) handle.openLink();
      else openPalette({ kind: "commands" });
    },
  },
  "compose-escape": {
    label: "Leave the editor, then close",
    keys: "Escape",
    scope: "compose",
    group: "Write",
    hint: "to close",
    when: composing,
    run: (c) => {
      if (mountedComposer()?.closeLink()) return;
      if (!c.composeBlurred) blurComposer();
      else closeComposerOnScreen();
    },
  },
  "compose-edit": {
    label: "Back to the editor",
    keys: "Enter",
    scope: "compose",
    group: "Write",
    hint: "to edit",
    when: (c) => composing(c) && c.composeBlurred,
    run: () => mountedComposer()?.focus("body"),
  },
} satisfies Record<string, Def>;

export type CommandId = keyof typeof DEFS | StaticViewCommand | ComposeFocusCommand;

export type Command = Def & { id: string; scope: Scope; bindings: Binding[] };

function withConversation(
  c: Ctx,
  run: (data: NonNullable<ReturnType<typeof conversationData>>) => void,
) {
  const screen = useChrome.getState().current()?.screen;
  if (c.screen !== "conversation" || screen?.kind !== "conversation") return;
  const data = conversationData(useMirror.getState(), screen.thread, screen.trashMode);
  if (data) run(data);
}

function toCommand(id: string, def: Def): Command {
  const keys = def.keys === undefined ? [] : typeof def.keys === "string" ? [def.keys] : def.keys;
  return { ...def, id, scope: def.scope ?? "mail", bindings: keys.map(parseBinding) };
}

const COMMANDS: readonly Command[] = [
  ...Object.entries(DEFS).map(([id, def]: [string, Def]) => toCommand(id, def)),
  ...STATIC_VIEW_COMMANDS,
  ...COMPOSE_FOCUS_COMMANDS,
];

const BY_ID = new Map(COMMANDS.map((c) => [c.id, c]));

export function command(id: CommandId): Command {
  const c = BY_ID.get(id);
  if (!c) throw new Error(`no command ${id}`);
  return c;
}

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

function subscribeCtx(onStoreChange: () => void) {
  const unsubChrome = useChrome.subscribe(onStoreChange);
  const unsubMirror = useMirror.subscribe(onStoreChange);
  const unsubCompose = subscribeCompose(onStoreChange);
  return () => {
    unsubChrome();
    unsubMirror();
    unsubCompose();
  };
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
