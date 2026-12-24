import { afterEach, describe, expect, test, vi } from "vite-plus/test";

import { pendingWork, whenCommitted } from "../api/client";
import type { DraftAttachment, DraftState } from "../api/types";
import { useChrome } from "../state/chrome";
import { useCompose } from "../state/compose";
import { emptyQueries } from "../state/optimistic";
import { useQueries } from "../state/queries";
import {
  attachFiles,
  closeComposers,
  discardOnScreen,
  hydrateDraft,
  openScreen,
  sendOnScreen,
  updateDraft,
} from "./compose-session";

const flush = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

function deferred<T>() {
  let resolve: ((value: T) => void) | undefined;
  const promise = new Promise<T>((r) => {
    resolve = r;
  });
  return { promise, resolve: (value: T) => resolve?.(value) };
}

function makeDraftState(id: string, overrides: Partial<DraftState> = {}): DraftState {
  return {
    id,
    account: 1,
    kind: "new",
    replyAll: false,
    thread: null,
    target: null,
    from: { name: "Ana", email: "ana@kite.test" },
    to: [],
    cc: [],
    bcc: [],
    subject: "",
    bodyHtml: "",
    quoteHtml: null,
    attachments: [],
    gone: false,
    rev: 1,
    ...overrides,
  };
}

