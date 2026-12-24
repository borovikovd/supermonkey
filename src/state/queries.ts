import { create } from "zustand";

import {
  bumpEventSeq,
  closeConversation,
  connect,
  fetchRows,
  getAccountSummary,
  getAppState,
  getConversation,
  getDraft,
  getList,
  moreResults,
  onEvent,
  openDraft,
  unwatchListing,
  watchListing,
} from "../api/client";
import type { DbChanged, ListQuery, ListRow, ListSnapshot } from "../api/types";
import { clearBodyCache } from "./bodies";
import type { Where } from "./chrome";
import {
  dropUnheldRows,
  emptyQueries,
  listQueryKey,
  mergeRow,
  recordRemovals,
  trimRemovals,
  undoTarget,
  viewConversation,
  viewList,
  type PendingOp,
  type PendingOpInput,
  type QueryState,
} from "./optimistic";

export { listQueryKey, undoTarget, viewConversation, viewList, type QueryState };

export const EMPTY_LIST_SNAP: ListSnapshot = {
  rev: 0,
  ids: [],
  rows: [],
  searching: false,
  needsGmail: false,
  looksInTrash: false,
  terms: [],
  more: false,
  oldestHit: null,
};

export const listQuery = (account: number, where: Where): ListQuery =>
  where.kind === "search"
    ? { type: "search", account, query: where.query }
    : { type: "view", account, view: where.view };

export const convKey = (thread: number, trashMode: boolean): string =>
  `${thread}:${trashMode ? 1 : 0}`;

export const useQueries = create<QueryState>(emptyQueries);

export function putRows(incoming: ListRow[]) {
  if (incoming.length === 0) return;
  useQueries.setState((s) => {
    const rows = { ...s.rows };
    for (const r of incoming) mergeRow(rows, r);
    return { rows };
  });
}

let nextLocalOp = -1;

type RefreshTask = (markApplied: () => void) => Promise<void>;
const inFlight = new Map<string, RefreshTask | null>();
const pendingRefreshes = new Set<string>();

function coalesced(token: string, run: RefreshTask) {
  pendingRefreshes.add(token);
  if (inFlight.has(token)) {
    inFlight.set(token, run);
    return;
  }
  inFlight.set(token, null);
  const markApplied = () => {
    if (inFlight.get(token) === null) pendingRefreshes.delete(token);
  };
  void run(markApplied)
    .catch((err: unknown) => console.warn(`refresh ${token}`, err))
    .finally(() => {
      const next = inFlight.get(token);
      inFlight.delete(token);
      if (next) coalesced(token, next);
      else pendingRefreshes.delete(token);
    });
}

const watchedAccounts = new Map<number, number>();
const watchedLists = new Map<string, { query: ListQuery; refs: number }>();
const remoteListings = new Set<string>();

export const isAccountRefreshing = (account: number): boolean =>
  pendingRefreshes.has(`acct:${account}`);
export const isListRefreshing = (lk: string): boolean => pendingRefreshes.has(`list:${lk}`);
const watchedConvs = new Map<
  string,
  { thread: number; trashMode: boolean; openRefs: number; prefetchRefs: number }
>();
const watchedDrafts = new Set<string>();
// Tracks in-flight save/close IPC writes per draft so openDraft waits for them
// before reading SQLite and never hydrates stale pre-write state.
const pendingDraftWrites = new Map<string, Promise<void>>();
const dirtyRowKeys = new Set<string>();
const dirtyDraftRowKeys = new Set<string>();

// An optimistic op stays overlaid until every watched snapshot it can affect
// has caught up to its committed SQLite rev. committedRev === 0 is the
// backend's sentinel for a no-op write (nothing changed, evict immediately).
function isOpSettled(op: PendingOp, s: QueryState): boolean {
  const rev = op.committedRev;
  if (rev === null) return false;
  if (rev === 0) return true;
  const account = op.kind === "thread" ? op.cmd.args.account : op.account;
  if (op.kind !== "dropDraft" && account !== null && watchedAccounts.has(account)) {
    const acct = s.accounts[account];
    if (!acct || acct.rev < rev) return false;
  }
  for (const [lk, entry] of watchedLists) {
    if (account !== null && entry.query.account !== account) continue;
    const list = s.lists[lk];
    if (!list?.loaded || list.rev < rev) return false;
  }
  if ((op.kind === "dropDraft" || op.kind === "sendDraft") && op.thread !== null) {
    for (const [ck, entry] of watchedConvs) {
      if (entry.thread !== op.thread) continue;
      const conv = s.conversations[ck];
      if (!conv || conv.rev < rev) return false;
    }
  }
  return true;
}

