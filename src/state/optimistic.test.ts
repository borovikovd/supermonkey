import { expect, test } from "vite-plus/test";

import type { AccountSummary, ListQuery, ListRow } from "../api/types";
import {
  emptyQueries,
  listQueryKey,
  recordRemovals,
  trimRemovals,
  undoTarget,
  viewConversation,
  viewList,
  type QueryState,
  type ThreadOp,
} from "./optimistic";

const row = (id: number, overrides: Partial<ListRow> = {}): ListRow => ({
  key: String(id),
  thread: id,
  draft: null,
  sender: `Sender ${id}`,
  senderEmail: `s${id}@test`,
  subject: `Subject ${id}`,
  snippet: "",
  time: id * 1000,
  unread: true,
  starred: false,
  hasAttachments: false,
  messageCount: 1,
  labels: [],
  snoozeUntil: null,
  split: 1,
  rev: 1,
  ...overrides,
});

const inboxKey: ListQuery = { type: "view", account: 1, view: { kind: "inbox" } };
const lk = listQueryKey(inboxKey);

const summary = (rev: number, undoIds: number[]): AccountSummary => ({
  rev,
  account: {
    id: 1,
    email: "a@test",
    name: "A",
    hue: "",
    inboxUnread: 0,
    muted: false,
    needsSignin: false,
    syncStatus: "idle",
    sendAs: [],
  },
  labels: [],
  splits: [],
  undo: undoIds.map((id) => ({ id, outbox: null })),
  outbox: [],
  notices: [],
  queuedOps: 0,
});

function seeded(rev = 1): QueryState {
  const base = emptyQueries();
  return {
    ...base,
    lists: {
      [lk]: {
        rev,
        key: inboxKey,
        loaded: true,
        ids: [
          { key: "1", split: 1 },
          { key: "2", split: 1 },
          { key: "3", split: 1 },
        ],
        rows: [],
        searching: false,
        needsGmail: false,
        looksInTrash: false,
        terms: [],
        more: false,
        oldestHit: null,
      },
    },
    rows: { "1": row(1), "2": row(2), "3": row(3) },
  };
}

const markDone: ThreadOp = { action: "markDone" };

test("optimistic overlay hides archived rows and restores them on undo", () => {
  let state = seeded();
  const r1 = recordRemovals(state, 1, [1], markDone);
  state = {
    ...state,
    pending: [
      {
        id: -1,
        kind: "thread",
        account: 1,
        threads: [1],
        op: markDone,
        committedRev: null,
        realUndoId: null,
      },
    ],
    removals: { [-1]: r1 },
  };
  expect(viewList(state, lk).ids.map((e) => e.key)).toEqual(["2", "3"]);
  expect(undoTarget(state, 1)).toBe(-1);

  const r2 = recordRemovals(state, 1, [2], markDone);
  state = {
    ...state,
    pending: [
      ...state.pending,
      {
        id: -2,
        kind: "thread",
        account: 1,
        threads: [2],
        op: markDone,
        committedRev: null,
        realUndoId: null,
      },
    ],
    removals: { ...state.removals, [-2]: r2 },
  };
  expect(viewList(state, lk).ids.map((e) => e.key)).toEqual(["3"]);
  expect(undoTarget(state, 1)).toBe(-2);

  state = {
    ...state,
    pending: [
      ...state.pending,
      {
        id: -3,
        kind: "undo",
        account: 1,
        entry: -2,
        committedRev: null,
        realUndoId: null,
      },
    ],
  };
  expect(viewList(state, lk).ids.map((e) => e.key)).toEqual(["2", "3"]);
  expect(undoTarget(state, 1)).toBe(-1);
});

