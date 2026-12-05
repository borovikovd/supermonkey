import { createRoot } from "react-dom/client";
import { toast } from "sonner";

import "./theme.css";
import { App } from "./App";
import { closeComposers, closeGoneReplies } from "./commands/compose-session";
import {
  inTauri,
  onEvent,
  pendingWork,
  quitNow,
  setMutationErrorHandler,
  whenCommitted,
} from "./api/client";
import { installKeys } from "./commands/dispatch";
import { openNotification, trackFocus } from "./commands/navigation";
import { useChrome } from "./state/chrome";
import { startSession, useQueries } from "./state/queries";

if (import.meta.env.DEV || !inTauri)
  Object.assign(window, { __sm: { useChrome, useQueries, pending: pendingWork } });

setMutationErrorHandler((msg) => toast.error(msg));
installKeys();
trackFocus();
closeGoneReplies();

onEvent("notification-open", ({ account, thread }) => openNotification(account, thread));

const QUIT_WAIT_MS = 5_000;

onEvent("quit-requested", () => {
  const start = Date.now();
  const bound = new Promise<void>((resolve) => setTimeout(resolve, QUIT_WAIT_MS));
  void Promise.race([closeComposers(), bound])
    .catch(() => {})
    .then(() => whenCommitted(Math.max(0, QUIT_WAIT_MS - (Date.now() - start))))
    .catch(() => {})
    .finally(() => {
      void quitNow().catch(() => {});
    });
});

void startSession();

const root = document.querySelector("#root");
if (!root) throw new Error("index.html has no #root element");
createRoot(root).render(<App />);
