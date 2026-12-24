import { closeComposerOnScreen } from "./compose-session";
import type { View } from "../api/types";
import { dom, listScroll, useChrome, type PaletteMode, type Sheet } from "../state/chrome";
import { runThreadAction } from "../state/mutations";
import {
  convKey,
  isAccountRefreshing,
  isListRefreshing,
  listQueryKey,
  useQueries,
} from "../state/queries";
import {
  currentListLoaded,
  currentListQuery,
  currentListView,
  currentView,
  listShowsTrash,
  rowOf,
  splitIdOf,
  visibleIds,
} from "../state/selectors";
import { waitForQueries } from "../state/wait";

const chrome = () => useChrome.getState();

export function goTo(view: View) {
  if (chrome().account === null) return;
  closeComposerOnScreen();
  chrome().showList({ kind: "view", view });
}

export function visibleSplits(): { split: number; first: string }[] {
  const list = currentListView();
  if (!list || currentView()?.kind !== "inbox") return [];
  const out: { split: number; first: string }[] = [];
  for (const e of list.ids) {
    if (e.split !== null && !out.some((s) => s.split === e.split))
      out.push({ split: e.split, first: e.key });
  }
  return out;
}

let stopSplitWait: (() => void) | null = null;

export function goToSplit(kind: "important" | "other") {
  goTo({ kind: "inbox" });
  const target = splitIdOf(kind);
  chrome().forceSplit(target);
  stopSplitWait?.();
  const { account } = chrome();
  stopSplitWait = waitForQueries({
    find: () => visibleSplits().find((s) => s.split === target),
    left: (s) => s.account !== account || currentView()?.kind !== "inbox",
    run: (split) => chrome().setHighlight(split.first),
  });
}

export function highlight(key: string, opts: { headerToTop?: boolean } = {}) {
  if (opts.headerToTop) listScroll.headerToTop = true;
  chrome().setHighlight(key);
}

export function markReadOnOpen(thread: number, unread?: boolean, boundAccount?: number) {
  const account = boundAccount ?? chrome().account;
  const isUnread = unread ?? rowOf(String(thread))?.unread ?? true;
  if (account === null || !isUnread) return;
  runThreadAction({ command: "mark_read_on_open", args: { account, thread } });
}

function markReadWhenLoaded(account: number, thread: number, trashMode: boolean) {
  const ck = convKey(thread, trashMode);
  const loaded = () => useQueries.getState().conversations[ck];
  const onScreen = () => {
    const c = chrome();
    const screen = c.current()?.screen;
    return (
      c.account === account &&
      screen?.kind === "conversation" &&
      screen.thread === thread &&
      screen.trashMode === trashMode
    );
  };
  waitForQueries({
    find: loaded,
    left: () => !onScreen(),
    run: (conv) =>
      markReadOnOpen(
        thread,
        conv.messages.some((m) => m.unread),
        account,
      ),
  });
}

export function openConversation(thread: number, row?: string) {
  closeComposerOnScreen();
  const { account } = chrome();
  const view = currentView();
  const trashMode = listShowsTrash();
  const from =
    row ?? (view?.kind === "drafts" ? chrome().current()?.highlight : null) ?? String(thread);
  chrome().showConversation(thread, trashMode, from);
  if (account !== null) markReadWhenLoaded(account, thread, trashMode);
}

export function closeConversation() {
  closeComposerOnScreen();
  chrome().leaveConversation();
}

const lastSeen = new Map<number, { focus: string; ids: string[] }>();

export function focusOf(): string | null {
  const cur = chrome().current();
  if (!cur) return null;
  return cur.screen.kind === "conversation"
    ? (cur.highlight ?? String(cur.screen.thread))
    : cur.highlight;
}

export function formerNeighbor(
  focus: string,
  ids: string[],
  forward: boolean,
): string | null | undefined {
  const { account } = chrome();
  const seen = account === null ? undefined : lastSeen.get(account);
  if (seen?.focus !== focus) return undefined;
  const shown = new Set(ids);
  const at = seen.ids.indexOf(focus);
  const after = seen.ids.slice(at + 1).find((k) => shown.has(k));
  const before = seen.ids.slice(0, Math.max(at, 0)).findLast((k) => shown.has(k));
  return (forward ? (after ?? before) : (before ?? after)) ?? null;
}

