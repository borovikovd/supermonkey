import { useState } from "react";

import { queueRemoveAccount, queueSetSetting, signInAgain } from "../../api/client";
import type { AccountInfo } from "../../api/types";
import { openSplitSettings } from "../../commands/navigation";
import { reportSignIn } from "../../state/auth";
import { useAppState, useSummary } from "../../state/queries";
import { Sheet, Toggle } from "./Sheet";

function AccountBlock({ a }: { a: AccountInfo }) {
  const summary = useSummary(a.id);
  const [confirm, setConfirm] = useState(false);
  const queued = summary?.queuedOps ?? 0;
  const sends = summary?.outbox.filter((o) => o.state !== "sent").length ?? 0;
  return (
    <div className="border-t border-border-2 py-3">
      <div className="mb-2 text-row font-semibold">{a.email}</div>
      <div className="flex items-center justify-between py-1 text-row">
        <span>Mute notifications</span>
        <Toggle
          label="Mute notifications"
          on={a.muted}
          onChange={(on) => void queueSetSetting({ setting: "muted", account: a.id, on })}
        />
      </div>
      <div className="flex flex-wrap gap-2 pt-2">
        <button
          className="rounded-md border border-border px-2 py-1 text-row hover:bg-fill-half"
          onClick={() => openSplitSettings(a.id)}
        >
          Split Inbox settings
        </button>
        {a.needsSignin && (
          <button
            className="rounded-md bg-accent px-2 py-1 text-row text-inverse"
            onClick={() => reportSignIn(signInAgain(a.id))}
          >
            Sign in again
          </button>
        )}
        {!confirm ? (
          <button
            className="rounded-md px-2 py-1 text-row text-danger hover:bg-fill-half"
            onClick={() => setConfirm(true)}
          >
            Remove account
          </button>
        ) : (
          <span className="flex items-center gap-2 text-row">
            <span className="text-danger">
              Remove {a.email}?
              {(queued > 0 || sends > 0) &&
                ` ${queued} queued actions and ${sends} sends will be lost.`}
            </span>
            <button
              className="rounded-md bg-danger px-2 py-1 text-inverse"
              onClick={() => void queueRemoveAccount(a.id)}
            >
              Remove
            </button>
            <button className="px-2 py-1 text-text-2" onClick={() => setConfirm(false)}>
              Cancel
            </button>
          </span>
        )}
      </div>
    </div>
  );
}

export function SettingsSheet() {
  const app = useAppState();
  if (!app) return null;
  return (
    <Sheet title="Settings">
      <div className="flex items-center justify-between py-2 text-row">
        <span>Load remote images</span>
        <Toggle
          label="Load remote images"
          on={app.settings.remoteImages}
          onChange={(on) => void queueSetSetting({ setting: "remoteImages", on })}
        />
      </div>
      {app.accounts.map((a) => (
        <AccountBlock key={a.id} a={a} />
      ))}
    </Sheet>
  );
}
