import { toast } from "sonner";

import { mutate, type CommandFailed, type MutateCallbacks } from "../api/client";
import type { ActionOutcome, CommittedUndo, PinKind, UndoOutcome } from "../api/types";
import { undoTarget, type ThreadOp } from "./optimistic";
import { addPendingOp, dropPendingOp, settlePendingOp, useQueries } from "./queries";

function optimisticCallbacks<R>(
  id: number | null,
  revOf: (res: R) => number,
  opts: {
    undoId?: ((res: R) => number | null) | undefined;
    onOk?: ((res: R) => void) | undefined;
    onErr?: ((err: CommandFailed) => void) | undefined;
  } = {},
): MutateCallbacks<R> {
  return {
    onOk: (res) => {
      if (id !== null) {
        settlePendingOp(id, revOf(res), opts.undoId ? opts.undoId(res) : null);
      }
      opts.onOk?.(res);
    },
    onErr: (err) => {
      if (id !== null) dropPendingOp(id);
      if (opts.onErr) opts.onErr(err);
      else toast.error(err.message);
    },
  };
}

function dispatchThreadAction(
  account: number,
  threads: number[],
  op: ThreadOp,
  cb: MutateCallbacks<ActionOutcome>,
) {
  switch (op.action) {
    case "markDone":
      return mutate("mark_done", { account, threads }, cb);
    case "returnToInbox":
      return mutate("return_to_inbox", { account, threads }, cb);
    case "trash":
      return mutate("trash_threads", { account, threads }, cb);
    case "spam":
      return mutate("spam_threads", { account, threads }, cb);
    case "snooze":
      return mutate("snooze_threads", { account, threads, until: op.until }, cb);
    case "markRead":
      return mutate("mark_read", { account, threads }, cb);
    case "markReadOnOpen": {
      const thread = threads[0];
      if (thread === undefined) return Promise.resolve();
      return mutate("mark_read_on_open", { account, thread }, cb);
    }
    case "markUnread":
      return mutate("mark_unread", { account, threads }, cb);
    case "star":
      return mutate("star_threads", { account, threads }, cb);
    case "unstar":
      return mutate("unstar_threads", { account, threads }, cb);
    case "addLabel":
      return mutate("add_label", { account, threads, label: op.label }, cb);
    case "removeLabel":
      return mutate("remove_label", { account, threads, label: op.label }, cb);
    case "removeFromView":
      return mutate("remove_from_view", { account, threads, view: op.view }, cb);
  }
}

export const runThreadAction = (account: number, threads: number[], op: ThreadOp) => {
  const id = addPendingOp({ kind: "thread", account, threads, op });
  void dispatchThreadAction(
    account,
    threads,
    op,
    optimisticCallbacks<ActionOutcome>(id, (res) => res.rev, { undoId: (res) => res.undo }),
  );
};

export const runCreateLabel = (account: number, id: string, name: string, threads: number[]) => {
  const pendingId =
    threads.length > 0
      ? addPendingOp({ kind: "thread", account, threads, op: { action: "addLabel", label: id } })
      : null;
  void mutate(
    "create_label",
    { account, id, name, threads },
    optimisticCallbacks<ActionOutcome>(pendingId, (res) => res.rev, {
      undoId: (res) => res.undo,
    }),
  );
};

export const runPinSplit = (account: number, kind: PinKind, value: string, split: number) => {
  const id = addPendingOp({ kind: "pin", account });
  void mutate(
    "pin_split",
    { account, kind, value, split },
    optimisticCallbacks<CommittedUndo>(id, (res) => res.rev, { undoId: (res) => res.undo }),
  );
};

export const runUndo = (
  account: number,
  entry: number | null,
  opts?: { onOk?: (reopen: boolean) => void; onErr?: (err: CommandFailed) => void },
) => {
  const target = entry ?? undoTarget(useQueries.getState(), account);
  const id = target !== null ? addPendingOp({ kind: "undo", account, entry: target }) : null;
  void mutate(
    "undo",
    { account, entry },
    optimisticCallbacks<UndoOutcome>(id, (res) => res.rev, {
      onOk: (res) => opts?.onOk?.(res.reopen),
      onErr: opts?.onErr,
    }),
  );
};

export const runSendDraft = (
  account: number,
  draft: string,
  thread: number | null,
  onErr?: (err: CommandFailed) => void,
) => {
  const id = addPendingOp({ kind: "sendDraft", account, draft, thread });
  void mutate(
    "send_draft",
    { draft },
    optimisticCallbacks<CommittedUndo>(id, (res) => res.rev, { undoId: (res) => res.undo, onErr }),
  );
};

export const runDiscardDraft = (account: number | null, draft: string, thread: number | null) => {
  const id = addPendingOp({ kind: "dropDraft", account, draft, thread });
  void mutate(
    "discard_draft",
    { draft },
    optimisticCallbacks<number>(id, (rev) => rev),
  );
};
