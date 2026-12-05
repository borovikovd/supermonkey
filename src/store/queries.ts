import { useEffect, useMemo, useState } from "react";
import { toast } from "sonner";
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
  queueCreateLabel,
  queueDiscardDraft,
  queueModify,
  queuePinSplit,
  queueSendDraft,
  queueUndo,
  unwatchListing,
  watchListing,
  type CommandFailed,
} from "../ipc/client";
import type {
  AccountSummary,
  AppState,
  ConversationData,
  DbChanged,
  DraftState,
  ListEntry,
  ListQuery,
  ListRow,
  ListSnapshot,
  ModifyAction,
  PinKind,
  View,
} from "../ipc/types";
import { useChrome, type Where } from "./chrome";
import { viewLabel } from "./views";

export { viewLabel };

export type CachedList = ListSnapshot & {
  key: ListQuery;
  loaded: boolean;
};

export type PendingOpInput =
  | { kind: "modify"; account: number; action: ModifyAction }
  | { kind: "undo"; account: number; entry: number }
  | { kind: "dropDraft"; draft: string }
  | { kind: "sendDraft"; account: number; draft: string; thread: number | null }
  | { kind: "pin"; account: number };

export type PendingOp = PendingOpInput & {
  id: number;
  settledAt: number | null;
  realUndoId: number | null;
  listDone: boolean;
  acctDone: boolean;
  convDone: boolean;
};

export type Removal = { listKey: string; key: string; after: string | null };

export type QueryState = {
  rev: number;
  app: AppState | null;
  accounts: Record<number, AccountSummary>;
  lists: Record<string, CachedList>;
  rows: Record<string, ListRow>;
  conversations: Record<string, ConversationData>;
  drafts: Record<string, DraftState>;
  pending: PendingOp[];
  removals: Record<number, Removal[]>;
};

export const emptyQueries = (): QueryState => ({
  rev: 0,
  app: null,
  accounts: {},
  lists: {},
  rows: {},
  conversations: {},
  drafts: {},
  pending: [],
  removals: {},
});

