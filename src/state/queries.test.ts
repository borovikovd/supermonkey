import { afterEach, describe, expect, test, vi } from "vite-plus/test";

import type { AccountSummary, ListQuery, ListSnapshot } from "../api/types";
import { emptyQueries } from "./optimistic";
import {
  EMPTY_LIST_SNAP,
  addPendingOp,
  listQueryKey,
  settlePendingOp,
  unwatchAccount,
  unwatchList,
  useQueries,
  watchAccount,
  watchList,
} from "./queries";

const flush = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

function deferred() {
  let resolve: (() => void) | undefined;
  const promise = new Promise<void>((r) => {
    resolve = r;
  });
  return { promise, resolve: () => resolve?.() };
}

describe("watchList / unwatchList remote listing ordering", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    useQueries.setState(emptyQueries());
  });

  test("unwatch_listing waits for in-flight watch_listing before firing", async () => {
    const events: string[] = [];
    const watchGate = deferred();
    vi.stubGlobal("fetch", (input: string | URL | Request) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url.endsWith("/invoke/watch_listing")) {
        events.push("watch_start");
        return watchGate.promise.then(() => {
          events.push("watch_end");
          return new Response("null", { status: 200 });
        });
      }
      if (url.endsWith("/invoke/unwatch_listing")) {
        events.push("unwatch");
        return Promise.resolve(new Response("null", { status: 200 }));
      }
      if (url.endsWith("/invoke/get_list")) {
        return Promise.resolve(new Response(JSON.stringify(EMPTY_LIST_SNAP), { status: 200 }));
      }
      return Promise.resolve(new Response("null", { status: 200 }));
    });

    const query: ListQuery = { type: "search", account: 1, query: "invoic" };
    watchList(query);
    await flush();
    expect(events).toEqual(["watch_start"]);

    unwatchList(query);
    await flush();
    expect(events).toEqual(["watch_start"]);

    watchGate.resolve();
    await flush();
    expect(events).toEqual(["watch_start", "watch_end", "unwatch"]);
  });

  test("watch -> unwatch -> watch while first watch is in flight stays watched without unwatching", async () => {
    const events: string[] = [];
    const watchGate = deferred();
    vi.stubGlobal("fetch", (input: string | URL | Request) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url.endsWith("/invoke/watch_listing")) {
        events.push("watch_start");
        return watchGate.promise.then(() => {
          events.push("watch_end");
          return new Response("null", { status: 200 });
        });
      }
      if (url.endsWith("/invoke/unwatch_listing")) {
        events.push("unwatch");
        return Promise.resolve(new Response("null", { status: 200 }));
      }
      if (url.endsWith("/invoke/get_list")) {
        return Promise.resolve(new Response(JSON.stringify(EMPTY_LIST_SNAP), { status: 200 }));
      }
      return Promise.resolve(new Response("null", { status: 200 }));
    });

    const query: ListQuery = { type: "search", account: 1, query: "invoice" };
    watchList(query);
    await flush();
    unwatchList(query);
    watchList(query);
    await flush();
    expect(events).toEqual(["watch_start"]);

    watchGate.resolve();
    await flush();
    expect(events).toEqual(["watch_start", "watch_end"]);

    unwatchList(query);
    await flush();
    expect(events).toEqual(["watch_start", "watch_end", "unwatch"]);
  });
});

const makeAccountSummary = (rev: number, undo: number[] = []): AccountSummary => ({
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
  undo: undo.map((id) => ({ id, outbox: null })),
  outbox: [],
  notices: [],
  queuedOps: 0,
});

describe("rev-based optimistic settlement", () => {
  const inbox: ListQuery = { type: "view", account: 1, view: { kind: "inbox" } };

  afterEach(() => {
    unwatchList(inbox);
    unwatchAccount(1);
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    useQueries.setState(emptyQueries());
  });

  test("settlePendingOp triggers zero extra refreshes and prunes once snapshots reach committedRev", async () => {
    let listFetches = 0;
    let accountFetches = 0;
    let currentRev = 1;
    vi.stubGlobal("fetch", (input: string | URL | Request) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url.endsWith("/invoke/get_list")) {
        listFetches++;
        const snap: ListSnapshot = { ...EMPTY_LIST_SNAP, rev: currentRev };
        return Promise.resolve(new Response(JSON.stringify(snap), { status: 200 }));
      }
      if (url.endsWith("/invoke/get_account_summary")) {
        accountFetches++;
        return Promise.resolve(
          new Response(JSON.stringify(makeAccountSummary(currentRev)), { status: 200 }),
        );
      }
      return Promise.resolve(new Response("null", { status: 200 }));
    });

    watchAccount(1);
    watchList(inbox);
    await flush();
    expect(listFetches).toBe(1);
    expect(accountFetches).toBe(1);

    const opId = addPendingOp({
      kind: "thread",
      cmd: { command: "mark_done", args: { account: 1, threads: [7] } },
    });
    expect(useQueries.getState().pending).toHaveLength(1);

    settlePendingOp(opId, 2, 10);
    await flush();
    expect(listFetches).toBe(1);
    expect(accountFetches).toBe(1);
    expect(useQueries.getState().pending).toHaveLength(1);

    const noopId = addPendingOp({
      kind: "thread",
      cmd: { command: "mark_read_on_open", args: { account: 1, thread: 8 } },
    });
    settlePendingOp(noopId, 0, null);
    expect(useQueries.getState().pending.map((p) => p.id)).toEqual([opId]);

    currentRev = 2;
    const lk = listQueryKey(inbox);
    const prevList = useQueries.getState().lists[lk];
    if (!prevList) throw new Error("missing watched list");
    useQueries.setState((s) => ({
      lists: { ...s.lists, [lk]: { ...prevList, rev: 2 } },
      accounts: { ...s.accounts, 1: makeAccountSummary(2, [10]) },
    }));

    const op2 = addPendingOp({
      kind: "thread",
      cmd: { command: "star_threads", args: { account: 1, threads: [9] } },
    });
    settlePendingOp(op2, 2, 11);
    expect(useQueries.getState().pending).toHaveLength(0);
    expect(listFetches).toBe(1);
    expect(accountFetches).toBe(1);
  });
});
