import { invoke as tauriInvoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

import type {
  AppEvent,
  Command,
  CommandError,
  CommandReply,
  DraftSave,
  ErrorKind,
  LaunchInfo,
  ListQuery,
  ModifyAction,
  PinKind,
  Setting,
  SplitInfo,
} from "./types";

export const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
const BRIDGE = import.meta.env.DEV
  ? `http://${typeof location === "undefined" ? "127.0.0.1" : location.hostname}:1430`
  : "";

const pending = { invokes: 0, signIns: 0, timers: 0, queued: 0, rev: 0 };
const SIGN_INS = new Set<CommandName>(["add_account", "sign_in_again"]);

const KINDS: Record<ErrorKind, true> = {
  signInCancelled: true,
  draftGone: true,
  splitRule: true,
  other: true,
};
const isKind = (kind: unknown): kind is ErrorKind =>
  typeof kind === "string" && Object.hasOwn(KINDS, kind);

export class CommandFailed extends Error {
  readonly kind: ErrorKind;
  readonly split: number | null;

  constructor({ kind, message, split }: CommandError) {
    super(message);
    this.kind = kind;
    this.split = split;
  }
}

class TransientError extends Error {}

function commandFailed(body: unknown): CommandFailed | null {
  if (typeof body !== "object" || body === null) return null;
  if (!("kind" in body) || !("message" in body)) return null;
  const { kind, message } = body;
  const split = "split" in body && typeof body.split === "number" ? body.split : null;
  if (!isKind(kind) || typeof message !== "string") return null;
  return new CommandFailed({ kind, message, split });
}

export const failedWith = (e: unknown, kind: ErrorKind): boolean =>
  e instanceof CommandFailed && e.kind === kind;

export const errorText = (e: unknown): string => (e instanceof Error ? e.message : String(e));

type CommandName = Command["command"];
type ArgsOf<K extends CommandName> = Extract<Command, { command: K }>["args"];
type ReplyOf<K extends CommandName> = Extract<CommandReply, { command: K }>["reply"];

export async function invoke<K extends CommandName>(
  command: K,
  args: ArgsOf<K>,
): Promise<ReplyOf<K>> {
  if (inTauri) {
    return tauriInvoke<ReplyOf<K>>(command, args).catch((e: unknown) => {
      throw commandFailed(e) ?? (e instanceof Error ? e : new Error(errorText(e)));
    });
  }
  const kind = SIGN_INS.has(command) ? "signIns" : "invokes";
  pending[kind]++;
  try {
    let r: Response;
    try {
      r = await fetch(`${BRIDGE}/invoke/${command}`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify(args),
      });
    } catch (e: unknown) {
      throw new TransientError(errorText(e));
    }
    const body: unknown = await r.json();
    const failed = r.status === 400 ? commandFailed(body) : null;
    if (failed) throw failed;
    if (r.status >= 500) throw new TransientError(typeof body === "string" ? body : "unavailable");
    if (!r.ok) throw new Error(typeof body === "string" ? body : JSON.stringify(body));
    // oxlint-disable-next-line typescript/no-unsafe-type-assertion -- the debug bridge answers with this command's reply, serialized by Rust
    return body as ReplyOf<K>;
  } finally {
    pending[kind]--;
  }
}

export function later(fn: () => void, ms: number): () => void {
  let live = true;
  pending.timers++;
  const end = () => {
    if (live) pending.timers--;
    live = false;
  };
  const t = setTimeout(() => {
    end();
    fn();
  }, ms);
  return () => {
    clearTimeout(t);
    end();
  };
}

export const pendingWork = () => ({ ...pending });

export function bumpRev(rev: number) {
  if (rev > pending.rev) pending.rev = rev;
}

export let launch: LaunchInfo = { rev: 0, debug: false, maxAttachmentBytes: Infinity };

type QueuedOp = {
  run: () => Promise<void>;
};

const queue: QueuedOp[] = [];
let draining = false;
let retryMs = 0;
const drainWaiters: (() => void)[] = [];

function notifyDrained() {
  if (draining || queue.length > 0) return;
  for (const w of drainWaiters.splice(0)) w();
}

