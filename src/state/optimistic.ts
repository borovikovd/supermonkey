import type {
  AccountSummary,
  AppState,
  ConversationData,
  DraftState,
  ListEntry,
  ListQuery,
  ListRow,
  ListSnapshot,
  ModifyAction,
} from "../api/types";
import { viewLabel } from "./views";

export const NEED_LIST = 1;
export const NEED_ACCT = 2;
export const NEED_CONV = 4;

export type CachedList = ListSnapshot & { key: ListQuery; loaded: boolean };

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
  need: number;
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

export type ListView = { ids: ListEntry[]; rows: Record<string, ListRow> };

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

export const listQueryKey = (q: ListQuery): string => JSON.stringify(q);

export function mergeRow(rows: Record<string, ListRow>, row: ListRow): void {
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

export function dropUnheldRows(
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

function patchRow(row: ListRow, m: ModifyAction): ListRow {
  const labels = new Set(row.labels);
  for (const l of m.remove) labels.delete(l);
  for (const l of m.add) labels.add(l);
  const flag = (l: string, cur: boolean) =>
    m.add.includes(l) ? true : m.remove.includes(l) ? false : cur;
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
    unread: flag("UNREAD", row.unread),
    starred: flag("STARRED", row.starred),
    snoozeUntil,
  };
}

export function applyListOverlay(
  lk: string,
  list: CachedList,
  baseRows: Record<string, ListRow>,
  pending: PendingOp[],
  removals: Record<number, Removal[]>,
): ListView {
  let ids = list.ids;
  let rows: Record<string, ListRow> | null = null;
  for (const p of pending) {
    if ((p.need & NEED_LIST) === 0) continue;
    if (p.kind === "modify") {
      const m = p.action;
      if (m.account !== list.key.account) continue;
      for (const t of m.threads) {
        const k = String(t);
        const row = (rows ?? baseRows)[k];
        if (row) {
          rows ??= { ...baseRows };
          rows[k] = patchRow(row, m);
        }
      }
      if (removesFrom(m, list.key)) {
        const drop = new Set(m.threads.map(String));
        ids = ids.filter((e) => !drop.has(e.key));
      }
    } else if (p.kind === "undo") {
      if (p.account !== list.key.account) continue;
      for (const r of removals[p.entry]?.filter((x) => x.listKey === lk) ?? []) {
        if (ids.some((e) => e.key === r.key)) continue;
        const at = r.after === null ? 0 : ids.findIndex((e) => e.key === r.after) + 1;
        ids = [
          ...ids.slice(0, at),
          { key: r.key, split: (rows ?? baseRows)[r.key]?.split ?? null },
          ...ids.slice(at),
        ];
      }
    } else if (
      (p.kind === "dropDraft" || p.kind === "sendDraft") &&
      list.key.type === "view" &&
      list.key.view.kind === "drafts"
    ) {
      ids = ids.filter((e) => e.key !== p.draft);
    }
  }
  return { ids, rows: rows ?? baseRows };
}

export function viewList(s: QueryState, lk: string): ListView {
  const list = s.lists[lk];
  return list
    ? applyListOverlay(lk, list, s.rows, s.pending, s.removals)
    : { ids: [], rows: s.rows };
}

export function applyConvOverlay(
  data: ConversationData | null,
  pending: PendingOp[],
): ConversationData | null {
  if (!data) return null;
  const dropped = new Set<string>();
  for (const p of pending) {
    if ((p.kind === "dropDraft" || p.kind === "sendDraft") && (p.need & NEED_CONV) !== 0) {
      dropped.add(p.draft);
    }
  }
  if (dropped.size === 0 || !data.drafts.some((d) => dropped.has(d.id))) return data;
  return { ...data, drafts: data.drafts.filter((d) => !dropped.has(d.id)) };
}

export function viewConversation(s: QueryState, ck: string): ConversationData | null {
  return applyConvOverlay(s.conversations[ck] ?? null, s.pending);
}

export function undoTarget(s: QueryState, account: number): number | null {
  const entries = (s.accounts[account]?.undo ?? []).map((e) => e.id);
  const have = new Set(entries);
  for (const p of s.pending) {
    if ((p.need & NEED_ACCT) === 0 || p.kind === "dropDraft" || p.account !== account) continue;
    if (p.kind === "undo") {
      const i = entries.indexOf(p.entry);
      if (i >= 0) entries.splice(i, 1);
      continue;
    }
    if ((p.kind === "modify" && p.action.undoable) || p.kind === "pin" || p.kind === "sendDraft") {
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
    let after: string | null = null;
    for (const e of viewList(s, lk).ids) {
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
  for (const acct of Object.values(s.accounts)) for (const u of acct.undo) live.add(u.id);
  if (!Object.keys(s.removals).some((k) => !live.has(Number(k)))) return s;
  const dropped: string[] = [];
  const removals: Record<number, Removal[]> = {};
  for (const [k, v] of Object.entries(s.removals)) {
    if (live.has(Number(k))) removals[Number(k)] = v;
    else dropped.push(...v.map((r) => r.key));
  }
  return { ...s, removals, rows: dropUnheldRows(s.rows, { ...s, removals }, dropped) };
}
