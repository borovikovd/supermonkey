import { afterEach, describe, expect, test, vi } from "vite-plus/test";

import type { ListQuery } from "../api/types";
import { emptyQueries } from "./optimistic";
import { EMPTY_LIST_SNAP, unwatchList, useQueries, watchList } from "./queries";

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
