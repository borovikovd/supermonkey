import { afterEach, describe, expect, test, vi } from "vite-plus/test";

import type { ConversationData } from "../api/types";
import { useChrome } from "../state/chrome";
import { emptyQueries } from "../state/optimistic";
import { convKey, listQueryKey, useQueries } from "../state/queries";
import { openConversation } from "./navigation";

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