const EMPTY_LIST_SNAP: ListSnapshot = {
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

export const listQueryKey = (q: ListQuery): string => JSON.stringify(q);
export const convKey = (thread: number, trashMode: boolean): string =>
  `${thread}:${trashMode ? 1 : 0}`;

function hasGmailListing(q: ListQuery): boolean {
  if (q.type === "search") return true;
  const k = q.view.kind;
  return k === "done" || k === "trash" || k === "spam" || k === "allMail" || k === "label";
}

function mergeRow(rows: Record<string, ListRow>, row: ListRow): void {
  const have = rows[row.key];
  if (!have || have.rev <= row.rev) rows[row.key] = row;
}

function heldKeys(s: Pick<QueryState, "lists" | "conversations" | "removals">): Set<string> {
  const held = new Set<string>();
  for (const l of Object.values(s.lists)) for (const e of l.ids) held.add(e.key);
  for (const c of Object.values(s.conversations)) held.add(String(c.thread));
  for (const list of Object.values(s.removals)) for (const r of list) held.add(r.key);
  return held;
}

function dropUnheldRows(
  rows: Record<string, ListRow>,
  s: Pick<QueryState, "lists" | "conversations" | "removals">,
  keys: Iterable<string>,
): Record<string, ListRow> {
  let held: Set<string> | null = null;
  let next: Record<string, ListRow> | null = null;
  for (const k of keys) {
    if (!(k in (next ?? rows))) continue;
    held ??= heldKeys(s);
    if (held.has(k)) continue;
    next ??= { ...rows };
    delete next[k];
  }
  return next ?? rows;
}

function removesFrom(m: ModifyAction, key: ListQuery): boolean {
  if (key.type === "search") return m.kind === "trash" || m.kind === "spam";
  const v = key.view.kind;
  switch (m.kind) {
    case "done":
      return v === "inbox" || v === "snoozed";
    case "returnToInbox":
      return v === "done" || v === "snoozed" || v === "trash" || v === "spam";
    case "snooze":
      return v === "inbox" || v === "done";
    case "trash":
      return v !== "trash";
    case "spam":
      return v !== "spam";
    case "unstar":
      return v === "starred";
    case "removeLabel": {
      const label = viewLabel(key.view);
      return label !== null && m.remove.includes(label);
    }
    case "label":
    case "read":
    case "star":
    case "unread":
      return false;
  }
}

function flag(m: ModifyAction, label: string, current: boolean): boolean {
  if (m.add.includes(label)) return true;
  if (m.remove.includes(label)) return false;
  return current;
}

function patchRow(row: ListRow, m: ModifyAction): ListRow {
  const labels = new Set(row.labels);
  for (const l of m.remove) labels.delete(l);
  for (const l of m.add) labels.add(l);
  let snoozeUntil = row.snoozeUntil;
  if (m.snooze?.kind === "set") snoozeUntil = m.snooze.at;
  else if (
    m.snooze?.kind === "clear" ||
    m.kind === "done" ||
    m.kind === "trash" ||
    m.kind === "spam"
  ) {
    snoozeUntil = null;
  }
  return {
    ...row,
    labels: [...labels],
    unread: flag(m, "UNREAD", row.unread),
    starred: flag(m, "STARRED", row.starred),
    snoozeUntil,
  };
}

export type ListView = { ids: ListEntry[]; rows: Record<string, ListRow> };

export function viewList(s: QueryState, lk: string): ListView {
  const list = s.lists[lk];
  if (!list) return { ids: [], rows: s.rows };
  let ids = list.ids;
  let rows = s.rows;
  let copied = false;
  const own = () => {
    if (!copied) {
      rows = { ...rows };
      copied = true;
    }
  };
  for (const p of s.pending) {
    if (p.listDone) continue;
    if (p.kind === "modify") {
      const m = p.action;
      if (m.account !== list.key.account) continue;
      for (const t of m.threads) {
        const k = String(t);
        const row = rows[k];
        if (row) {
          own();
          rows[k] = patchRow(row, m);
        }
      }
      if (removesFrom(m, list.key)) {
        const drop = new Set(m.threads.map(String));
        ids = ids.filter((e) => !drop.has(e.key));
      }
    } else if (p.kind === "undo") {
      if (p.account !== list.key.account) continue;
      const back = s.removals[p.entry]?.filter((r) => r.listKey === lk) ?? [];
      for (const r of back) {
        if (ids.some((e) => e.key === r.key)) continue;
        const at = r.after === null ? 0 : ids.findIndex((e) => e.key === r.after) + 1;
        const split = rows[r.key]?.split ?? null;
        ids = [...ids.slice(0, at), { key: r.key, split }, ...ids.slice(at)];
      }
    } else if (
      (p.kind === "dropDraft" || p.kind === "sendDraft") &&
      list.key.type === "view" &&
      list.key.view.kind === "drafts"
    ) {
      ids = ids.filter((e) => e.key !== p.draft);
    }
  }
  return { ids, rows };
}

export function viewConversation(s: QueryState, ck: string): ConversationData | null {
  const data = s.conversations[ck];
  if (!data) return null;
  const dropped = new Set<string>();
  for (const p of s.pending) {
    if ((p.kind === "dropDraft" || p.kind === "sendDraft") && !p.convDone) dropped.add(p.draft);
  }
  if (dropped.size === 0 || !data.drafts.some((d) => dropped.has(d.id))) return data;
  return { ...data, drafts: data.drafts.filter((d) => !dropped.has(d.id)) };
}

export function undoTarget(s: QueryState, account: number): number | null {
  const entries = (s.accounts[account]?.undo ?? []).map((e) => e.id);
  const have = new Set(entries);
  for (const p of s.pending) {
    if (p.acctDone) continue;
    if (p.kind === "undo" && p.account === account) {
      const i = entries.indexOf(p.entry);
      if (i >= 0) entries.splice(i, 1);
      continue;
    }
    const addsEntry =
      (p.kind === "modify" && p.action.undoable) || p.kind === "pin" || p.kind === "sendDraft";
    if (addsEntry && p.account === account) {
      const id = p.realUndoId ?? p.id;
      if (!have.has(id)) {
        entries.push(id);
        have.add(id);
      }
    }
  }
  return entries.at(-1) ?? null;
}

export function recordRemovals(s: QueryState, action: ModifyAction): Removal[] {
  if (!action.undoable) return [];
  const drop = new Set(action.threads.map(String));
  const out: Removal[] = [];
  for (const [lk, list] of Object.entries(s.lists)) {
    if (!removesFrom(action, list.key)) continue;
    const { ids } = viewList(s, lk);
    let after: string | null = null;
    for (const e of ids) {
      if (drop.has(e.key)) out.push({ listKey: lk, key: e.key, after });
      else after = e.key;
    }
  }
  return out;
}

export function trimRemovals(s: QueryState): QueryState {
  const live = new Set<number>();
  for (const p of s.pending) {
    live.add(p.id);
    if (p.realUndoId !== null) live.add(p.realUndoId);
  }
  for (const acct of Object.values(s.accounts)) {
    for (const u of acct.undo) live.add(u.id);
  }
  const keys = Object.keys(s.removals);
  if (!keys.some((k) => !live.has(Number(k)))) return s;
  const dropped: string[] = [];
  const removals: Record<number, Removal[]> = {};
  for (const [k, v] of Object.entries(s.removals)) {
    if (live.has(Number(k))) removals[Number(k)] = v;
    else dropped.push(...v.map((r) => r.key));
  }
  const rows = dropUnheldRows(s.rows, { ...s, removals }, dropped);
  return { ...s, removals, rows };
}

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

function addPendingOp(op: PendingOpInput): number {
  const id = nextLocalOp--;
  const full: PendingOp = {
    ...op,
    id,
    settledAt: null,
    realUndoId: null,
    listDone: false,
    acctDone: op.kind === "dropDraft",
    convDone: op.kind !== "dropDraft" && op.kind !== "sendDraft",
  };
  useQueries.setState((s) => {
    const removed = full.kind === "modify" ? recordRemovals(s, full.action) : [];
    const removals = removed.length > 0 ? { ...s.removals, [id]: removed } : s.removals;
    return { pending: [...s.pending, full], removals };
  });
  return id;
}

function dropPendingOp(id: number) {
  useQueries.setState((s) => {
    const pending = s.pending.filter((p) => p.id !== id);
    if (id in s.removals) {
      const { [id]: removed, ...removals } = s.removals;
      const rows = dropUnheldRows(s.rows, { ...s, removals }, removed?.map((r) => r.key) ?? []);
      return { pending, removals, rows };
    }
    return { pending };
  });
}

function finishPending(
  pending: PendingOp[],
  started: number,
  which: "list" | "acct" | "conv",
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
        ? which === "list" || which === "conv"
        : p.kind === "sendDraft"
          ? which === "conv" || p.account === account
          : which !== "conv" && p.account === account;
    if (!match) {
      out.push(p);
      continue;
    }
    const next =
      which === "list"
        ? { ...p, listDone: true }
        : which === "acct"
          ? { ...p, acctDone: true }
          : { ...p, convDone: true };
    if (!next.listDone || !next.acctDone || !next.convDone) out.push(next);
  }
  return out;
}