function pruneSettled(s: QueryState): QueryState {
  const pending = s.pending.filter((p) => !isOpSettled(p, s));
  return trimRemovals(pending.length === s.pending.length ? s : { ...s, pending });
}

export function addPendingOp(op: PendingOpInput): number {
  const id = nextLocalOp--;
  const full: PendingOp = { ...op, id, committedRev: null, realUndoId: null };
  useQueries.setState((s) => {
    const removed = full.kind === "thread" ? recordRemovals(s, full.cmd) : [];
    const removals = removed.length > 0 ? { ...s.removals, [id]: removed } : s.removals;
    return { pending: [...s.pending, full], removals };
  });
  return id;
}

export function dropPendingOp(id: number) {
  useQueries.setState((s) => {
    const pending = s.pending.filter((p) => p.id !== id);
    if (!(id in s.removals)) return { pending };
    const { [id]: removed, ...removals } = s.removals;
    const rows = dropUnheldRows(s.rows, { ...s, removals }, removed?.map((r) => r.key) ?? []);
    return { pending, removals, rows };
  });
}

export function settlePendingOp(id: number, committedRev: number, realUndoId: number | null) {
  useQueries.setState((s) => {
    let removals = s.removals;
    if (realUndoId !== null && id in s.removals) {
      const { [id]: list, ...rest } = s.removals;
      removals = list ? { ...rest, [realUndoId]: list } : rest;
    }
    const pending = s.pending.map((p) => {
      if (p.id === id) return { ...p, committedRev, realUndoId };
      if (realUndoId !== null && p.kind === "undo" && p.entry === id) {
        return { ...p, entry: realUndoId };
      }
      return p;
    });
    return pruneSettled({ ...s, pending, removals });
  });
}

const refreshApp = () =>
  coalesced("app", async () => {
    const next = await getAppState();
    const prev = useQueries.getState().app;
    if (prev) {
      const nextIds = new Set(next.accounts.map((a) => a.id));
      if (prev.accounts.some((a) => !nextIds.has(a.id))) clearBodyCache();
    }
    useQueries.setState({ app: next });
  });

function refreshAccount(account: number) {
  coalesced(`acct:${account}`, async (markApplied) => {
    const summary = await getAccountSummary(account);
    if (!watchedAccounts.has(account)) return;
    markApplied();
    useQueries.setState((s) => {
      const accounts = { ...s.accounts };
      if (summary) accounts[account] = summary;
      else delete accounts[account];
      return pruneSettled({ ...s, accounts });
    });
  });
}

function refreshList(lk: string, query: ListQuery) {
  coalesced(`list:${lk}`, async (markApplied) => {
    const snap = await getList(query);
    if (!watchedLists.has(lk)) return;
    markApplied();
    useQueries.setState((s) => {
      const prev = s.lists[lk];
      const left = prev ? prev.ids.map((e) => e.key) : [];
      const sameTerms =
        prev &&
        snap.terms.length === prev.terms.length &&
        snap.terms.every((t, i) => t === prev.terms[i]);
      const lists = {
        ...s.lists,
        [lk]: { ...snap, key: query, loaded: true, terms: sameTerms ? prev.terms : snap.terms },
      };
      const rows = { ...s.rows };
      for (const r of snap.rows) mergeRow(rows, r);
      const next = pruneSettled({ ...s, lists, rows });
      const nextRows = dropUnheldRows(
        next.rows,
        { lists: next.lists, conversations: next.conversations, removals: next.removals },
        left,
      );
      return { ...next, rows: nextRows };
    });
  });
}

function refreshConv(ck: string, thread: number, trashMode: boolean, open: boolean) {
  coalesced(`conv:${ck}`, async () => {
    const data = await getConversation(thread, trashMode, open);
    const cur = watchedConvs.get(ck);
    if (!cur) {
      void closeConversation(thread, open).catch(() => {});
      return;
    }
    if (open && cur.openRefs === 0) void closeConversation(thread, true).catch(() => {});
    if (!open && cur.prefetchRefs === 0) void closeConversation(thread, false).catch(() => {});
    useQueries.setState((s) =>
      pruneSettled({ ...s, conversations: { ...s.conversations, [ck]: data } }),
    );
  });
}

