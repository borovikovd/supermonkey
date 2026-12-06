import type {
  AccountSummary,
  AppState,
  ConversationData,
  DraftState,
  ListEntry,
  ListQuery,
  ListRow,
  ListSnapshot,
  View,
} from "../api/types";

export type ThreadOp =
  | { action: "markDone" }
  | { action: "returnToInbox" }
  | { action: "trash" }
  | { action: "spam" }
  | { action: "snooze"; until: number }
  | { action: "markRead" }
  | { action: "markReadOnOpen" }
  | { action: "markUnread" }
  | { action: "star" }
  | { action: "unstar" }
  | { action: "addLabel"; label: string }
  | { action: "removeLabel"; label: string }
  | { action: "removeFromView"; view: View };

export const isUndoableOp = (op: ThreadOp): boolean => op.action !== "markReadOnOpen";

export type CachedList = ListSnapshot & { key: ListQuery; loaded: boolean };

export type PendingOpInput =
  | { kind: "thread"; account: number; threads: number[]; op: ThreadOp }
  | { kind: "undo"; account: number; entry: number }
  | { kind: "dropDraft"; account: number | null; draft: string; thread: number | null }
  | { kind: "sendDraft"; account: number; draft: string; thread: number | null }
  | { kind: "pin"; account: number };

export type PendingOp = PendingOpInput & {
  id: number;
  committedRev: number | null;
  realUndoId: number | null;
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

const settledAt = (p: PendingOp, rev: number): boolean =>
  p.committedRev !== null && rev >= p.committedRev;

function removesFrom(op: ThreadOp, key: ListQuery): boolean {
  if (key.type === "search") return op.action === "trash" || op.action === "spam";
  const view = key.view;
  switch (op.action) {
    case "markDone":
      return view.kind === "inbox" || view.kind === "snoozed";
    case "returnToInbox":
      return (
        view.kind === "done" ||
        view.kind === "snoozed" ||
        view.kind === "trash" ||
        view.kind === "spam"
      );
    case "snooze":
      return view.kind === "inbox" || view.kind === "done";
    case "trash":
      return view.kind !== "trash";
    case "spam":
      return view.kind !== "spam";
    case "unstar":
      return view.kind === "starred";
    case "removeLabel":
      return view.kind === "label" && view.label === op.label;
    case "removeFromView":
      return op.view.kind === "label"
        ? view.kind === "label" && view.label === op.view.label
        : view.kind === op.view.kind;
    case "addLabel":
    case "markRead":
    case "markReadOnOpen":
    case "markUnread":
    case "star":
      return false;
  }
}

function patchRow(row: ListRow, op: ThreadOp): ListRow {
  switch (op.action) {
    case "markDone":
      return { ...row, unread: false, snoozeUntil: null };
    case "returnToInbox":
    case "trash":
    case "spam":
      return { ...row, snoozeUntil: null };
    case "snooze":
      return { ...row, snoozeUntil: op.until };
    case "markRead":
    case "markReadOnOpen":
      return { ...row, unread: false };
    case "markUnread":
      return { ...row, unread: true };
    case "star":
      return { ...row, starred: true };
    case "unstar":
      return { ...row, starred: false };
    case "addLabel":
      return row.labels.includes(op.label) ? row : { ...row, labels: [...row.labels, op.label] };
    case "removeLabel":
      return row.labels.includes(op.label)
        ? { ...row, labels: row.labels.filter((l) => l !== op.label) }
        : row;
    case "removeFromView":
      if (op.view.kind === "starred") return { ...row, starred: false };
      if (op.view.kind === "label" && row.labels.includes(op.view.label)) {
        const drop = op.view.label;
        return { ...row, labels: row.labels.filter((l) => l !== drop) };
      }
      return row;
  }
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
    if (list.loaded && settledAt(p, list.rev)) continue;
    if (p.kind === "thread") {
      if (p.account !== list.key.account) continue;
      for (const t of p.threads) {
        const k = String(t);
        const row = (rows ?? baseRows)[k];
        if (row) {
          rows ??= { ...baseRows };
          rows[k] = patchRow(row, p.op);
        }
      }
      if (removesFrom(p.op, list.key)) {
        const drop = new Set(p.threads.map(String));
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
      (p.account === null || p.account === list.key.account) &&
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
    if ((p.kind === "dropDraft" || p.kind === "sendDraft") && !settledAt(p, data.rev)) {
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
  const acct = s.accounts[account];
  const entries = (acct?.undo ?? []).map((e) => e.id);
  const have = new Set(entries);
  for (const p of s.pending) {
    if (p.kind === "dropDraft" || p.account !== account) continue;
    if (acct !== undefined && settledAt(p, acct.rev)) continue;
    if (p.kind === "undo") {
      const i = entries.indexOf(p.entry);
      if (i >= 0) entries.splice(i, 1);
      continue;
    }
    if ((p.kind === "thread" && isUndoableOp(p.op)) || p.kind === "pin" || p.kind === "sendDraft") {
      const id = p.realUndoId ?? p.id;
      if (!have.has(id)) {
        entries.push(id);
        have.add(id);
      }
    }
  }
  return entries.at(-1) ?? null;
}

export function recordRemovals(
  s: QueryState,
  account: number,
  threads: readonly number[],
  op: ThreadOp,
): Removal[] {
  if (!isUndoableOp(op)) return [];
  const drop = new Set(threads.map(String));
  const out: Removal[] = [];
  for (const [lk, list] of Object.entries(s.lists)) {
    if (list.key.account !== account || !removesFrom(op, list.key)) continue;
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
    if (p.kind === "undo") live.add(p.entry);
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
