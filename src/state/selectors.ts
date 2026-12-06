import type { ConversationData, ListQuery, ListRow, View } from "../api/types";
import { useChrome } from "./chrome";
import { listQueryKey, viewConversation, viewList, type ListView } from "./optimistic";
import { convKey, listQuery, useQueries } from "./queries";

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

export const visibleIds = (): string[] => currentListView()?.ids.map((e) => e.key) ?? [];

export function currentListLoaded(): boolean {
  const q = currentListQuery();
  return q ? (useQueries.getState().lists[listQueryKey(q)]?.loaded ?? false) : false;
}

export function listShowsTrash(): boolean {
  const q = currentListQuery();
  return q ? (useQueries.getState().lists[listQueryKey(q)]?.looksInTrash ?? false) : false;
}

export const currentRows = (): Record<string, ListRow> =>
  currentListView()?.rows ?? useQueries.getState().rows;

export const rowOf = (key: string): ListRow | undefined => currentRows()[key];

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