const refreshDraft = (draft: string) =>
  coalesced(`draft:${draft}`, async () => {
    const state = await getDraft(draft);
    if (!watchedDrafts.has(draft)) return;
    useQueries.setState((s) => ({ drafts: { ...s.drafts, [draft]: state } }));
  });

function refreshChangedRows(change: DbChanged) {
  const rows = useQueries.getState().rows;
  if (change.allThreads) {
    for (const k of Object.keys(rows)) if (!Number.isNaN(Number(k))) dirtyRowKeys.add(k);
  } else {
    for (const tid of change.threads) {
      const k = String(tid);
      if (k in rows) dirtyRowKeys.add(k);
    }
  }
  if (dirtyRowKeys.size === 0) return;
  coalesced("rows", async () => {
    const keys = [...dirtyRowKeys];
    dirtyRowKeys.clear();
    if (keys.length > 0) putRows(await fetchRows(false, keys));
  });
}

function refreshChangedDraftRows(change: DbChanged) {
  const rows = useQueries.getState().rows;
  if (change.allDrafts) {
    for (const [k, r] of Object.entries(rows)) if (r.draft !== null) dirtyDraftRowKeys.add(k);
  } else {
    for (const d of change.drafts) if (d in rows) dirtyDraftRowKeys.add(d);
  }
  if (dirtyDraftRowKeys.size === 0) return;
  coalesced("draftRows", async () => {
    const keys = [...dirtyDraftRowKeys];
    dirtyDraftRowKeys.clear();
    if (keys.length > 0) putRows(await fetchRows(true, keys));
  });
}

function handleDbChanged(change: DbChanged) {
  bumpEventSeq(change.seq);
  useQueries.setState((s) => (change.seq > s.eventSeq ? { eventSeq: change.seq } : s));
  if (change.app) refreshApp();
  for (const a of change.accounts) {
    if (watchedAccounts.has(a)) refreshAccount(a);
  }
  if (change.lists.length > 0) {
    const listAccts = new Set(change.lists);
    for (const [lk, entry] of watchedLists) {
      if (listAccts.has(entry.query.account)) refreshList(lk, entry.query);
    }
  }
  if (change.allThreads || change.threads.length > 0) {
    refreshChangedRows(change);
    const touched = new Set(change.threads);
    for (const [ck, entry] of watchedConvs) {
      if (change.allThreads || touched.has(entry.thread)) {
        refreshConv(ck, entry.thread, entry.trashMode, entry.openRefs > 0);
      }
    }
  }
  if (change.allDrafts || change.drafts.length > 0) {
    refreshChangedDraftRows(change);
    const touched = new Set(change.drafts);
    for (const d of watchedDrafts) if (change.allDrafts || touched.has(d)) refreshDraft(d);
  }
}

function handleResyncAll() {
  refreshApp();
  for (const a of watchedAccounts.keys()) refreshAccount(a);
  for (const [lk, entry] of watchedLists) refreshList(lk, entry.query);
  const all: DbChanged = {
    seq: 0,
    app: true,
    accounts: [],
    lists: [],
    threads: [],
    drafts: [],
    allThreads: true,
    allDrafts: true,
  };
  refreshChangedRows(all);
  for (const [ck, entry] of watchedConvs) {
    refreshConv(ck, entry.thread, entry.trashMode, entry.openRefs > 0);
  }
  refreshChangedDraftRows(all);
  for (const d of watchedDrafts) refreshDraft(d);
}

export async function startSession() {
  onEvent("db-changed", handleDbChanged);
  onEvent("resync-all", handleResyncAll);
  await connect();
  refreshApp();
}

export function watchAccount(account: number) {
  const refs = (watchedAccounts.get(account) ?? 0) + 1;
  watchedAccounts.set(account, refs);
  if (refs === 1) refreshAccount(account);
}

export function unwatchAccount(account: number) {
  const refs = (watchedAccounts.get(account) ?? 0) - 1;
  if (refs > 0) {
    watchedAccounts.set(account, refs);
    return;
  }
  watchedAccounts.delete(account);
  useQueries.setState((s) => {
    const { [account]: _, ...accounts } = s.accounts;
    return pruneSettled({ ...s, accounts });
  });
}

function syncListing(lk: string, query: ListQuery) {
  coalesced(`listing:${lk}`, async () => {
    const want = watchedLists.has(lk);
    const have = remoteListings.has(lk);
    if (want === have) return;
    if (want) {
      await watchListing(query);
      remoteListings.add(lk);
    } else {
      await unwatchListing(query);
      remoteListings.delete(lk);
    }
  });
}

