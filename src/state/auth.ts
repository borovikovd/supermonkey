import { toast } from "sonner";
import { create } from "zustand";

import { addAccount, errorText, failedWith, signInAgain } from "../api/client";
import { useChrome } from "./chrome";

export type SignInStatus = { busy: boolean; error: string | null };

const IDLE: SignInStatus = { busy: false, error: null };
const useStatus = create<Record<string, SignInStatus>>(() => ({}));
const attempts = new Map<string, number>();

const failure = (e: unknown): string | null =>
  failedWith(e, "signInCancelled") ? null : errorText(e);

export function reportSignIn(signIn: Promise<unknown>) {
  signIn.catch((e: unknown) => {
    const message = failure(e);
    if (message !== null) toast.error(message);
  });
}

function startSignIn(key: string, run: () => Promise<unknown>) {
  const mine = (attempts.get(key) ?? 0) + 1;
  attempts.set(key, mine);
  const latest = () => attempts.get(key) === mine;
  useStatus.setState({ [key]: { busy: true, error: null } });
  run()
    .catch((e: unknown) => {
      if (latest()) {
        useStatus.setState((s) => ({ [key]: { ...(s[key] ?? IDLE), error: failure(e) } }));
      }
    })
    .finally(() => {
      if (latest()) useStatus.setState((s) => ({ [key]: { ...(s[key] ?? IDLE), busy: false } }));
    });
}

const againKey = (account: number) => `again-${account}`;

export const startAddAccount = () => startSignIn("add", addAccount);

export const startSignInAgain = (account: number) =>
  startSignIn(againKey(account), () => signInAgain(account));

export function signInAgainOnScreen() {
  const { account } = useChrome.getState();
  if (account !== null) startSignInAgain(account);
}

export const useAddAccountStatus = (): SignInStatus => useStatus((s) => s.add ?? IDLE);

export const useSignInAgainStatus = (account: number): SignInStatus =>
  useStatus((s) => s[againKey(account)] ?? IDLE);
