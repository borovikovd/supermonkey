import {
  markDone,
  removeViewLabel,
  returnToInbox,
  spam,
  toggleRead,
  toggleStar,
  trash,
  undo,
} from "./mail";
import {
  blurComposer,
  closeComposerOnScreen,
  discardOnScreen,
  mountedComposer,
  sendOnScreen,
} from "./compose-session";
import { notSent, resumeDraftById, startCompose, startReply } from "./compose-start";
import { addAccount, queueSetSetting } from "../api/client";
import type { ConversationData } from "../api/types";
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
} from "./navigation";
import { useChrome } from "../state/chrome";
import { convKey, useQueries } from "../state/queries";
import { canRemoveFromView, STATIC_VIEWS, type StaticViewCommand } from "../state/views";
import { reportSignIn, signInAgainOnScreen } from "../state/auth";
import { isView, type Ctx } from "./context";
import { parseBinding, type Binding } from "./keymap";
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
} from "./list-nav";

const mailScreen = (c: Ctx) => c.account !== null && !c.signedOut && c.composer === null;
const onList = (c: Ctx) => mailScreen(c) && c.screen === "list";
const inConversation = (c: Ctx) => mailScreen(c) && c.screen === "conversation";
const replies = (c: Ctx) => inConversation(c) && !c.gone;
const acts = (c: Ctx) => mailScreen(c) && c.targets;
const accountScreen = (c: Ctx) => c.account !== null && !c.signedOut;
const anyScreen = (c: Ctx) => c.account !== null;
const composing = (c: Ctx) => c.composer !== null;

export type Scope = "global" | "sheet" | "compose" | "search" | "mail";

export const GROUPS = ["Navigate", "Act", "Write", "Go to"] as const;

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
    when: (c) => acts(c) && c.view !== null && canRemoveFromView(c.view),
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
        void queueSetSetting({ setting: "muted", account: c.account, on: !c.muted });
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

function withConversation(c: Ctx, run: (data: ConversationData) => void) {
  const screen = useChrome.getState().current()?.screen;
  if (c.screen !== "conversation" || screen?.kind !== "conversation") return;
  const data = useQueries.getState().conversations[convKey(screen.thread, screen.trashMode)];
  if (data) run(data);
}

function toCommand(id: string, def: Def): Command {
  const keys = def.keys === undefined ? [] : typeof def.keys === "string" ? [def.keys] : def.keys;
  return { ...def, id, scope: def.scope ?? "mail", bindings: keys.map(parseBinding) };
}

export const COMMANDS: readonly Command[] = [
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