test("committed ops stop overlaying each snapshot once its rev reaches committedRev", () => {
  const base = seeded(5);
  const state: QueryState = {
    ...base,
    accounts: { 1: summary(4, []) },
    pending: [
      {
        id: -1,
        kind: "thread",
        account: 1,
        threads: [1],
        op: markDone,
        committedRev: 5,
        realUndoId: 42,
      },
    ],
  };
  expect(viewList(state, lk).ids.map((e) => e.key)).toEqual(["1", "2", "3"]);
  expect(undoTarget(state, 1)).toBe(42);

  const afterAccount: QueryState = {
    ...state,
    accounts: { 1: summary(5, [42]) },
  };
  expect(undoTarget(afterAccount, 1)).toBe(42);
});

test("trimRemovals keeps undo target alive until pending undo settles", () => {
  const base = seeded(5);
  const existing = base.lists[lk];
  if (!existing) throw new Error("missing seeded list");
  const state: QueryState = {
    ...base,
    accounts: { 1: summary(6, []) },
    lists: {
      [lk]: {
        ...existing,
        rev: 5,
        ids: [{ key: "2", split: 1 }],
      },
    },
    pending: [
      {
        id: -2,
        kind: "undo",
        account: 1,
        entry: 42,
        committedRev: 6,
        realUndoId: null,
      },
    ],
    removals: { 42: [{ listKey: lk, key: "1", after: null }] },
  };
  const kept = trimRemovals(state);
  expect(kept.removals[42]).toHaveLength(1);
  expect(viewList(kept, lk).ids.map((e) => e.key)).toEqual(["1", "2"]);
});

test("trimRemovals evicts rows once neither lists nor undo entries hold them", () => {
  const base = seeded();
  const existing = base.lists[lk];
  if (!existing) throw new Error("missing seeded list");
  const state: QueryState = {
    ...base,
    lists: {
      [lk]: {
        ...existing,
        ids: [{ key: "2", split: 1 }],
      },
    },
    removals: { 99: [{ listKey: lk, key: "1", after: null }] },
  };
  const trimmed = trimRemovals(state);
  expect(trimmed.removals).toEqual({});
  expect("1" in trimmed.rows).toBe(false);
  expect("2" in trimmed.rows).toBe(true);
});

test("undoTarget does not double-pop when a settled undo entry is already gone from account summary", () => {
  const base = emptyQueries();
  const state: QueryState = {
    ...base,
    accounts: {
      1: summary(6, [10, 11]),
    },
    pending: [
      {
        id: -1,
        kind: "undo",
        account: 1,
        entry: 12,
        committedRev: 6,
        realUndoId: null,
      },
    ],
  };
  expect(undoTarget(state, 1)).toBe(11);
});

test("viewConversation hides drafts with a pending dropDraft until conversation rev catches up", () => {
  const base = emptyQueries();
  const state: QueryState = {
    ...base,
    conversations: {
      "5:0": {
        thread: 5,
        subject: "Hi",
        gone: false,
        rev: 1,
        messages: [],
        drafts: [
          {
            id: "d1",
            kind: "reply",
            target: null,
            startedOnLatest: true,
            to: [],
            snippet: "hi",
            updatedAt: 1,
          },
        ],
        outbox: [],
      },
    },
    pending: [
      {
        id: -1,
        kind: "dropDraft",
        account: 1,
        draft: "d1",
        thread: 5,
        committedRev: 2,
        realUndoId: null,
      },
    ],
  };
  expect(viewConversation(state, "5:0")?.drafts).toEqual([]);

  const conv = state.conversations["5:0"];
  if (!conv) throw new Error("missing conversation");
  const caughtUp: QueryState = {
    ...state,
    conversations: { "5:0": { ...conv, rev: 2 } },
  };
  expect(viewConversation(caughtUp, "5:0")?.drafts).toHaveLength(1);
});

test("undoTarget returns a pending sendDraft before send_draft settles", () => {
  const base = emptyQueries();
  const state: QueryState = {
    ...base,
    pending: [
      {
        id: -4,
        kind: "sendDraft",
        account: 1,
        draft: "d1",
        thread: null,
        committedRev: null,
        realUndoId: null,
      },
    ],
  };
  expect(undoTarget(state, 1)).toBe(-4);
});
