import { useEffect, useMemo } from "react";

import type {
  AccountInfo,
  AccountSummary,
  AppState,
  ConversationData,
  DraftState,
  ListQuery,
} from "../api/types";
import { useChrome } from "./chrome";
import { applyConvOverlay, applyListOverlay, listQueryKey, type ListView } from "./optimistic";
import {
  EMPTY_LIST_SNAP,
  convKey,
  listQuery,
  unwatchAccount,
  unwatchConversation,
  unwatchList,
  useQueries,
  watchAccount,
  watchConversation,
  watchList,
} from "./queries";

export function useWatchAccount(account: number) {
  useEffect(() => {
    watchAccount(account);
    return () => unwatchAccount(account);
  }, [account]);
}

export function useWatchList(query: ListQuery | null) {
  const account = query?.account ?? null;
  const search = query?.type === "search" ? query.query : null;
  const viewKind = query?.type === "view" ? query.view.kind : null;
  const label = query?.type === "view" && query.view.kind === "label" ? query.view.label : null;
  useEffect(() => {
    if (account === null) return;
    let q: ListQuery;
    if (search !== null) {
      q = { type: "search", account, query: search };
    } else if (viewKind === "label" && label !== null) {
      q = { type: "view", account, view: { kind: "label", label } };
    } else if (viewKind !== null && viewKind !== "label") {
      q = { type: "view", account, view: { kind: viewKind } };
    } else {
      return;
    }
    watchList(q);
    return () => unwatchList(q);
  }, [account, search, viewKind, label]);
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
export const useSyncStatus = (account: number | null): AccountInfo["syncStatus"] | null =>
  useQueries((s) => s.app?.accounts.find((a) => a.id === account)?.syncStatus ?? null);
export const useQueuedOps = (account: number | null): number =>
  useQueries((s) => (account === null ? 0 : (s.accounts[account]?.queuedOps ?? 0)));
export const useSummary = (account: number | null): AccountSummary | null =>
  useQueries((s) => (account === null ? null : (s.accounts[account] ?? null)));
export const useDraft = (draft: string | null): DraftState | null =>
  useQueries((s) => (draft === null ? null : (s.drafts[draft] ?? null)));

export function useConversation(
  thread: number | null,
  trashMode: boolean,
): ConversationData | null {
  const ck = thread === null ? null : convKey(thread, trashMode);
  const data = useQueries((s) => (ck ? (s.conversations[ck] ?? null) : null));
  const pending = useQueries((s) => s.pending);
  return useMemo(() => applyConvOverlay(data, pending), [data, pending]);
}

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
      return { ...EMPTY_LIST_SNAP, ids: [], rows: {}, loaded: false };
    }
    return {
      ...applyListOverlay(lk, list, rows, pending, removals),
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

export function useCurrentList() {
  const { account, cur } = useCurrent();
  return useListView(account !== null && cur ? listQuery(account, cur.where) : null);
}

export function useSplitCounts() {
  const { account } = useCurrent();
  const summary = useSummary(account);
  const list = useCurrentList();
  const forced = useChrome((s) => s.forcedSplit);
  return useMemo(() => {
    const counts = new Map<number, number>();
    for (const e of list.ids)
      if (e.split !== null) counts.set(e.split, (counts.get(e.split) ?? 0) + 1);
    return (summary?.splits ?? [])
      .filter((s) => s.enabled || s.kind === "other")
      .map((s) => ({
        id: s.id,
        name: s.name,
        hideWhenEmpty: s.hideWhenEmpty,
        count: counts.get(s.id) ?? 0,
      }))
      .filter((s) => s.count > 0 || !s.hideWhenEmpty || s.id === forced);
  }, [list.ids, summary, forced]);
}