function drainNext(): void {
  const next = queue[0];
  if (!next) {
    draining = false;
    notifyDrained();
    return;
  }
  void next.run().finally(() => {
    queue.shift();
    pending.queued--;
    drainNext();
  });
}

function drain() {
  if (draining) return;
  draining = true;
  drainNext();
}

let onMutationError: ((message: string) => void) | null = null;

export function setMutationErrorHandler(handler: (message: string) => void): void {
  onMutationError = handler;
}

export type MutateCallbacks<R> = {
  onOk?: (result: R) => void;
  onErr?: (err: CommandFailed) => void;
  silent?: boolean;
};

export function mutate<K extends CommandName>(
  command: K,
  args: ArgsOf<K>,
  cb: MutateCallbacks<ReplyOf<K>> = {},
): Promise<void> {
  pending.queued++;
  const attempt = async (): Promise<void> => {
    try {
      const res = await invoke(command, args);
      retryMs = 0;
      cb.onOk?.(res);
    } catch (e: unknown) {
      if (e instanceof TransientError) {
        console.warn(`${command} failed; sending again`, e);
        retryMs = Math.min(Math.max(retryMs * 2, 100), 5000);
        await new Promise((r) => setTimeout(r, retryMs));
        await attempt();
        return;
      }
      const err =
        e instanceof CommandFailed
          ? e
          : new CommandFailed({ kind: "other", message: errorText(e), split: null });
      if (!(e instanceof CommandFailed)) console.warn(`${command} failed`, e);
      if (cb.onErr) cb.onErr(err);
      else if (!cb.silent) onMutationError?.(err.message);
    }
  };
  return new Promise<void>((resolve) => {
    queue.push({
      run: () => attempt().then(resolve),
    });
    drain();
  });
}

export function whenCommitted(timeoutMs: number): Promise<void> {
  if (!draining && queue.length === 0) return Promise.resolve();
  return new Promise((resolve) => {
    const done = () => {
      clearTimeout(timer);
      const i = drainWaiters.indexOf(done);
      if (i >= 0) drainWaiters.splice(i, 1);
      resolve();
    };
    drainWaiters.push(done);
    const timer = setTimeout(() => {
      console.warn(`mutations still pending after ${timeoutMs} ms; going on`);
      done();
    }, timeoutMs);
  });
}

type EventName = AppEvent["event"];
type PayloadOf<K extends EventName> =
  Extract<AppEvent, { event: K }> extends { payload: infer P } ? P : null;

type EventHandler = (payload: unknown) => void;
const handlers = new Map<string, EventHandler[]>();
const tauriListenerReady: Promise<unknown>[] = [];
let events: EventSource | null = null;

function listenWeb(source: EventSource, name: string) {
  source.addEventListener(name, (e: MessageEvent<string>) => {
    const payload: unknown = JSON.parse(e.data);
    for (const h of handlers.get(name) ?? []) h(payload);
  });
}

export function onEvent<K extends EventName>(
  name: K,
  handler: (payload: PayloadOf<K>) => void,
): void {
  if (inTauri) {
    tauriListenerReady.push(listen<PayloadOf<K>>(name, (e) => handler(e.payload)));
    return;
  }
  // oxlint-disable-next-line typescript/no-unsafe-type-assertion -- the payload is this event's type, serialized by Rust
  const untyped = (payload: unknown) => handler(payload as PayloadOf<K>);
  const have = handlers.get(name);
  if (have) have.push(untyped);
  else {
    handlers.set(name, [untyped]);
    if (events) listenWeb(events, name);
  }
}

export async function connect(): Promise<LaunchInfo> {
  if (inTauri) {
    await Promise.all(tauriListenerReady);
  } else {
    const source = new EventSource(`${BRIDGE}/events`);
    events = source;
    for (const name of handlers.keys()) listenWeb(source, name);
    await new Promise<void>((resolve) => {
      source.addEventListener("open", () => resolve(), { once: true });
    });
    source.addEventListener("open", () => location.reload());
  }
  launch = await invoke("connect", {});
  bumpRev(launch.rev);
  return launch;
}

