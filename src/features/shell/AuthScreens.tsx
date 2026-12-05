import {
  startAddAccount,
  startSignInAgain,
  useAddAccountStatus,
  useSignInAgainStatus,
  type SignInStatus,
} from "../../state/auth";

function StatusView({ busy, error }: SignInStatus) {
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
  const status = useAddAccountStatus();
  return (
    <div
      data-tauri-drag-region
      className="flex h-full flex-col items-center justify-center gap-4 bg-surface"
    >
      <div className="text-subject font-semibold">Supermonkey</div>
      <div className="text-row text-text-2">A fast, keyboard-first client for Gmail.</div>
      <button
        className="mt-2 rounded-md bg-accent px-4 py-2 text-row font-medium text-inverse"
        onClick={startAddAccount}
      >
        Add a Gmail account
      </button>
      <StatusView {...status} />
    </div>
  );
}

export function SignInAgain({ account, email }: { account: number; email: string }) {
  const status = useSignInAgainStatus(account);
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
      <StatusView {...status} />
    </div>
  );
}
