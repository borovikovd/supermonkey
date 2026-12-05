import { useEffect, useRef } from "react";
import { Toaster } from "sonner";

import { Composer } from "./compose/Composer";
import { composerKind, useComposeState } from "./compose/session";
import { followAccounts } from "./navigation";
import { useChrome } from "./store/chrome";
import { listKey } from "./store/current";
import { useAppState, useNeedsSignin, useSubscription } from "./store/hooks";
import { FirstRun, SignInAgain } from "./ui/AuthScreens";
import { ConversationView } from "./ui/ConversationView";
import { HintBar } from "./ui/HintBar";
import { ListView } from "./ui/ListView";
import { clearBodyCache } from "./ui/MessageFrame";
import { Palette } from "./ui/Palette";
import { Prefetch } from "./ui/Prefetch";
import { Rail } from "./ui/Rail";
import { Sheets } from "./ui/Sheets";
import { SendToasts } from "./ui/SendToasts";
import { SearchTips } from "./ui/SearchTips";
import { TopBar } from "./ui/TopBar";

function AccountSubs({ account }: { account: number }) {
  useSubscription({ type: "account", account });
  const where = useChrome((s) => s.perAccount[account]?.where ?? null);
  useSubscription(where ? listKey(account, where) : null);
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

  const prevAccountCount = useRef(0);
  useEffect(() => {
    if (!app) return;
    if (app.accounts.length < prevAccountCount.current) clearBodyCache();
    prevAccountCount.current = app.accounts.length;
    followAccounts(app.accounts.map((a) => a.id));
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