export const getAppState = () => invoke("get_app_state", {});
export const getAccountSummary = (account: number) => invoke("get_account_summary", { account });
export const getList = (key: ListQuery) => invoke("get_list", { key });
export const watchListing = (key: ListQuery) => invoke("watch_listing", { key });
export const unwatchListing = (key: ListQuery) => invoke("unwatch_listing", { key });
export const moreResults = (key: ListQuery) => invoke("more_results", { key });
export const getConversation = (thread: number, trashMode: boolean, open: boolean) =>
  invoke("get_conversation", { thread, trashMode, open });
export const closeConversation = (thread: number, open: boolean) =>
  invoke("close_conversation", { thread, open });
export const openDraft = (draft: string) => invoke("open_draft", { draft });
export const getDraft = (draft: string) => invoke("get_draft", { draft });
export const fetchRows = (drafts: boolean, keys: string[]) =>
  invoke("fetch_rows", { drafts, keys });
export const getBodies = (ids: number[]) => invoke("get_bodies", { ids });
export const autocomplete = (account: number, query: string) =>
  invoke("autocomplete", { account, query });
export const addAccount = () => invoke("add_account", {});
export const signInAgain = (account: number) => invoke("sign_in_again", { account });
export const openAttachment = (attachment: number) => invoke("open_attachment", { attachment });
export const quitNow = () => invoke("quit_now", {});
export const openUrlInCore = (url: string) => invoke("open_url", { url });
export const unsubscribeFrom = (account: number, thread: number) =>
  invoke("unsubscribe", { account, thread });
export const senderThreads = (account: number, thread: number) =>
  invoke("sender_threads", { account, thread });
export const blockSender = (account: number, thread: number, domain: boolean) =>
  invoke("block", { account, thread, domain });
export const blockedSenders = (account: number) => invoke("blocked_senders", { account });
export const unblockSender = (account: number, id: string) => invoke("unblock", { account, id });
export const perfReport = (action: string, ms: number, budget: number) =>
  invoke("perf_report", { action, ms, budget });
export const snoozeOptions = (text: string) => invoke("snooze_options", { text });
export const addAttachment = (draft: string, filename: string, mimeType: string, data: string) =>
  invoke("add_attachment", { draft, filename, mimeType, data });

export const queueSaveDraft = (draft: string, save: DraftSave) =>
  mutate("save_draft", { draft, save });
export const queueCloseComposer = (draft: string) => mutate("close_composer", { draft });
export const queueCloseToast = (outbox: number) =>
  mutate("close_toast", { outbox }, { silent: true });
export const queueAckNotice = (notice: number) =>
  mutate("ack_notice", { notice }, { silent: true });
export const queueSetSetting = (setting: Setting) => mutate("set_setting", { setting });
export const queueSaveSplits = (
  account: number,
  splits: SplitInfo[],
  deleted: number[],
  cb: MutateCallbacks<null>,
) => mutate("save_splits", { account, splits, deleted }, cb);
export const queueRemoveAccount = (account: number) => mutate("remove_account", { account });
export const queuePinSplit = (
  account: number,
  kind: PinKind,
  value: string,
  split: number,
  cb?: MutateCallbacks<number>,
) => mutate("pin_split", { account, kind, value, split }, cb);
export const queueModify = (action: ModifyAction, cb?: MutateCallbacks<number | null>) =>
  mutate("modify_threads", { action }, cb);
export const queueCreateLabel = (
  account: number,
  id: string,
  name: string,
  apply: ModifyAction | null,
  cb?: MutateCallbacks<number | null>,
) => mutate("create_label", { account, id, name, apply }, cb);
export const queueUndo = (account: number, entry: number | null, cb?: MutateCallbacks<boolean>) =>
  mutate("undo", { account, entry }, cb);
export const queueSendDraft = (draft: string, cb?: MutateCallbacks<number>) =>
  mutate("send_draft", { draft }, cb);
export const queueDiscardDraft = (draft: string, cb?: MutateCallbacks<null>) =>
  mutate("discard_draft", { draft }, cb);
