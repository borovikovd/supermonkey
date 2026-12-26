import { Archive, Clock, File, Inbox, Send, Star } from "lucide-react";

import type { AccountInfo, View } from "../../api/types";
import type { CommandId } from "../../commands/table";
import { openSheet, switchAccount } from "../../commands/navigation";
import { useAppState, useCurrent, useQueuedOps } from "../../state/hooks";
import { CommandButton } from "../../components/CommandButton";
import { countLabel } from "../../components/format";

const VIEWS: { kind: View["kind"]; icon: typeof Inbox; command: CommandId }[] = [
  { kind: "inbox", icon: Inbox, command: "g-inbox" },
  { kind: "done", icon: Archive, command: "g-done" },
  { kind: "snoozed", icon: Clock, command: "g-snoozed" },
  { kind: "starred", icon: Star, command: "g-starred" },
  { kind: "sent", icon: Send, command: "g-sent" },
  { kind: "drafts", icon: File, command: "g-drafts" },
];

function ViewButton({
  command,
  active,
  children,
}: {
  command: CommandId;
  active: boolean;
  children: React.ReactNode;
}) {
  return (
    <CommandButton
      command={command}
      className={`flex h-8 w-8 items-center justify-center rounded-lg disabled:opacity-40 ${
        active ? "bg-bg text-text shadow-lift" : "text-text-2 hover:text-text"
      }`}
    >
      {children}
    </CommandButton>
  );
}

function status(a: AccountInfo, queuedOps: number, online: boolean): string {
  if (a.needsSignin) return " · Sign in again";
  if (a.syncStatus === "retrying") return " · Can't reach Gmail";
  if (a.syncStatus === "syncing") return " · Syncing…";
  if (online && queuedOps > 0) {
    return ` · Syncing ${queuedOps} ${queuedOps === 1 ? "change" : "changes"}…`;
  }
  return "";
}

function Avatar({ account }: { account: AccountInfo }) {
  const initial = (account.name || account.email).trim().charAt(0).toUpperCase();
  return (
    <span
      className="flex items-center justify-center rounded-full text-hint font-semibold"
      style={{ width: 24, height: 24, background: `${account.hue}26`, color: account.hue }}
    >
      {initial}
    </span>
  );
}

function AccountButton({
  a,
  index,
  active,
  online,
}: {
  a: AccountInfo;
  index: number;
  active: boolean;
  online: boolean;
}) {
  const queuedOps = useQueuedOps(a.id);
  const syncing = a.syncStatus === "syncing" || (online && queuedOps > 0);
  return (
    <button
      title={`${a.email} (Ctrl+${index + 1})${status(a, queuedOps, online)}`}
      onClick={() => (active ? openSheet("settings") : switchAccount(a.id))}
      className={`relative rounded-full p-0.5 ${
        active ? "ring-avatar ring-accent" : "hover:ring-avatar hover:ring-border"
      }`}
    >
      <Avatar account={a} />
      {a.inboxUnread > 0 && (
        <span className="tabular absolute -top-1.5 left-1/2 ml-1 rounded-full bg-unread px-1 text-badge font-semibold text-inverse">
          {countLabel(a.inboxUnread)}
        </span>
      )}
      {a.needsSignin ? (
        <span
          data-marker="signin"
          className="absolute -right-0.5 -bottom-0.5 h-2 w-2 rounded-full bg-danger"
        />
      ) : a.syncStatus === "retrying" ? (
        <span
          data-marker="retrying"
          className="absolute -right-0.5 -bottom-0.5 h-2 w-2 rounded-full bg-text-3"
        />
      ) : (
        syncing && (
          <span
            data-marker="syncing"
            className="sync-fade absolute -right-0.5 -bottom-0.5 h-2 w-2 rounded-full bg-accent"
          />
        )
      )}
    </button>
  );
}

export function Rail({ accounts }: { accounts: AccountInfo[] }) {
  const { account, cur } = useCurrent();
  const online = useAppState()?.online ?? true;
  const active = cur?.where.kind === "view" ? cur.where.view.kind : null;
  return (
    <nav className="flex w-rail shrink-0 flex-col items-center pt-1 pb-4">
      <div className="flex flex-col items-center gap-1 rounded-2xl bg-fill/70 p-1">
        {VIEWS.map(({ kind, icon: Icon, command }) => (
          <ViewButton key={kind} command={command} active={active === kind}>
            <Icon size={16} strokeWidth={1.5} />
          </ViewButton>
        ))}
      </div>
      <div className="flex-1" />
      <div className="flex flex-col items-center gap-2">
        {accounts.map((a, i) => (
          <AccountButton key={a.id} a={a} index={i} active={a.id === account} online={online} />
        ))}
      </div>
    </nav>
  );
}