export function watchList(query: ListQuery) {
  const lk = listQueryKey(query);
  const have = watchedLists.get(lk);
  if (have) {
    have.refs++;
    return;
  }
  watchedLists.set(lk, { query, refs: 1 });
  useQueries.setState((s) => ({
    lists: { ...s.lists, [lk]: { ...EMPTY_LIST_SNAP, key: query, loaded: false } },
  }));
  syncListing(lk, query);
  refreshList(lk, query);
}

export function unwatchList(query: ListQuery) {
  const lk = listQueryKey(query);
  const have = watchedLists.get(lk);
  if (!have || --have.refs > 0) return;
  watchedLists.delete(lk);
  syncListing(lk, query);
  useQueries.setState((s) => {
    const prev = s.lists[lk];
    const { [lk]: _, ...lists } = s.lists;
    const next = pruneSettled({ ...s, lists });
    const rows = dropUnheldRows(
      next.rows,
      { lists: next.lists, conversations: next.conversations, removals: next.removals },
      prev?.ids.map((e) => e.key) ?? [],
    );
    return { ...next, rows };
  });
}

export function requestMoreResults(query: ListQuery) {
  void moreResults(query).catch((err: unknown) => console.warn("more results", err));
}

export function watchConversation(thread: number, trashMode: boolean, open: boolean) {
  const ck = convKey(thread, trashMode);
  const have = watchedConvs.get(ck);
  if (have) {
    const wasOpen = have.openRefs > 0;
    if (open) have.openRefs++;
    else have.prefetchRefs++;
    if (open && !wasOpen) refreshConv(ck, thread, trashMode, true);
    return;
  }
  watchedConvs.set(ck, {
    thread,
    trashMode,
    openRefs: open ? 1 : 0,
    prefetchRefs: open ? 0 : 1,
  });
  refreshConv(ck, thread, trashMode, open);
}

export function unwatchConversation(thread: number, trashMode: boolean, open: boolean) {
  const ck = convKey(thread, trashMode);
  const have = watchedConvs.get(ck);
  if (!have) return;
  if (open) {
    if (--have.openRefs <= 0) {
      have.openRefs = 0;
      void closeConversation(thread, true).catch(() => {});
    }
  } else if (--have.prefetchRefs <= 0) {
    have.prefetchRefs = 0;
    void closeConversation(thread, false).catch(() => {});
  }
  if (have.openRefs > 0 || have.prefetchRefs > 0) return;
  watchedConvs.delete(ck);
  useQueries.setState((s) => {
    const { [ck]: _, ...conversations } = s.conversations;
    const next = pruneSettled({ ...s, conversations });
    const rows = dropUnheldRows(
      next.rows,
      { lists: next.lists, conversations: next.conversations, removals: next.removals },
      [String(thread)],
    );
    return { ...next, rows };
  });
}

export function trackDraftWrite(draft: string, done: Promise<void>) {
  pendingDraftWrites.set(draft, done);
  void done.finally(() => {
    if (pendingDraftWrites.get(draft) === done) pendingDraftWrites.delete(draft);
  });
}

async function awaitDraftWrites(draft: string): Promise<void> {
  const wait = pendingDraftWrites.get(draft);
  if (!wait) return;
  await wait;
  await awaitDraftWrites(draft);
}

export function watchDraft(draft: string, reset = false) {
  watchedDrafts.add(draft);
  if (reset) {
    useQueries.setState((s) => {
      if (!(draft in s.drafts)) return s;
      const { [draft]: _, ...drafts } = s.drafts;
      return { drafts };
    });
  }
  coalesced(`draft:${draft}`, async () => {
    await awaitDraftWrites(draft);
    if (!watchedDrafts.has(draft)) return;
    const state = await openDraft(draft);
    if (!watchedDrafts.has(draft)) return;
    useQueries.setState((s) => ({ drafts: { ...s.drafts, [draft]: state } }));
  });
}

export function forgetDraft(draft: string) {
  watchedDrafts.delete(draft);
  useQueries.setState((s) => {
    if (!(draft in s.drafts)) return s;
    const { [draft]: _, ...drafts } = s.drafts;
    return { drafts };
  });
}

export const isDraftWatched = (draft: string): boolean => watchedDrafts.has(draft);