function listSettled(account: number): boolean {
  const q = currentListQuery();
  if (!q) return false;
  const lk = listQueryKey(q);
  if (isAccountRefreshing(account) || isListRefreshing(lk)) return false;
  const s = useQueries.getState();
  const acct = s.accounts[account];
  if (!acct || acct.account.syncStatus === "syncing") return false;
  const list = s.lists[lk];
  return Boolean(list?.loaded && !list.searching);
}

function followFocus() {
  const c = chrome();
  const cur = c.current();
  if (c.account === null || !cur) return;
  const ids = visibleIds();
  const focus = focusOf();
  const settled = listSettled(c.account);
  if (focus === null) {
    const top = ids[0];
    if (cur.screen.kind === "list" && top !== undefined) {
      c.setDefaultHighlight(top, settled);
    }
    return;
  }
  // Keep an unpinned default highlight anchored to the top row while initial
  // sync or a remote listing streams rows out of order, then pin once settled.
  if (cur.screen.kind === "list" && !cur.highlightPinned) {
    const top = ids[0];
    if (top !== undefined && (top !== focus || settled)) {
      c.setDefaultHighlight(top, settled);
      lastSeen.set(c.account, { focus: top, ids });
      return;
    }
  }
  if (ids.includes(focus)) {
    lastSeen.set(c.account, { focus, ids });
    return;
  }
  if (cur.screen.kind !== "list" || !currentListLoaded()) return;
  c.setHighlight(formerNeighbor(focus, ids, true) ?? null);
}

export function trackFocus() {
  const stopQueries = useQueries.subscribe(followFocus);
  const stopChrome = useChrome.subscribe(followFocus);
  return () => {
    stopQueries();
    stopChrome();
  };
}

export function moveOn(acted: number[]) {
  const screen = chrome().current()?.screen;
  if (screen?.kind !== "conversation" || !acted.includes(screen.thread)) return;
  const focus = String(screen.thread);
  const ids = visibleIds();
  if (ids.includes(focus)) return;
  const next = formerNeighbor(focus, ids, true);
  if (next === undefined) return;
  if (next === null) closeConversation();
  else openConversation(Number(next));
}

export function openSearch() {
  if (chrome().account === null) return;
  chrome().openSearch();
  requestAnimationFrame(() => dom.searchInput?.focus());
}

export function editSearch(query: string) {
  if (query.trim()) closeComposerOnScreen();
  chrome().setSearchQuery(query);
}

export function showSearchResults() {
  dom.searchInput?.blur();
  chrome().setSearchFocus("results");
}

export function closeSearch() {
  closeComposerOnScreen();
  dom.searchInput?.blur();
  chrome().closeSearch();
}

export function switchAccount(account: number) {
  const c = chrome();
  if (c.account === account) return;
  closeComposerOnScreen();
  if (c.account !== null) c.leaveConversation();
  c.setAccount(account);
  c.closeSheet();
  if (c.current()?.screen.kind !== "list") c.leaveConversation();
}

export function switchAccountAt(index: number) {
  const a = useQueries.getState().app?.accounts[index];
  if (a) switchAccount(a.id);
}

let rail: number[] = [];

export function followAccounts(ids: number[]) {
  const before = rail;
  rail = ids;
  const { account } = chrome();
  if (account !== null && ids.includes(account)) return;
  closeComposerOnScreen();
  chrome().setAccount(account === null ? (ids[0] ?? null) : successor(before, ids, account));
}

function successor(before: number[], ids: number[], removed: number): number | null {
  const at = before.indexOf(removed);
  if (at < 0) return ids[0] ?? null;
  return before.slice(at + 1).find((id) => ids.includes(id)) ?? ids.at(-1) ?? null;
}

export function openNotification(account: number, thread: number | null) {
  switchAccount(account);
  goTo({ kind: "inbox" });
  if (thread !== null) chrome().setHighlight(String(thread));
}

export const openPalette = (mode: PaletteMode, threads?: number[]) => {
  chrome().openPalette(
    threads !== undefined && mode.threads === undefined ? { ...mode, threads } : mode,
  );
};

export const closePalette = () => chrome().closePalette();

export const openSheet = (sheet: Exclude<Sheet, null>) => chrome().openSheet(sheet);

export const closeSheet = () => chrome().closeSheet();

export function openSplitSettings(account: number) {
  switchAccount(account);
  openSheet("splits");
}
