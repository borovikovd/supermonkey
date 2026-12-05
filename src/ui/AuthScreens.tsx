import { toast } from "sonner";
import { create } from "zustand";

import { addAccount, errorText, failedWith, signInAgain } from "../ipc/client";
import { useChrome } from "../store/chrome";

const failure = (e: unknown): string | null =>
  failedWith(e, "signInCancelled") ? null : errorText(e);

export function reportSignIn(signIn: Promise<unknown>) {
  signIn.catch((e: unknown) => {
    const message = failure(e);
    if (message !== null) toast.error(message);
  });
}

type Status = { busy: boolean; error: string | null };

const IDLE: Status = { busy: false, error: null };
const useStatus = create<Record<string, Status>>(() => ({}));
const attempts = new Map<string, number>();

function startSignIn(key: string, run: () => Promise<unknown>) {
  const mine = (attempts.get(key) ?? 0) + 1;
  attempts.set(key, mine);
  const latest = () => attempts.get(key) === mine;
  useStatus.setState({ [key]: { busy: true, error: null } });
  run()
    .catch((e: unknown) => {
      if (latest())
        useStatus.setState((s) => ({ [key]: { ...(s[key] ?? IDLE), error: failure(e) } }));
    })
    .finally(() => {
      if (latest()) useStatus.setState((s) => ({ [key]: { ...(s[key] ?? IDLE), busy: false } }));
    });
}

const againKey = (account: number) => `again-${account}`;

export const startSignInAgain = (account: number) =>
  startSignIn(againKey(account), () => signInAgain(account));

export function signInAgainOnScreen() {
  const { account } = useChrome.getState();
  if (account !== null) startSignInAgain(account);
}

function SignInStatus({ busy, error }: Status) {
  return (
    <>
      {busy && (
        <div className="text-row text-text-2">
          Waiting for Google in your browser… Click again to start over.
        </div>
      )}
      {error && <div className="max-w-md text-center text-row text-danger">{error}</div>}
    </>
  );
}

export function FirstRun() {
  const status = useStatus((s) => s.add ?? IDLE);
  return (
    <div
      data-tauri-drag-region
      className="flex h-full flex-col items-center justify-center gap-4 bg-surface"
    >
      <div className="text-subject font-semibold">Supermonkey</div>
      <div className="text-row text-text-2">A fast, keyboard-first client for Gmail.</div>
      <button
        className="mt-2 rounded-md bg-accent px-4 py-2 text-row font-medium text-inverse"
        onClick={() => startSignIn("add", addAccount)}
      >
        Add a Gmail account
      </button>
      <SignInStatus {...status} />
    </div>
  );
}

export function SignInAgain({ account, email }: { account: number; email: string }) {
  const status = useStatus((s) => s[againKey(account)] ?? IDLE);
  return (
    <div className="flex h-full flex-col items-center justify-center gap-4 px-8 text-center">
      <div className="text-subject">Sign in again</div>
      <div className="max-w-md text-row text-text-2">
        You&apos;re signed out of <span className="text-text">{email}</span>. Sign in to see and
        sync its mail. Anything you sent or changed meanwhile goes out once you are back.
      </div>
      <button
        className="mt-2 rounded-md bg-accent px-4 py-2 text-row font-medium text-inverse"
        onClick={() => startSignInAgain(account)}
      >
        Sign in with Google
      </button>
      <SignInStatus {...status} />
    </div>
  );
}
