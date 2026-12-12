import type { View } from "../api/types";
import { useChrome } from "../state/chrome";
import {
  composeState,
  composerKind,
  subscribeCompose,
  useComposeState,
  type ComposeState,
} from "../state/compose";
import {
  convKey,
  listQuery,
  listQueryKey,
  undoTarget,
  useQueries,
  viewList,
  type QueryState,
} from "../state/queries";
import { targetsOf } from "./mail";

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

let cached: { chrome: ChromeState; queries: QueryState; compose: ComposeState; ctx: Ctx } | null =
  null;

function contextOf(chrome: ChromeState, queries: QueryState, compose: ComposeState): Ctx {
  if (cached?.chrome === chrome && cached.queries === queries && cached.compose === compose) {
    return cached.ctx;
  }
  const { account } = chrome;
  const cur = account === null ? undefined : chrome.perAccount[account];
  const app = queries.app;
  const summary = account === null ? null : (queries.accounts[account] ?? null);
  const lk = account !== null && cur ? listQueryKey(listQuery(account, cur.where)) : null;
  const entries = lk ? viewList(queries, lk).ids : [];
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
      ? (queries.conversations[convKey(screen.thread, screen.trashMode)] ?? null)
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
    undo: account !== null && undoTarget(queries, account) !== null,
    labels: summary?.labels.some((l) => !l.system) ?? false,
    accounts: app?.accounts.length ?? 0,
    muted: summary?.account.muted ?? false,
  };
  cached = { chrome, queries, compose, ctx };
  return ctx;
}

export function context(): Ctx {
  return contextOf(useChrome.getState(), useQueries.getState(), composeState());
}

export function useCtx(): Ctx {
  const chrome = useChrome((s) => s);
  const queries = useQueries((s) => s);
  const compose = useComposeState((s) => s);
  return contextOf(chrome, queries, compose);
}

export function subscribeCtx(onStoreChange: () => void) {
  const unsubChrome = useChrome.subscribe(onStoreChange);
  const unsubQueries = useQueries.subscribe(onStoreChange);
  const unsubCompose = subscribeCompose(onStoreChange);
  return () => {
    unsubChrome();
    unsubQueries();
    unsubCompose();
  };
}

export const isView = (c: Ctx, kind: View["kind"]) => c.view?.kind === kind;