describe("compose-session lifecycle", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    useCompose.setState({ onScreen: null, blurred: false, attaching: {}, drafts: {} });
    useQueries.setState(emptyQueries());
    useChrome.getState().setAccount(null);
  });

  test("hydrate merges typed fields and preserves intentional attachment removals", async () => {
    const draft = "draft-hydrate";
    const initial = makeDraftState(draft, {
      subject: "Loaded subject",
      bodyHtml: "<p>Loaded</p>",
      attachments: [{ id: "att-1", filename: "a.txt", mimeType: "text/plain", size: 1 }],
    });
    vi.stubGlobal("fetch", () =>
      Promise.resolve(new Response(JSON.stringify(initial), { status: 200 })),
    );

    openScreen(draft);
    updateDraft(draft, { bodyHtml: "<p>Typed</p>" });
    hydrateDraft(draft, initial);

    let edit = useCompose.getState().drafts[draft];
    expect(edit?.loaded).toBe(true);
    expect(edit?.fields.subject).toBe("Loaded subject");
    expect(edit?.fields.bodyHtml).toBe("<p>Loaded</p><p>Typed</p>");
    expect(edit?.fields.attachments.map((a) => a.id)).toEqual(["att-1"]);

    updateDraft(draft, { attachments: [] });
    hydrateDraft(draft, {
      ...initial,
      rev: 2,
      attachments: [
        { id: "att-1", filename: "a.txt", mimeType: "text/plain", size: 1 },
        { id: "att-2", filename: "b.txt", mimeType: "text/plain", size: 2 },
      ],
    });

    edit = useCompose.getState().drafts[draft];
    expect(edit?.fields.attachments.map((a) => a.id)).toEqual(["att-2"]);

    await closeComposers();
    await whenCommitted(1_000);
    await flush();
  });

  test("closeComposers waits for in-flight attachment upload before saving and closing", async () => {
    const draft = "draft-close-upload";
    const state = makeDraftState(draft);
    const uploadGate = deferred<Response>();
    const calls: string[] = [];

    vi.stubGlobal("fetch", (input: string | URL | Request) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url.endsWith("/invoke/open_draft")) {
        return Promise.resolve(new Response(JSON.stringify(state), { status: 200 }));
      }
      if (url.endsWith("/invoke/add_attachment")) {
        calls.push("upload_start");
        return uploadGate.promise;
      }
      if (url.endsWith("/invoke/close_composer")) {
        calls.push("close_composer");
        return Promise.resolve(new Response("null", { status: 200 }));
      }
      if (url.endsWith("/invoke/save_draft")) {
        calls.push("save_draft");
        return Promise.resolve(new Response("null", { status: 200 }));
      }
      return Promise.resolve(new Response("null", { status: 200 }));
    });

    openScreen(draft);
    await flush();
    hydrateDraft(draft, state);

    const file = new File(["hello"], "note.txt", { type: "text/plain" });
    attachFiles(draft, [file]);
    await flush();
    expect(calls).toEqual(["upload_start"]);

    let closed = false;
    const closing = (async () => {
      await closeComposers();
      closed = true;
    })();
    await flush();
    expect(closed).toBe(false);
    expect(calls).toEqual(["upload_start"]);

    const uploaded: DraftAttachment = {
      id: "att-new",
      filename: "note.txt",
      mimeType: "text/plain",
      size: 5,
    };
    uploadGate.resolve(new Response(JSON.stringify(uploaded), { status: 200 }));
    await closing;
    await whenCommitted(1_000);
    await flush();

    expect(closed).toBe(true);
    expect(calls).toContain("close_composer");
    expect(useCompose.getState().drafts[draft]).toBeUndefined();
  });

  test("discard while upload and deferred send are in flight cancels send and ignores late attachment", async () => {
    const draft = "draft-discard-race";
    const state = makeDraftState(draft, {
      to: [{ name: "Kim", email: "kim@kite.test" }],
      subject: "Hi",
    });
    const uploadGate = deferred<Response>();
    const commands: string[] = [];

    vi.stubGlobal("fetch", (input: string | URL | Request) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      const cmd = url.split("/invoke/")[1] ?? "";
      commands.push(cmd);
      if (cmd === "open_draft") {
        return Promise.resolve(new Response(JSON.stringify(state), { status: 200 }));
      }
      if (cmd === "add_attachment") {
        return uploadGate.promise;
      }
      if (cmd === "discard_draft") {
        return Promise.resolve(new Response("2", { status: 200 }));
      }
      return Promise.resolve(new Response("null", { status: 200 }));
    });

    openScreen(draft);
    await flush();
    hydrateDraft(draft, state);

    attachFiles(draft, [new File(["hello"], "note.txt", { type: "text/plain" })]);
    await flush();

    const refused =
      vi.fn<(account: number, draft: string, thread: number | null, why: string) => void>();
    sendOnScreen(refused);
    discardOnScreen();

    const late: DraftAttachment = {
      id: "att-late",
      filename: "note.txt",
      mimeType: "text/plain",
      size: 5,
    };
    uploadGate.resolve(new Response(JSON.stringify(late), { status: 200 }));
    await whenCommitted(1_000);
    await flush();

    expect(commands).toContain("discard_draft");
    expect(commands).not.toContain("send_draft");
    expect(refused).not.toHaveBeenCalled();
    expect(useCompose.getState().drafts[draft]).toBeUndefined();
    expect(useCompose.getState().attaching[draft]).toBeUndefined();
  });

  test("attachFiles marks pending work while reading the file before invoke starts", async () => {
    const draft = "draft-pending-read";
    const state = makeDraftState(draft);
    const readGate = deferred<ArrayBuffer>();
    let fetchCalled = false;

    vi.stubGlobal("fetch", (input: string | URL | Request) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url.endsWith("/invoke/add_attachment")) {
        fetchCalled = true;
        const uploaded: DraftAttachment = {
          id: "att-read",
          filename: "big.bin",
          mimeType: "application/octet-stream",
          size: 4,
        };
        return Promise.resolve(new Response(JSON.stringify(uploaded), { status: 200 }));
      }
      return Promise.resolve(new Response(JSON.stringify(state), { status: 200 }));
    });

    openScreen(draft);
    await flush();
    hydrateDraft(draft, state);

    const file = new File(["abcd"], "big.bin", { type: "application/octet-stream" });
    vi.spyOn(file, "arrayBuffer").mockReturnValue(readGate.promise);

    expect(pendingWork().invokes).toBe(0);
    attachFiles(draft, [file]);
    expect(fetchCalled).toBe(false);
    expect(pendingWork().invokes).toBeGreaterThan(0);

    readGate.resolve(new Uint8Array([97, 98, 99, 100]).buffer);
    await flush();
    await flush();

    expect(fetchCalled).toBe(true);
    expect(pendingWork().invokes).toBe(0);
    expect(useCompose.getState().drafts[draft]?.fields.attachments.map((a) => a.id)).toEqual([
      "att-read",
    ]);

    await closeComposers();
    await whenCommitted(1_000);
    await flush();
  });
});
