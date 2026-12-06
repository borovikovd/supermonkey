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
import type { ListRow, ModifyAction, ModifyKind, PinKind } from "../api/types";
import { moveOn, openPalette } from "./navigation";
import { useChrome } from "../state/chrome";
import { runCreateLabel, runModify, runPinSplit, runUndo } from "../state/mutations";
import { putRows, undoTarget, useQueries, viewLabel } from "../state/queries";
import { currentRows, currentView, visibleIds } from "../state/selectors";
import { reportSignIn } from "../state/auth";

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

export function modify(
  kind: ModifyKind,
  add: string[],
  remove: string[],
  opts: {
    snooze?: ModifyAction["snooze"];
    account?: number;
    threads?: number[];
    bound?: number[];
  } = {},
) {
  const c = useChrome.getState();
  const account = opts.account ?? c.account;
  if (account === null) return;
  const threads = opts.threads ?? targets(opts.bound);
  if (threads.length === 0) return;
  runModify({
    account,
    kind,
    threads,
    add,
    remove,
    snooze: opts.snooze ?? null,
    undoable: true,
  });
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
  modify("done", [], ["INBOX", "UNREAD"], bound ? { bound } : {});
};

export const returnToInbox = (bound?: number[]) =>
  withRows(({ account, threads }, all) => {
    const rows = threads.map((t) => all[String(t)]);
    const remove = ["TRASH", "SPAM"].filter((l) => rows.some((r) => r?.labels.includes(l)));
    const snoozed = rows.some((r) => r?.snoozeUntil != null);
    modify("returnToInbox", ["INBOX"], remove, {
      account,
      threads,
      snooze: snoozed ? { kind: "clear" } : null,
    });
  }, bound);

export const trash = (bound?: number[]) => {
  if (currentView()?.kind === "trash") return;
  modify("trash", ["TRASH"], ["INBOX", "SPAM"], bound ? { bound } : {});
};

export const spam = (bound?: number[]) => {
  if (currentView()?.kind === "spam") return;
  modify("spam", ["SPAM"], ["INBOX", "TRASH"], bound ? { bound } : {});
};

export const snooze = (at: number, bound?: number[]) =>
  modify("snooze", [], ["INBOX"], { snooze: { kind: "set", at }, ...(bound ? { bound } : {}) });

const allHave = (threads: number[], rows: Record<string, ListRow>, field: "starred" | "unread") =>
  threads.every((id) => rows[String(id)]?.[field]);

export const toggleStar = (bound?: number[]) =>
  withRows((acting, rows) => {
    if (allHave(acting.threads, rows, "starred")) modify("unstar", [], ["STARRED"], acting);
    else modify("star", ["STARRED"], [], acting);
  }, bound);

export const toggleRead = (bound?: number[]) =>
  withRows((acting, rows) => {
    if (allHave(acting.threads, rows, "unread")) modify("read", [], ["UNREAD"], acting);
    else modify("unread", ["UNREAD"], [], acting);
  }, bound);

export const allLabeled = (rows: readonly (ListRow | undefined)[], label: string) =>
  rows.length > 0 && rows.every((row) => row?.labels.includes(label));

export function applyLabel(labelId: string, bound?: number[]) {
  withRows((acting, rows) => {
    const all = allLabeled(
      acting.threads.map((id) => rows[String(id)]),
      labelId,
    );
    if (all) modify("removeLabel", [], [labelId], acting);
    else modify("label", [labelId], [], acting);
  }, bound);
}

export function createAndApplyLabel(account: number, name: string, bound: number[]) {
  const id = `local-${crypto.randomUUID()}`;
  const threads = stillShown(bound);
  runCreateLabel(
    account,
    id,
    name,
    threads.length === 0
      ? null
      : {
          account,
          kind: "label",
          threads,
          add: [id],
          remove: [],
          snooze: null,
          undoable: true,
        },
  );
}

export function pinSplit(account: number, kind: PinKind, value: string, split: number) {
  runPinSplit(account, kind, value, split);
}

export function removeViewLabel(bound?: number[]) {
  const view = currentView();
  const label = view && view.kind !== "sent" ? viewLabel(view) : null;
  if (!label) return;
  modify("removeLabel", [], [label], bound ? { bound } : {});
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
    if (then === "done") modify("done", [], ["INBOX", "UNREAD"], { account, threads });
    else modify("trash", ["TRASH"], ["INBOX", "SPAM"], { account, threads });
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
  if (asSpam) modify("spam", ["SPAM"], ["INBOX", "TRASH"], { account, threads: [thread] });
  try {
    const r = await blockSender(account, thread, domain);
    if (r.kind === "needsPermission") {
      toast("Blocking needs one more Google permission", {
        action: { label: "Sign in again", onClick: () => reportSignIn(signInAgain(account)) },
      });
      return;
    }
    if (!asSpam) modify("trash", ["TRASH"], ["INBOX", "SPAM"], { account, threads: [thread] });
    toast(`Blocked ${r.from}`);
  } catch (err: unknown) {
    toast.error(`Couldn't block: ${errorText(err)}`);
  }
}
