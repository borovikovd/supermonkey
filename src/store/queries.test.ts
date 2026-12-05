import { expect, test } from "vite-plus/test";

import type { ListQuery, ListRow, ModifyAction } from "../ipc/types";
import {
  emptyQueries,
  listQueryKey,
  recordRemovals,
  trimRemovals,
  undoTarget,
  viewConversation,
  viewList,
  type QueryState,
} from "./queries";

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
  labels: ["INBOX", "UNREAD"],
  snoozeUntil: null,
  split: 1,
  rev: 1,
  ...overrides,
});

const inboxKey: ListQuery = { type: "view", account: 1, view: { kind: "inbox" } };
const lk = listQueryKey(inboxKey);

function seeded(): QueryState {
  const base = emptyQueries();
  return {
    ...base,
    lists: {
      [lk]: {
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

const archive = (threads: number[]): ModifyAction => ({
  account: 1,
  kind: "done",
  threads,
  add: [],
  remove: ["INBOX", "UNREAD"],
  snooze: null,
  undoable: true,
});

test("optimistic overlay hides archived rows and restores them on undo", () => {
  let state = seeded();
  const a1 = archive([1]);
  const r1 = recordRemovals(state, a1);
  state = {
    ...state,
    pending: [
      {
        id: -1,
        kind: "modify",
        account: 1,
        action: a1,
        settledAt: null,
        realUndoId: null,
        listDone: false,
        acctDone: false,
        convDone: true,
      },
    ],
    removals: { [-1]: r1 },
  };
  expect(viewList(state, lk).ids.map((e) => e.key)).toEqual(["2", "3"]);
  expect(undoTarget(state, 1)).toBe(-1);

  const a2 = archive([2]);
  const r2 = recordRemovals(state, a2);
  state = {
    ...state,
    pending: [
      ...state.pending,
      {
        id: -2,
        kind: "modify",
        account: 1,
        action: a2,
        settledAt: null,
        realUndoId: null,
        listDone: false,
        acctDone: false,
        convDone: true,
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
        settledAt: null,
        realUndoId: null,
        listDone: false,
        acctDone: false,
        convDone: true,
      },
    ],
  };
  expect(viewList(state, lk).ids.map((e) => e.key)).toEqual(["2", "3"]);
  expect(undoTarget(state, 1)).toBe(-1);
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
      1: {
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
        undo: [
          { id: 10, outbox: null },
          { id: 11, outbox: null },
        ],
        outbox: [],
        notices: [],
        queuedOps: 0,
      },
    },
    pending: [
      {
        id: -1,
        kind: "undo",
        account: 1,
        entry: 12,
        settledAt: 1,
        realUndoId: null,
        listDone: false,
        acctDone: false,
        convDone: true,
      },
    ],
  };
  expect(undoTarget(state, 1)).toBe(11);
});

test("viewConversation hides drafts with a pending dropDraft", () => {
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
        draft: "d1",
        settledAt: null,
        realUndoId: null,
        listDone: false,
        acctDone: true,
        convDone: false,
      },
    ],
  };
  expect(viewConversation(state, "5:0")?.drafts).toEqual([]);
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
        settledAt: null,
        realUndoId: null,
        listDone: false,
        acctDone: false,
        convDone: false,
      },
    ],
  };
  expect(undoTarget(state, 1)).toBe(-4);
});
