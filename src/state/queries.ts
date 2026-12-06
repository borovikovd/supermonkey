import { create } from "zustand";

import {
  bumpRev,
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
import type { Where } from "./chrome";
import {
  NEED_ACCT,
  NEED_CONV,
  NEED_LIST,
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
import { viewLabel } from "./views";

export { listQueryKey, undoTarget, viewConversation, viewLabel, viewList, type QueryState };

export const EMPTY_LIST_SNAP: ListSnapshot = {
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

const LISTING_VIEWS = new Set(["done", "trash", "spam", "allMail", "label"]);
const hasGmailListing = (q: ListQuery) => q.type === "search" || LISTING_VIEWS.has(q.view.kind);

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
let epoch = 0;

function initialNeed(op: PendingOpInput): number {
  if (op.kind === "dropDraft") return NEED_LIST | NEED_CONV;
  if (op.kind === "sendDraft") return NEED_LIST | NEED_ACCT | NEED_CONV;
  return NEED_LIST | NEED_ACCT;
}

export function addPendingOp(op: PendingOpInput): number {
  const id = nextLocalOp--;
  const full: PendingOp = { ...op, id, settledAt: null, realUndoId: null, need: initialNeed(op) };
  useQueries.setState((s) => {
    const removed = full.kind === "modify" ? recordRemovals(s, full.action) : [];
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

function clearNeed(
  pending: PendingOp[],
  started: number,
  bit: number,
  account: number | null,
): PendingOp[] {
  const out: PendingOp[] = [];
  for (const p of pending) {
    if (p.settledAt === null || p.settledAt > started) {
      out.push(p);
      continue;
    }
    const match =
      p.kind === "dropDraft"
        ? bit !== NEED_ACCT
        : p.kind === "sendDraft"
          ? bit === NEED_CONV || p.account === account
          : bit !== NEED_CONV && p.account === account;
    if (!match) {
      out.push(p);
      continue;
    }
    const need = p.need & ~bit;
    if (need !== 0) out.push({ ...p, need });
  }
  return out;
}

export function settlePendingOp(
  id: number,
  account: number | null,
  realUndoId: number | null,
  refreshConvs = false,
) {
  const at = ++epoch;
  const lists = [...watchedLists].filter(
    ([, e]) => account === null || e.query.account === account,
  );
  const convs = refreshConvs ? [...watchedConvs] : [];
  const refreshAcct = account !== null && watchedAccounts.has(account);
  const activeMask =
    (lists.length > 0 ? NEED_LIST : 0) |
    (refreshAcct ? NEED_ACCT : 0) |
    (convs.length > 0 ? NEED_CONV : 0);
  useQueries.setState((s) => {
    let removals = s.removals;
    if (realUndoId !== null && id in s.removals) {
      const { [id]: list, ...rest } = s.removals;
      removals = list ? { ...rest, [realUndoId]: list } : rest;
    }
    const pending: PendingOp[] = [];
    for (const p of s.pending) {
      if (p.id !== id) {
        pending.push(
          realUndoId !== null && p.kind === "undo" && p.entry === id
            ? { ...p, entry: realUndoId }
            : p,
        );
        continue;
      }
      const need = p.need & activeMask;
      if (need !== 0) pending.push({ ...p, settledAt: at, realUndoId, need });
    }
    return trimRemovals({ ...s, pending, removals });
  });
  for (const [lk, entry] of lists) refreshList(lk, entry.query);
  if (refreshAcct && account !== null) refreshAccount(account);
  for (const [ck, entry] of convs) {
    refreshConv(ck, entry.thread, entry.trashMode, entry.openRefs > 0);
  }
}

const inFlight = new Map<string, (() => Promise<void>) | null>();

function coalesced(token: string, run: () => Promise<void>) {
  if (inFlight.has(token)) {
    inFlight.set(token, run);
    return;
  }
  inFlight.set(token, null);
  void run()
    .catch((err: unknown) => console.warn(`refresh ${token}`, err))
    .finally(() => {
      const next = inFlight.get(token);
      inFlight.delete(token);
      if (next) coalesced(token, next);
    });
}

const watchedAccounts = new Map<number, number>();
const watchedLists = new Map<string, { query: ListQuery; refs: number }>();
const remoteListings = new Set<string>();
const watchedConvs = new Map<
  string,
  { thread: number; trashMode: boolean; openRefs: number; prefetchRefs: number }
>();
const watchedDrafts = new Set<string>();
const pendingDraftWrites = new Map<string, Promise<void>>();
const dirtyRowKeys = new Set<string>();
const dirtyDraftRowKeys = new Set<string>();

const refreshApp = () =>
  coalesced("app", async () => {
    useQueries.setState({ app: await getAppState() });
  });

function refreshAccount(account: number) {
  coalesced(`acct:${account}`, async () => {
    const started = epoch;
    const summary = await getAccountSummary(account);
    if (!watchedAccounts.has(account)) return;
    useQueries.setState((s) => {
      const accounts = { ...s.accounts };
      if (summary) accounts[account] = summary;
      else delete accounts[account];
      return trimRemovals({
        ...s,
        accounts,
        pending: clearNeed(s.pending, started, NEED_ACCT, account),
      });
    });
  });
}

function refreshList(lk: string, query: ListQuery) {
  coalesced(`list:${lk}`, async () => {
    const started = epoch;
    const snap = await getList(query);
    if (!watchedLists.has(lk)) return;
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
      const pending = clearNeed(s.pending, started, NEED_LIST, query.account);
      const nextRows = dropUnheldRows(
        rows,
        { lists, conversations: s.conversations, removals: s.removals },
        left,
      );
      return trimRemovals({ ...s, lists, rows: nextRows, pending });
    });
  });
}

function refreshConv(ck: string, thread: number, trashMode: boolean, open: boolean) {
  coalesced(`conv:${ck}`, async () => {
    const started = epoch;
    const data = await getConversation(thread, trashMode, open);
    const cur = watchedConvs.get(ck);
    if (!cur) {
      void closeConversation(thread, open).catch(() => {});
      return;
    }
    if (open && cur.openRefs === 0) void closeConversation(thread, true).catch(() => {});
    if (!open && cur.prefetchRefs === 0) void closeConversation(thread, false).catch(() => {});
    useQueries.setState((s) => ({
      conversations: { ...s.conversations, [ck]: data },
      pending: clearNeed(s.pending, started, NEED_CONV, null),
    }));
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
  bumpRev(change.rev);
  useQueries.setState((s) => (change.rev > s.rev ? { rev: change.rev } : s));
  const resyncAll = change.rev === 0 && change.app;
  if (change.app) refreshApp();
  for (const a of resyncAll ? watchedAccounts.keys() : change.accounts) {
    if (watchedAccounts.has(a)) refreshAccount(a);
  }
  if (resyncAll || change.lists.length > 0) {
    const listAccts = resyncAll ? null : new Set(change.lists);
    for (const [lk, entry] of watchedLists) {
      if (!listAccts || listAccts.has(entry.query.account)) refreshList(lk, entry.query);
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

export async function startSession() {
  onEvent("db-changed", handleDbChanged);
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
    return trimRemovals({
      ...s,
      accounts,
      pending: clearNeed(s.pending, epoch, NEED_ACCT, account),
    });
  });
}

function syncListing(lk: string, query: ListQuery) {
  if (!hasGmailListing(query)) return;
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
    const hasMore = [...watchedLists.values()].some((e) => e.query.account === query.account);
    const pending = hasMore ? s.pending : clearNeed(s.pending, epoch, NEED_LIST, query.account);
    const rows = dropUnheldRows(
      s.rows,
      { lists, conversations: s.conversations, removals: s.removals },
      prev?.ids.map((e) => e.key) ?? [],
    );
    return trimRemovals({ ...s, lists, rows, pending });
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
    const pending =
      watchedConvs.size > 0 ? s.pending : clearNeed(s.pending, epoch, NEED_CONV, null);
    const rows = dropUnheldRows(s.rows, { lists: s.lists, conversations, removals: s.removals }, [
      String(thread),
    ]);
    return { conversations, rows, pending };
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
