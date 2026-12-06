import { toast } from "sonner";

import { reopenDraft, undoSend } from "./compose-start";
import {
  blockSender,
  errorText,
  fetchRows,
  senderThreads,
  signInAgain,
  unsubscribeFrom,
} from "../api/client";
import type { ListRow } from "../api/types";
import { moveOn, openPalette } from "./navigation";
import { useChrome } from "../state/chrome";
import { runCreateLabel, runPinSplit, runThreadAction, runUndo } from "../state/mutations";
import type { ThreadCommand } from "../state/optimistic";
import { putRows, undoTarget, useQueries } from "../state/queries";
import { currentRows, currentView, visibleIds } from "../state/selectors";
import { canRemoveFromView } from "../state/views";
import { reportSignIn } from "../state/auth";

export { runPinSplit as pinSplit };

export function targetsOf(
  open: number | null,
  selection: readonly string[],
  highlight: string | null,
  shown: ReadonlySet<string>,
  drafts: boolean,
): number[] {
  if (open !== null) return [open];
  const selected = selection.filter((k) => shown.has(k));
  if (selected.length > 0) return selected.map(Number).filter((n) => !Number.isNaN(n));
  if (highlight !== null && shown.has(highlight) && !drafts) {
    const n = Number(highlight);
    return Number.isNaN(n) ? [] : [n];
  }
  return [];
}

export function stillShown(threads: number[]): number[] {
  const cur = useChrome.getState().current();
  if (!cur) return [];
  const { screen } = cur;
  if (screen.kind === "conversation") return threads.filter((t) => t === screen.thread);
  const shown = new Set(visibleIds());
  return threads.filter((t) => shown.has(String(t)));
}

export function targets(bound?: number[]): number[] {
  if (bound !== undefined) return stillShown(bound);
  const c = useChrome.getState();
  const cur = c.current();
  if (!cur) return [];
  return targetsOf(
    cur.screen.kind === "conversation" ? cur.screen.thread : null,
    c.selection,
    cur.highlight,
    new Set(visibleIds()),
    currentView()?.kind === "drafts",
  );
}

function act(
  build: (account: number, threads: number[]) => ThreadCommand,
  opts: { account?: number; threads?: number[]; bound?: number[] } = {},
) {
  const c = useChrome.getState();
  const account = opts.account ?? c.account;
  if (account === null) return;
  const threads = opts.threads ?? targets(opts.bound);
  if (threads.length === 0) return;
  runThreadAction(build(account, threads));
  if (account !== c.account) return;
  c.setSelection([]);
  moveOn(threads);
}

type Acting = { account: number; threads: number[] };

function withRows(
  resolve: (acting: Acting, rows: Record<string, ListRow>) => void,
  bound?: number[],
) {
  const { account } = useChrome.getState();
  const threads = targets(bound);
  if (account === null || threads.length === 0) return;
  const rows = currentRows();
  const missing = threads.map(String).filter((k) => !rows[k]);
  if (missing.length === 0) {
    resolve({ account, threads }, rows);
    return;
  }
  fetchRows(false, missing)
    .then((fetched) => {
      putRows(fetched);
      resolve({ account, threads }, currentRows());
    })
    .catch((err: unknown) => {
      toast.error(`Couldn't read the selected conversations: ${errorText(err)}`);
    });
}

export const markDone = (bound?: number[]) => {
  if (currentView()?.kind === "done") return;
  act(
    (account, threads) => ({ command: "mark_done", args: { account, threads } }),
    bound ? { bound } : {},
  );
};

export const returnToInbox = (bound?: number[]) =>
  act(
    (account, threads) => ({ command: "return_to_inbox", args: { account, threads } }),
    bound ? { bound } : {},
  );

export const trash = (bound?: number[]) => {
  if (currentView()?.kind === "trash") return;
  act(
    (account, threads) => ({ command: "trash_threads", args: { account, threads } }),
    bound ? { bound } : {},
  );
};

export const spam = (bound?: number[]) => {
  if (currentView()?.kind === "spam") return;
  act(
    (account, threads) => ({ command: "spam_threads", args: { account, threads } }),
    bound ? { bound } : {},
  );
};

export const snooze = (until: number, bound?: number[]) =>
  act(
    (account, threads) => ({ command: "snooze_threads", args: { account, threads, until } }),
    bound ? { bound } : {},
  );

const allHave = (threads: number[], rows: Record<string, ListRow>, field: "starred" | "unread") =>
  threads.every((id) => rows[String(id)]?.[field]);

