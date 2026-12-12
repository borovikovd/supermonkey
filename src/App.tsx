import { useEffect, useRef } from "react";
import { Toaster } from "sonner";

import { Composer } from "./features/compose/Composer";
import { composerKind, useComposeState } from "./commands/compose-session";
import { followAccounts } from "./commands/navigation";
import { useChrome } from "./state/chrome";
import { useAppState, useNeedsSignin, useWatchAccount, useWatchList } from "./state/hooks";
import { listQuery } from "./state/queries";
import { FirstRun, SignInAgain } from "./features/shell/AuthScreens";
import { ConversationView } from "./features/conversation/ConversationView";
import { HintBar } from "./features/shell/HintBar";
import { ListView } from "./features/list/ListView";
import { clearBodyCache } from "./features/conversation/MessageFrame";
import { Palette } from "./features/overlays/Palette";
import { Prefetch } from "./features/conversation/Prefetch";
import { Rail } from "./features/shell/Rail";
import { Sheets } from "./features/overlays/Sheets";
import { SendToasts } from "./features/overlays/SendToasts";
import { SearchTips } from "./features/shell/SearchTips";
import { TopBar } from "./features/shell/TopBar";

function AccountSubs({ account }: { account: number }) {
  useWatchAccount(account);
  const where = useChrome((s) => s.perAccount[account]?.where ?? null);
  useWatchList(where ? listQuery(account, where) : null);
  return null;
}

export function App() {
  const app = useAppState();
  const account = useChrome((s) => s.account);
  const screen = useChrome((s) =>
    s.account === null ? null : (s.perAccount[s.account]?.screen ?? null),
  );
  const composer = useComposeState(composerKind);
  const composing = useComposeState((s) => (s.onScreen?.thread === null ? s.onScreen.draft : null));
  const signedOut = useNeedsSignin(account);
  const searchOpen = useChrome((s) => s.search !== null);

  const prevAccountIds = useRef<number[]>([]);
  useEffect(() => {
    if (!app) return;
    const ids = app.accounts.map((a) => a.id);
    if (prevAccountIds.current.some((id) => !ids.includes(id))) clearBodyCache();
    prevAccountIds.current = ids;
    followAccounts(ids);
  }, [app]);

  if (!app) return <div className="h-full bg-bg" />;
  if (app.accounts.length === 0) return <FirstRun />;

  return (
    <div className="flex h-full flex-col bg-surface text-text">
      {app.accounts.map((a) => (
        <AccountSubs key={a.id} account={a.id} />
      ))}
      <div data-tauri-drag-region className="h-titlebar shrink-0" />
      <div className="flex min-h-0 flex-1">
        <Rail accounts={app.accounts} />
        <div className="relative mr-2 mb-2 flex min-w-0 flex-1 flex-col overflow-hidden rounded-xl border border-border-2 bg-bg shadow-panel">
          {signedOut && composer === null ? (
            <main className="relative flex min-h-0 min-w-0 flex-1 flex-col">
              <SignInAgain
                account={account ?? 0}
                email={app.accounts.find((a) => a.id === account)?.email ?? ""}
              />
            </main>
          ) : (
            <>
              <TopBar />
              <main className="relative flex min-h-0 min-w-0 flex-1 flex-col">
                {composing !== null ? (
                  <div className="min-h-0 flex-1 overflow-y-auto">
                    <div className="mx-auto w-full max-w-compose min-w-content-min px-12 pt-2.75 pb-24">
                      <h1 className="mb-5 pl-10 text-subject">New Message</h1>
                      <Composer key={composing} draft={composing} inline={false} />
                    </div>
                  </div>
                ) : screen?.kind === "conversation" ? (
                  <ConversationView
                    key={`${screen.thread}:${screen.trashMode}`}
                    thread={screen.thread}
                    trashMode={screen.trashMode}
                  />
                ) : searchOpen ? (
                  <div className="flex min-h-0 flex-1">
                    <div className="flex min-w-0 flex-1 flex-col">
                      <ListView />
                    </div>
                    <SearchTips />
                  </div>
                ) : (
                  <ListView />
                )}
              </main>
            </>
          )}
          <HintBar />
        </div>
      </div>
      <Prefetch />
      <Palette />
      <Sheets />
      <SendToasts />
      <Toaster position="bottom-center" offset={28} toastOptions={{ className: "fade-in" }} />
    </div>
  );
}