function settlePendingOp(
  id: number,
  account: number | null,
  realUndoId: number | null,
  refreshConvs = false,
) {
  const at = ++epoch;
  const listsToRefresh: [string, ListQuery][] = [];
  for (const [lk, entry] of watchedLists) {
    if (account === null || entry.query.account === account) listsToRefresh.push([lk, entry.query]);
  }
  const convsToRefresh: [string, number, boolean, boolean][] = [];
  if (refreshConvs) {
    for (const [ck, entry] of watchedConvs) {
      convsToRefresh.push([ck, entry.thread, entry.trashMode, entry.openRefs > 0]);
    }
  }
  const refreshAcct = account !== null && watchedAccounts.has(account);
  const needsList = listsToRefresh.length > 0;
  const needsConv = convsToRefresh.length > 0;
  useQueries.setState((s) => {
    let removals = s.removals;
    if (realUndoId !== null && id in s.removals) {
      const { [id]: list, ...rest } = s.removals;
      removals = list ? { ...rest, [realUndoId]: list } : rest;
    }
    const pending: PendingOp[] = [];
    for (const p of s.pending) {
      if (p.id !== id) {
        if (realUndoId !== null && p.kind === "undo" && p.entry === id) {
          pending.push({ ...p, entry: realUndoId });
        } else {
          pending.push(p);
        }
        continue;
      }
      const listDone = p.listDone || !needsList;
      const acctDone = p.acctDone || !refreshAcct;
      const convDone = p.convDone || !needsConv;
      if (!listDone || !acctDone || !convDone) {
        pending.push({ ...p, settledAt: at, realUndoId, listDone, acctDone, convDone });
      }
    }
    return trimRemovals({ ...s, pending, removals });
  });
  for (const [lk, q] of listsToRefresh) refreshList(lk, q);
  if (refreshAcct && account !== null) refreshAccount(account);
  for (const [ck, thread, trashMode, open] of convsToRefresh) {
    refreshConv(ck, thread, trashMode, open);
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
const watchedConvs = new Map<
  string,
  { thread: number; trashMode: boolean; openRefs: number; prefetchRefs: number }
>();
const watchedDrafts = new Set<string>();
const pendingDraftWrites = new Map<string, Promise<void>>();

function refreshApp() {
  coalesced("app", async () => {
    const app = await getAppState();
    useQueries.setState({ app });
  });
}

function refreshAccount(account: number) {
  coalesced(`acct:${account}`, async () => {
    const started = epoch;
    const summary = await getAccountSummary(account);
    if (!watchedAccounts.has(account)) return;
    useQueries.setState((s) => {
      const accounts = { ...s.accounts };
      if (summary) accounts[account] = summary;
      else delete accounts[account];
      const pending = finishPending(s.pending, started, "acct", account);
      return trimRemovals({ ...s, accounts, pending });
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
      const lists = {
        ...s.lists,
        [lk]: {
          ...snap,
          key: query,
          loaded: true,
          terms:
            prev &&
            snap.terms.length === prev.terms.length &&
            snap.terms.every((t, i) => t === prev.terms[i])
              ? prev.terms
              : snap.terms,
        },
      };
      const rows = { ...s.rows };
      for (const r of snap.rows) mergeRow(rows, r);
      const pending = finishPending(s.pending, started, "list", query.account);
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
      pending: finishPending(s.pending, started, "conv", null),
    }));
  });
}

function refreshDraft(draft: string) {
  coalesced(`draft:${draft}`, async () => {
    const state = await getDraft(draft);
    if (!watchedDrafts.has(draft)) return;
    useQueries.setState((s) => ({
      drafts: { ...s.drafts, [draft]: state },
    }));
  });
}

const dirtyRowKeys = new Set<string>();

function refreshChangedRows(change: DbChanged) {
  const s = useQueries.getState();
  if (change.allThreads) {
    for (const k of Object.keys(s.rows)) if (!Number.isNaN(Number(k))) dirtyRowKeys.add(k);
  } else {
    for (const tid of change.threads) {
      const k = String(tid);
      if (k in s.rows) dirtyRowKeys.add(k);
    }
  }
  if (dirtyRowKeys.size === 0) return;
  coalesced("rows", async () => {
    const keys = [...dirtyRowKeys];
    dirtyRowKeys.clear();
    if (keys.length === 0) return;
    putRows(await fetchRows(false, keys));
  });
}

function handleDbChanged(change: DbChanged) {
  bumpRev(change.rev);
  useQueries.setState((s) => (change.rev > s.rev ? { rev: change.rev } : s));
  if (change.app) refreshApp();
  for (const a of change.accounts) if (watchedAccounts.has(a)) refreshAccount(a);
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
    const touched = new Set(change.drafts);
    for (const d of watchedDrafts) {
      if (change.allDrafts || touched.has(d)) refreshDraft(d);
    }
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
    const pending = finishPending(s.pending, epoch, "acct", account);
    return trimRemovals({ ...s, accounts, pending });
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
  if (hasGmailListing(query)) {
    void watchListing(query).catch((err: unknown) => console.warn("watch listing", err));
  }
  refreshList(lk, query);
}

export function unwatchList(query: ListQuery) {
  const lk = listQueryKey(query);
  const have = watchedLists.get(lk);
  if (!have) return;
  if (--have.refs > 0) return;
  watchedLists.delete(lk);
  if (hasGmailListing(query)) {
    void unwatchListing(query).catch((err: unknown) => console.warn("unwatch listing", err));
  }
  useQueries.setState((s) => {
    const prev = s.lists[lk];
    const { [lk]: _, ...lists } = s.lists;
    const hasMore = [...watchedLists.values()].some((e) => e.query.account === query.account);
    const pending = hasMore ? s.pending : finishPending(s.pending, epoch, "list", query.account);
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
      watchedConvs.size > 0 ? s.pending : finishPending(s.pending, epoch, "conv", null);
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
    useQueries.setState((s) => ({
      drafts: { ...s.drafts, [draft]: state },
    }));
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

export function isDraftWatched(draft: string): boolean {
  return watchedDrafts.has(draft);
}

export function runModify(action: ModifyAction) {
  const id = addPendingOp({ kind: "modify", account: action.account, action });
  void queueModify(action, {
    onOk: (undoId) => settlePendingOp(id, action.account, undoId),
    onErr: (err) => {
      dropPendingOp(id);
      toast.error(err.message);
    },
  });
}

export function runCreateLabel(
  account: number,
  labelId: string,
  name: string,
  apply: ModifyAction | null,
) {
  const id = apply ? addPendingOp({ kind: "modify", account, action: apply }) : null;
  void queueCreateLabel(account, labelId, name, apply, {
    onOk: (undoId) => {
      if (id !== null) settlePendingOp(id, account, undoId);
    },
    onErr: (err) => {
      if (id !== null) dropPendingOp(id);
      toast.error(err.message);
    },
  });
}

export function runPinSplit(account: number, kind: PinKind, value: string, split: number) {
  const id = addPendingOp({ kind: "pin", account });
  void queuePinSplit(account, kind, value, split, {
    onOk: (undoId) => settlePendingOp(id, account, undoId),
    onErr: (err) => {
      dropPendingOp(id);
      toast.error(err.message);
    },
  });
}

export function runUndo(
  account: number,
  entry: number | null,
  opts?: { onOk?: (reopen: boolean) => void; onErr?: (err: CommandFailed) => void },
) {
  const optimisticEntry = entry ?? undoTarget(useQueries.getState(), account);
  const id =
    optimisticEntry !== null
      ? addPendingOp({ kind: "undo", account, entry: optimisticEntry })
      : null;
  void queueUndo(account, entry, {
    onOk: (reopen) => {
      if (id !== null) settlePendingOp(id, account, null);
      opts?.onOk?.(reopen);
    },
    onErr: (err) => {
      if (id !== null) dropPendingOp(id);
      if (opts?.onErr) opts.onErr(err);
      else toast.error(err.message);
    },
  });
}

export function runSendDraft(
  account: number,
  draft: string,
  thread: number | null,
  onErr?: (err: CommandFailed) => void,
) {
  const id = addPendingOp({ kind: "sendDraft", account, draft, thread });
  void queueSendDraft(draft, {
    onOk: (undoId) => settlePendingOp(id, account, undoId, true),
    onErr: (err) => {
      dropPendingOp(id);
      if (onErr) onErr(err);
      else toast.error(err.message);
    },
  });
}

export function runDiscardDraft(draft: string) {
  const id = addPendingOp({ kind: "dropDraft", draft });
  void queueDiscardDraft(draft, {
    onOk: () => settlePendingOp(id, null, null, true),
    onErr: (err) => {
      dropPendingOp(id);
      toast.error(err.message);
    },
  });
}

export function useWatchAccount(account: number) {
  useEffect(() => {
    watchAccount(account);
    return () => unwatchAccount(account);
  }, [account]);
}

export function useWatchList(query: ListQuery | null) {
  const [stable, setStable] = useState(query);
  const k = query ? listQueryKey(query) : null;
  if (k !== (stable ? listQueryKey(stable) : null)) setStable(query);
  useEffect(() => {
    if (!stable) return;
    watchList(stable);
    return () => unwatchList(stable);
  }, [stable]);
}

export function useWatchConversation(thread: number, trashMode: boolean, open: boolean) {
  useEffect(() => {
    watchConversation(thread, trashMode, open);
    return () => unwatchConversation(thread, trashMode, open);
  }, [thread, trashMode, open]);
}

export const useAppState = (): AppState | null => useQueries((s) => s.app);

export const useNeedsSignin = (account: number | null): boolean =>
  useQueries((s) => s.app?.accounts.find((a) => a.id === account)?.needsSignin ?? false);

export const useSummary = (account: number | null): AccountSummary | null =>
  useQueries((s) => (account === null ? null : (s.accounts[account] ?? null)));

export function useConversation(
  thread: number | null,
  trashMode: boolean,
): ConversationData | null {
  const ck = thread === null ? null : convKey(thread, trashMode);
  const data = useQueries((s) => (ck ? (s.conversations[ck] ?? null) : null));
  const pending = useQueries((s) => s.pending);
  return useMemo(() => {
    if (!data) return null;
    const dropped = new Set<string>();
    for (const p of pending) {
      if ((p.kind === "dropDraft" || p.kind === "sendDraft") && !p.convDone) dropped.add(p.draft);
    }
    if (dropped.size === 0 || !data.drafts.some((d) => dropped.has(d.id))) return data;
    return { ...data, drafts: data.drafts.filter((d) => !dropped.has(d.id)) };
  }, [data, pending]);
}

export const useDraft = (draft: string | null): DraftState | null =>
  useQueries((s) => (draft === null ? null : (s.drafts[draft] ?? null)));

export function useCurrent() {
  const account = useChrome((s) => s.account);
  const cur = useChrome((s) => (s.account === null ? null : s.perAccount[s.account]));
  return { account, cur };
}

export function useListView(query: ListQuery | null): ListView & {
  loaded: boolean;
  searching: boolean;
  needsGmail: boolean;
  terms: string[];
  more: boolean;
  oldestHit: string | null;
  listKey?: string;
  query?: ListQuery;
} {
  const lk = query ? listQueryKey(query) : null;
  const list = useQueries((s) => (lk ? s.lists[lk] : undefined));
  const rows = useQueries((s) => s.rows);
  const pending = useQueries((s) => s.pending);
  const removals = useQueries((s) => s.removals);
  return useMemo(() => {
    if (!lk || !list) {
      return {
        ids: [],
        rows: {},
        loaded: false,
        searching: false,
        needsGmail: false,
        terms: [],
        more: false,
        oldestHit: null,
      };
    }
    const view = viewList(
      {
        rev: 0,
        app: null,
        accounts: {},
        lists: { [lk]: list },
        rows,
        conversations: {},
        drafts: {},
        pending,
        removals,
      },
      lk,
    );
    return {
      ...view,
      loaded: list.loaded,
      searching: list.searching,
      needsGmail: list.needsGmail,
      terms: list.terms,
      more: list.more,
      oldestHit: list.oldestHit,
      listKey: lk,
      query: list.key,
    };
  }, [lk, list, rows, pending, removals]);
}

export function currentListQuery(): ListQuery | null {
  const c = useChrome.getState();
  const cur = c.current();
  return c.account === null || !cur ? null : listQuery(c.account, cur.where);
}

export function currentView(): View | null {
  const where = useChrome.getState().current()?.where;
  return where?.kind === "view" ? where.view : null;
}

export function currentListView(): ListView | null {
  const q = currentListQuery();
  return q ? viewList(useQueries.getState(), listQueryKey(q)) : null;
}

export function visibleIds(): string[] {
  return currentListView()?.ids.map((e) => e.key) ?? [];
}

export function currentListLoaded(): boolean {
  const q = currentListQuery();
  return q ? (useQueries.getState().lists[listQueryKey(q)]?.loaded ?? false) : false;
}

export function listShowsTrash(): boolean {
  const q = currentListQuery();
  return q ? (useQueries.getState().lists[listQueryKey(q)]?.looksInTrash ?? false) : false;
}

export function currentRows(): Record<string, ListRow> {
  return currentListView()?.rows ?? useQueries.getState().rows;
}

export function rowOf(key: string): ListRow | undefined {
  return currentRows()[key];
}

export function openConversationData(): ConversationData | null {
  const screen = useChrome.getState().current()?.screen;
  if (screen?.kind !== "conversation") return null;
  return viewConversation(useQueries.getState(), convKey(screen.thread, screen.trashMode));
}

export function splitIdOf(kind: "important" | "other"): number | null {
  const { account } = useChrome.getState();
  if (account === null) return null;
  return (
    useQueries.getState().accounts[account]?.splits.find((s) => s.kind === kind && s.enabled)?.id ??
    null
  );
}