export const toggleStar = (bound?: number[]) =>
  withRows((acting, rows) => {
    const command = allHave(acting.threads, rows, "starred") ? "unstar_threads" : "star_threads";
    act((account, threads) => ({ command, args: { account, threads } }), acting);
  }, bound);

export const toggleRead = (bound?: number[]) =>
  withRows((acting, rows) => {
    const command = allHave(acting.threads, rows, "unread") ? "mark_read" : "mark_unread";
    act((account, threads) => ({ command, args: { account, threads } }), acting);
  }, bound);

export const allLabeled = (rows: readonly (ListRow | undefined)[], label: string) =>
  rows.length > 0 && rows.every((row) => row?.labels.includes(label));

export function applyLabel(label: string, bound?: number[]) {
  withRows((acting, rows) => {
    const command = allLabeled(
      acting.threads.map((id) => rows[String(id)]),
      label,
    )
      ? "remove_label"
      : "add_label";
    act((account, threads) => ({ command, args: { account, threads, label } }), acting);
  }, bound);
}

export function createAndApplyLabel(account: number, name: string, bound: number[]) {
  runCreateLabel(account, `local-${crypto.randomUUID()}`, name, stillShown(bound));
}

export function removeViewLabel(bound?: number[]) {
  const view = currentView();
  if (!view || !canRemoveFromView(view)) return;
  act(
    (account, threads) => ({ command: "remove_from_view", args: { account, threads, view } }),
    bound ? { bound } : {},
  );
}

export function undo() {
  const c = useChrome.getState();
  if (c.account === null) return;
  const s = useQueries.getState();
  const entry = undoTarget(s, c.account);
  if (entry === null) return;
  const summary = s.accounts[c.account];
  const outbox = summary?.undo.find((u) => u.id === entry)?.outbox;
  const row = outbox == null ? undefined : summary?.outbox.find((o) => o.id === outbox);
  if (row) {
    undoSend(row);
    return;
  }
  const pendingSend = s.pending.find(
    (p) => p.kind === "sendDraft" && (p.id === entry || p.realUndoId === entry),
  );
  runUndo(c.account, entry > 0 ? entry : null, {
    onOk: (reopen) => {
      if (reopen && pendingSend?.kind === "sendDraft") {
        reopenDraft(pendingSend.account, pendingSend.draft, pendingSend.thread);
      }
    },
  });
}

type UnsubscribeThen = "keep" | "done" | "trash";

export async function unsubscribe(then: UnsubscribeThen, bound?: number[]) {
  const account = useChrome.getState().account;
  const [thread] = targets(bound);
  if (account === null || thread === undefined) return;
  if (then !== "keep") {
    const same: number[] = await senderThreads(account, thread).catch((err: unknown) => {
      console.warn("conversations from the same sender", err);
      return [];
    });
    const threads = same.includes(thread) ? same : [thread, ...same];
    const command = then === "done" ? "mark_done" : "trash_threads";
    act((acct, ids) => ({ command, args: { account: acct, threads: ids } }), { account, threads });
  }
  try {
    const r = await unsubscribeFrom(account, thread);
    if (r.kind === "noLink") {
      toast("No unsubscribe link in this email", {
        action: {
          label: "Block sender",
          onClick: () => openPalette({ kind: "block", of: { account, thread } }),
        },
      });
    } else if (r.kind === "openedPage") toast(`Opened the unsubscribe page of ${r.sender}`);
    else toast(`Unsubscribed from ${r.sender}`);
  } catch (err: unknown) {
    toast.error(`Couldn't unsubscribe: ${errorText(err)}`);
  }
}

export async function block(thread: number, domain: boolean, asSpam = false) {
  const account = useChrome.getState().account;
  if (account === null) return;
  if (asSpam) {
    act((acct, ids) => ({ command: "spam_threads", args: { account: acct, threads: ids } }), {
      account,
      threads: [thread],
    });
  }
  try {
    const r = await blockSender(account, thread, domain);
    if (r.kind === "needsPermission") {
      toast("Blocking needs one more Google permission", {
        action: { label: "Sign in again", onClick: () => reportSignIn(signInAgain(account)) },
      });
      return;
    }
    if (!asSpam) {
      act((acct, ids) => ({ command: "trash_threads", args: { account: acct, threads: ids } }), {
        account,
        threads: [thread],
      });
    }
    toast(`Blocked ${r.from}`);
  } catch (err: unknown) {
    toast.error(`Couldn't block: ${errorText(err)}`);
  }
}
