import { useEffect, useMemo, useRef } from "react";
import { toast } from "sonner";

import { isSendNotice, notSent, undoSend } from "../../commands/compose-start";
import { queueAckNotice, queueCloseToast } from "../../api/client";
import type { Notice, OutboxRow } from "../../api/types";
import { useQueries } from "../../state/queries";

type AccountNotice = { account: number; notice: Notice };

function useSummaries(): { outbox: OutboxRow[]; notices: AccountNotice[] } {
  const accounts = useQueries((s) => s.accounts);
  return useMemo(() => {
    const outbox: OutboxRow[] = [];
    const notices: AccountNotice[] = [];
    for (const summary of Object.values(accounts)) {
      const account = summary.account.id;
      outbox.push(...summary.outbox);
      for (const notice of summary.notices) notices.push({ account, notice });
    }
    return { outbox, notices };
  }, [accounts]);
}

function sendLabel(r: OutboxRow): string {
  if (r.state === "sent") return "Sent";
  if (r.delayed) return "Email delayed";
  return r.undoRequested ? "Undoing…" : "Sending…";
}

export function SendToasts() {
  const { outbox, notices } = useSummaries();
  const closing = useRef(new Map<number, ReturnType<typeof setTimeout>>());
  const closedSent = useRef(new Set<number>());
  const shown = useRef(new Set<number>());
  const open = useRef(new Set<number>());

  useEffect(
    () => () => {
      for (const timer of closing.current.values()) clearTimeout(timer);
      closing.current.clear();
    },
    [],
  );

  useEffect(() => {
    const cancelTimer = (id: number) => {
      const timer = closing.current.get(id);
      if (timer !== undefined) {
        clearTimeout(timer);
        closing.current.delete(id);
      }
    };
    const sendClose = (id: number) => {
      cancelTimer(id);
      if (closedSent.current.has(id)) return;
      closedSent.current.add(id);
      void queueCloseToast(id);
    };
    const live = new Set(outbox.map((r) => r.id));
    for (const r of outbox) {
      if (r.toastClosed) {
        cancelTimer(r.id);
        toast.dismiss(`send-${r.id}`);
        open.current.delete(r.id);
        continue;
      }
      open.current.add(r.id);
      toast(sendLabel(r), {
        id: `send-${r.id}`,
        duration: Infinity,
        description: r.subject || undefined,
        action:
          r.undoEntry !== null && !r.undoRequested
            ? {
                label: "Undo",
                onClick: (e) => {
                  e.preventDefault();
                  undoSend(r);
                },
              }
            : undefined,
        onDismiss: () => sendClose(r.id),
      });
      if (r.state === "sent" && !closing.current.has(r.id) && !closedSent.current.has(r.id)) {
        const timer = setTimeout(() => {
          closing.current.delete(r.id);
          toast.dismiss(`send-${r.id}`);
          sendClose(r.id);
        }, 4000);
        closing.current.set(r.id, timer);
      }
    }
    for (const id of open.current) {
      if (!live.has(id)) {
        open.current.delete(id);
        toast.dismiss(`send-${id}`);
      }
    }
    for (const id of closing.current.keys()) {
      if (!live.has(id)) cancelTimer(id);
    }
    for (const id of closedSent.current) {
      if (!live.has(id)) closedSent.current.delete(id);
    }
  }, [outbox]);

  useEffect(() => {
    for (const { account, notice: n } of notices) {
      if (!isSendNotice(n) || !n.draft || shown.current.has(n.id)) continue;
      shown.current.add(n.id);
      notSent(account, n.draft, n.thread, n.kind === "sendFailed" ? n.message : null);
      void queueAckNotice(n.id);
    }
  }, [notices]);

  useEffect(() => {
    for (const { notice: n } of notices) {
      if (isSendNotice(n) || shown.current.has(n.id)) continue;
      shown.current.add(n.id);
      if (n.kind === "rejected") toast.error(n.message);
      else toast(n.message);
      void queueAckNotice(n.id);
    }
  }, [notices]);

  return null;
}
