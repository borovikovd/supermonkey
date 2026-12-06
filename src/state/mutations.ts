import { toast } from "sonner";

import {
  queueCreateLabel,
  queueDiscardDraft,
  queueModify,
  queuePinSplit,
  queueSendDraft,
  queueUndo,
  type CommandFailed,
  type MutateCallbacks,
} from "../api/client";
import type { ModifyAction, PinKind } from "../api/types";
import { undoTarget } from "./optimistic";
import { addPendingOp, dropPendingOp, settlePendingOp, useQueries } from "./queries";

function optimisticCallbacks<R>(
  id: number | null,
  account: number | null,
  opts: {
    undoId?: ((res: R) => number | null) | undefined;
    refreshConvs?: boolean | undefined;
    onOk?: ((res: R) => void) | undefined;
    onErr?: ((err: CommandFailed) => void) | undefined;
  } = {},
): MutateCallbacks<R> {
  return {
    onOk: (res) => {
      if (id !== null) {
        settlePendingOp(id, account, opts.undoId ? opts.undoId(res) : null, opts.refreshConvs);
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

export const runModify = (action: ModifyAction) => {
  const id = addPendingOp({ kind: "modify", account: action.account, action });
  void queueModify(action, optimisticCallbacks(id, action.account, { undoId: (u) => u }));
};

export const runCreateLabel = (
  account: number,
  labelId: string,
  name: string,
  apply: ModifyAction | null,
) => {
  const id = apply ? addPendingOp({ kind: "modify", account, action: apply }) : null;
  void queueCreateLabel(
    account,
    labelId,
    name,
    apply,
    optimisticCallbacks(id, account, { undoId: (u) => u }),
  );
};

export const runPinSplit = (account: number, kind: PinKind, value: string, split: number) => {
  const id = addPendingOp({ kind: "pin", account });
  void queuePinSplit(
    account,
    kind,
    value,
    split,
    optimisticCallbacks(id, account, { undoId: (u) => u }),
  );
};

export const runUndo = (
  account: number,
  entry: number | null,
  opts?: { onOk?: (reopen: boolean) => void; onErr?: (err: CommandFailed) => void },
) => {
  const target = entry ?? undoTarget(useQueries.getState(), account);
  const id = target !== null ? addPendingOp({ kind: "undo", account, entry: target }) : null;
  void queueUndo(account, entry, optimisticCallbacks(id, account, opts));
};

export const runSendDraft = (
  account: number,
  draft: string,
  thread: number | null,
  onErr?: (err: CommandFailed) => void,
) => {
  const id = addPendingOp({ kind: "sendDraft", account, draft, thread });
  void queueSendDraft(
    draft,
    optimisticCallbacks(id, account, { undoId: (u) => u, refreshConvs: true, onErr }),
  );
};

export const runDiscardDraft = (draft: string) => {
  const id = addPendingOp({ kind: "dropDraft", draft });
  void queueDiscardDraft(draft, optimisticCallbacks(id, null, { refreshConvs: true }));
};
