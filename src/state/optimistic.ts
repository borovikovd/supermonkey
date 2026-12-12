import type {
  AccountSummary,
  AppState,
  Command,
  ConversationData,
  DraftState,
  ListEntry,
  ListQuery,
  ListRow,
  ListSnapshot,
} from "../api/types";

export type ThreadCommandName =
  | "mark_done"
  | "return_to_inbox"
  | "trash_threads"
  | "spam_threads"
  | "snooze_threads"
  | "mark_read"
  | "mark_read_on_open"
  | "mark_unread"
  | "star_threads"
  | "unstar_threads"
  | "add_label"
  | "remove_label"
  | "remove_from_view";

export type ThreadCommand = Extract<Command, { command: ThreadCommandName }>;

export const threadIdsOf = (cmd: ThreadCommand): readonly number[] =>
  cmd.command === "mark_read_on_open" ? [cmd.args.thread] : cmd.args.threads;

export const isUndoableCommand = (cmd: ThreadCommand): boolean =>
  cmd.command !== "mark_read_on_open";

export type CachedList = ListSnapshot & { key: ListQuery; loaded: boolean };

export type PendingOpInput =
  | { kind: "thread"; cmd: ThreadCommand }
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
  eventSeq: number;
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
  eventSeq: 0,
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

function removesFrom(cmd: ThreadCommand, key: ListQuery): boolean {
  if (key.type === "search") {
    return cmd.command === "trash_threads" || cmd.command === "spam_threads";
  }
  const view = key.view;
  switch (cmd.command) {
    case "mark_done":
      return view.kind === "inbox" || view.kind === "snoozed";
    case "return_to_inbox":
      return (
        view.kind === "done" ||
        view.kind === "snoozed" ||
        view.kind === "trash" ||
        view.kind === "spam"
      );
    case "snooze_threads":
      return view.kind === "inbox" || view.kind === "done";
    case "trash_threads":
      return view.kind !== "trash";
    case "spam_threads":
      return view.kind !== "spam";
    case "unstar_threads":
      return view.kind === "starred";
    case "remove_label":
      return view.kind === "label" && view.label === cmd.args.label;
    case "remove_from_view":
      return cmd.args.view.kind === "label"
        ? view.kind === "label" && view.label === cmd.args.view.label
        : view.kind === cmd.args.view.kind;
    case "add_label":
    case "mark_read":
    case "mark_read_on_open":
    case "mark_unread":
    case "star_threads":
      return false;
  }
}

function patchRow(row: ListRow, cmd: ThreadCommand): ListRow {
  switch (cmd.command) {
    case "mark_done":
      return { ...row, unread: false, snoozeUntil: null };
    case "return_to_inbox":
    case "trash_threads":
    case "spam_threads":
      return { ...row, snoozeUntil: null };
    case "snooze_threads":
      return { ...row, snoozeUntil: cmd.args.until };
    case "mark_read":
    case "mark_read_on_open":
      return { ...row, unread: false };
    case "mark_unread":
      return { ...row, unread: true };
    case "star_threads":
      return { ...row, starred: true };
    case "unstar_threads":
      return { ...row, starred: false };
    case "add_label":
      return row.labels.includes(cmd.args.label)
        ? row
        : { ...row, labels: [...row.labels, cmd.args.label] };
    case "remove_label":
      return row.labels.includes(cmd.args.label)
        ? { ...row, labels: row.labels.filter((l) => l !== cmd.args.label) }
        : row;
    case "remove_from_view":
      if (cmd.args.view.kind === "starred") return { ...row, starred: false };
      if (cmd.args.view.kind === "label" && row.labels.includes(cmd.args.view.label)) {
        const drop = cmd.args.view.label;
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
      if (p.cmd.args.account !== list.key.account) continue;
      const threads = threadIdsOf(p.cmd);
      for (const t of threads) {
        const k = String(t);
        const row = (rows ?? baseRows)[k];
        if (row) {
          rows ??= { ...baseRows };
          rows[k] = patchRow(row, p.cmd);
        }
      }
      if (removesFrom(p.cmd, list.key)) {
        const drop = new Set(threads.map(String));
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
    if (p.kind === "dropDraft") continue;
    const pAccount = p.kind === "thread" ? p.cmd.args.account : p.account;
    if (pAccount !== account) continue;
    if (acct !== undefined && settledAt(p, acct.rev)) continue;
    if (p.kind === "undo") {
      const i = entries.indexOf(p.entry);
      if (i >= 0) entries.splice(i, 1);
      continue;
    }
    if (
      (p.kind === "thread" && isUndoableCommand(p.cmd)) ||
      p.kind === "pin" ||
      p.kind === "sendDraft"
    ) {
      const id = p.realUndoId ?? p.id;
      if (!have.has(id)) {
        entries.push(id);
        have.add(id);
      }
    }
  }
  return entries.at(-1) ?? null;
}

export function recordRemovals(s: QueryState, cmd: ThreadCommand): Removal[] {
  if (!isUndoableCommand(cmd)) return [];
  const drop = new Set(threadIdsOf(cmd).map(String));
  const out: Removal[] = [];
  for (const [lk, list] of Object.entries(s.lists)) {
    if (list.key.account !== cmd.args.account || !removesFrom(cmd, list.key)) continue;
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
