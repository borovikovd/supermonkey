import { afterAll, afterEach, describe, expect, test, vi } from "vite-plus/test";

import type { AccountSummary, ConversationData } from "../api/types";
import { useChrome } from "../state/chrome";
import { emptyQueries } from "../state/optimistic";
import { convKey, listQueryKey, useQueries } from "../state/queries";
import { highlight, openConversation, trackFocus } from "./navigation";

const makeConv = (thread: number, unread: boolean): ConversationData => ({
  thread,
  subject: "Subject",
  messages: [
    {
      id: unread ? 2 : 1,
      from: { name: "Sender", email: "s@example.test", me: false },
      to: [],
      cc: [],
      bcc: [],
      subject: "Subject",
      snippet: "Snippet",
      date: 1_000,
      unread,
      starred: false,
      hasBody: true,
      attachments: [],
      rev: 1,
    },
  ],
  drafts: [],
  outbox: [],
  gone: false,
  rev: 1,
});

describe("navigation markReadWhenLoaded trashMode isolation", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    useChrome.setState({ account: null, perAccount: {} });
    useQueries.setState(emptyQueries());
  });

  test("opening a trashed thread ignores cached non-trash snapshot and marks read when trash snapshot arrives", () => {
    vi.stubGlobal("fetch", () =>
      Promise.resolve(new Response(JSON.stringify({ rev: 2, undo: null }), { status: 200 })),
    );
    const trashQuery = { type: "view" as const, account: 1, view: { kind: "trash" as const } };
    useChrome.getState().setAccount(1);
    useChrome.getState().showList({ kind: "view", view: { kind: "trash" } });
    useQueries.setState({
      ...emptyQueries(),
      lists: {
        [listQueryKey(trashQuery)]: {
          rev: 1,
          key: trashQuery,
          loaded: true,
          ids: [{ key: "7", split: null }],
          rows: [],
          searching: false,
          needsGmail: false,
          looksInTrash: true,
          terms: [],
          more: false,
          oldestHit: null,
        },
      },
      conversations: {
        [convKey(7, false)]: makeConv(7, false),
      },
    });

    openConversation(7);
    expect(useQueries.getState().pending).toHaveLength(0);

    useQueries.setState((s) => ({
      conversations: {
        ...s.conversations,
        [convKey(7, true)]: makeConv(7, true),
      },
    }));
    const pending = useQueries.getState().pending;
    expect(pending).toHaveLength(1);
    expect(pending[0]?.kind).toBe("thread");
  });
});

type SyncStatus = AccountSummary["account"]["syncStatus"];

const makeAccount = (syncStatus: SyncStatus): AccountSummary => ({
  rev: 1,
  account: {
    id: 1,
    email: "ana@acme.test",
    name: "Ana",
    hue: "blue",
    inboxUnread: 0,
    needsSignin: false,
    muted: false,
    syncStatus,
    sendAs: [],
  },
  labels: [],
  splits: [],
  outbox: [],
  undo: [],
  notices: [],
  queuedOps: 0,
});

const inboxQuery = { type: "view" as const, account: 1, view: { kind: "inbox" as const } };

const setInbox = (ids: string[], syncStatus: SyncStatus, rev: number) => {
  useQueries.setState({
    ...emptyQueries(),
    accounts: { 1: { ...makeAccount(syncStatus), rev } },
    lists: {
      [listQueryKey(inboxQuery)]: {
        rev,
        key: inboxQuery,
        loaded: true,
        ids: ids.map((key) => ({ key, split: 1 })),
        rows: [],
        searching: false,
        needsGmail: false,
        looksInTrash: false,
        terms: [],
        more: false,
        oldestHit: null,
      },
    },
  });
};

describe("navigation followFocus during initial sync", () => {
  const stop = trackFocus();

  afterAll(() => {
    stop();
  });

  afterEach(() => {
    useChrome.setState({ account: null, perAccount: {} });
    useQueries.setState(emptyQueries());
  });

  test("follows newer top row while syncing, then stays pinned after sync settles", () => {
    useChrome.getState().setAccount(1);
    useChrome.getState().showList({ kind: "view", view: { kind: "inbox" } });

    setInbox(["5"], "syncing", 1);
    expect(useChrome.getState().current()?.highlight).toBe("5");

    setInbox(["4", "5"], "syncing", 2);
    expect(useChrome.getState().current()?.highlight).toBe("4");

    setInbox(["4", "5"], "idle", 3);
    expect(useChrome.getState().current()?.highlight).toBe("4");

    setInbox(["9", "4", "5"], "idle", 4);
    expect(useChrome.getState().current()?.highlight).toBe("4");
  });

  test("never overrides an explicit user highlight while syncing", () => {
    useChrome.getState().setAccount(1);
    useChrome.getState().showList({ kind: "view", view: { kind: "inbox" } });

    setInbox(["5", "6"], "syncing", 1);
    expect(useChrome.getState().current()?.highlight).toBe("5");

    highlight("6");
    setInbox(["4", "5", "6"], "syncing", 2);
    expect(useChrome.getState().current()?.highlight).toBe("6");
  });
});
