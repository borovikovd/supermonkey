import { afterEach, describe, expect, test, vi } from "vite-plus/test";

describe("api/client Tauri startup and mutation queue invariants", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    vi.resetModules();
  });

  test("connect awaits Tauri event listener registration before invoking connect", async () => {
    const order: string[] = [];
    let releaseListen: (() => void) | null = null;
    const listenReady = new Promise<() => void>((resolve) => {
      releaseListen = () => {
        order.push("listen-resolved");
        resolve(() => {});
      };
    });

    vi.stubGlobal("window", { __TAURI_INTERNALS__: {} });
    vi.doMock("@tauri-apps/api/event", () => ({
      listen: () => {
        order.push("listen-called");
        return listenReady;
      },
    }));
    vi.doMock("@tauri-apps/api/core", () => ({
      invoke: (cmd: string) => {
        order.push(`invoke:${cmd}`);
        return Promise.resolve({ rev: 1, debug: false, maxAttachmentBytes: 1024 });
      },
    }));

    const client = await import("./client");
    client.onEvent("db-changed", () => {});
    const connecting = client.connect();
    await Promise.resolve();
    expect(order).toEqual(["listen-called"]);

    const release = releaseListen as (() => void) | null;
    release?.();
    await connecting;
    expect(order).toEqual(["listen-called", "listen-resolved", "invoke:connect"]);
  });

  test("mutate does not wedge the queue on unexpected Tauri IPC errors", async () => {
    const seen: string[] = [];
    vi.spyOn(console, "warn").mockImplementation(() => {});
    vi.stubGlobal("window", { __TAURI_INTERNALS__: {} });
    vi.doMock("@tauri-apps/api/event", () => ({
      listen: () => Promise.resolve(() => {}),
    }));
    vi.doMock("@tauri-apps/api/core", () => ({
      invoke: (cmd: string) => {
        seen.push(cmd);
        if (cmd === "close_toast") return Promise.reject(new Error("invalid args"));
        return Promise.resolve(null);
      },
    }));

    const client = await import("./client");
    const errs: string[] = [];
    let secondRan = false;
    const first = client.mutate(
      "close_toast",
      { outbox: 1 },
      { onErr: (e) => errs.push(e.message) },
    );
    const second = client.mutate("ack_notice", { notice: 2 }, { onOk: () => (secondRan = true) });
    await Promise.all([first, second]);

    expect(seen).toEqual(["close_toast", "ack_notice"]);
    expect(errs).toEqual(["invalid args"]);
    expect(secondRan).toBe(true);
  });

  test("mutate retries transient 5xx responses in web mode and fails fast on 4xx", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    let attempts = 0;
    vi.stubGlobal("fetch", (url: string) => {
      if (url.endsWith("/invoke/close_toast")) {
        attempts++;
        if (attempts === 1) {
          return Promise.resolve(
            new Response(JSON.stringify("the bridge is down"), { status: 500 }),
          );
        }
        return Promise.resolve(new Response("null", { status: 200 }));
      }
      return Promise.resolve(new Response(JSON.stringify("not found"), { status: 404 }));
    });

    const client = await import("./client");
    let firstOk = false;
    const errs: string[] = [];
    const first = client.mutate("close_toast", { outbox: 1 }, { onOk: () => (firstOk = true) });
    const second = client.mutate(
      "ack_notice",
      { notice: 2 },
      { onErr: (e) => errs.push(e.message) },
    );
    await Promise.all([first, second]);

    expect(attempts).toBe(2);
    expect(firstOk).toBe(true);
    expect(errs).toEqual(["not found"]);
  });
});
