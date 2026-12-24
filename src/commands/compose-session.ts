import { toast } from "sonner";

import {
  addAttachment,
  errorText,
  failedWith,
  later,
  launch,
  queueCloseComposer,
  queueSaveDraft,
  trackPending,
} from "../api/client";
import { isValidEmail } from "../api/email";
import type { Addr, DraftAttachment, DraftFields, DraftSave, DraftState } from "../api/types";
import { dom, useChrome } from "../state/chrome";
import {
  composeBlurred,
  composerOnScreen,
  emptyEdit,
  useCompose,
  type Attaching,
  type DraftEdit,
} from "../state/compose";
import { runDiscardDraft, runSendDraft } from "../state/mutations";
import {
  convKey,
  forgetDraft,
  isDraftWatched,
  trackDraftWrite,
  useQueries,
  watchDraft,
} from "../state/queries";
import { waitUntilQueries } from "../state/wait";

export type UpdateSave = Extract<DraftSave, { type: "update" }>;

export type ComposeField = "to" | "cc" | "bcc" | "subject" | "body";

export type ComposerUi = {
  draft: string;
  commitTyped: () => void;
  attach: () => void;
  focus: (field: ComposeField) => void;
  editorFocused: () => boolean;
  openLink: () => void;
  closeLink: () => boolean;
};

type DeferredAction = { done: Promise<void>; cancelled: boolean };

// Per-draft runtime handles live in one map so close/send/discard/upload races
// transition a single session record and prune cleanly once all async work settles.
type DraftSession = {
  phase: "active" | "gone";
  saveTimer: (() => void) | null;
  uploads: Set<Promise<boolean>>;
  deferred: DeferredAction | null;
};

const SAVE_DELAY = 500;

const sessions = new Map<string, DraftSession>();
let mounted: ComposerUi | null = null;
let attachSeq = 0;
// Generation counter: blurComposer() increments this so a rAF focus scheduled
// before Escape/blur becomes a no-op instead of stealing focus back.
let blurs = 0;

function ensureSession(draft: string): DraftSession {
  let s = sessions.get(draft);
  if (!s) {
    s = { phase: "active", saveTimer: null, uploads: new Set(), deferred: null };
    sessions.set(draft, s);
  }
  return s;
}

function pruneSession(draft: string) {
  const s = sessions.get(draft);
  if (!s || s.saveTimer !== null || s.uploads.size > 0 || s.deferred !== null) return;
  if (s.phase === "gone" && draft in useCompose.getState().drafts) return;
  sessions.delete(draft);
}

const isGone = (draft: string): boolean => sessions.get(draft)?.phase === "gone";

function markGone(draft: string) {
  ensureSession(draft).phase = "gone";
}

function withLoaded(typed: DraftFields, loaded: DraftFields): DraftFields {
  const ids = new Set(loaded.attachments.map((a) => a.id));
  return {
    from: typed.from ?? loaded.from,
    to: typed.to.length > 0 ? typed.to : loaded.to,
    cc: typed.cc.length > 0 ? typed.cc : loaded.cc,
    bcc: typed.bcc.length > 0 ? typed.bcc : loaded.bcc,
    subject: typed.subject || loaded.subject,
    bodyHtml: loaded.bodyHtml + typed.bodyHtml,
    attachments: [...loaded.attachments, ...typed.attachments.filter((a) => !ids.has(a.id))],
  };
}

export function registerComposer(ui: ComposerUi): () => void {
  mounted = ui;
  return () => {
    if (mounted === ui) mounted = null;
  };
}

export function mountedComposer(draft?: string): ComposerUi | null {
  return mounted && (draft === undefined || mounted.draft === draft) ? mounted : null;
}

export const typingInComposer = () => mounted !== null && !composeBlurred();

export function inOverlay(): boolean {
  const { palette, sheet } = useChrome.getState();
  const search = dom.searchInput;
  return (
    palette !== null || sheet !== null || (search !== null && document.activeElement === search)
  );
}

export function loadedDraft(draft: string): DraftState | null {
  return useQueries.getState().drafts[draft] ?? null;
}

function clearSaveTimer(draft: string) {
  const s = sessions.get(draft);
  if (!s?.saveTimer) return;
  s.saveTimer();
  s.saveTimer = null;
  pruneSession(draft);
}

function scheduleSave(draft: string) {
  const entry = useCompose.getState().drafts[draft];
  if (!entry?.loaded) return;
  clearSaveTimer(draft);
  const s = ensureSession(draft);
  s.saveTimer = later(() => {
    s.saveTimer = null;
    pruneSession(draft);
    const save = takePendingSave(draft, false);
    if (save) trackDraftWrite(draft, queueSaveDraft(draft, save));
  }, SAVE_DELAY);
}

function patchDraft(draft: string, fn: (cur: DraftEdit) => DraftEdit) {
  useCompose.setState((s) => {
    const cur = s.drafts[draft] ?? emptyEdit();
    return { drafts: { ...s.drafts, [draft]: fn(cur) } };
  });
}

function dropDraft(draft: string) {
  clearSaveTimer(draft);
  useCompose.setState((s) => {
    if (!(draft in s.drafts)) return s;
    const { [draft]: _, ...rest } = s.drafts;
    return { drafts: rest };
  });
  pruneSession(draft);
}

export function updateDraft(draft: string, patch: Partial<DraftFields>) {
  patchDraft(draft, (cur) => {
    const fields = { ...cur.fields, ...patch };
    const seen = new Set(cur.seenIds);
    for (const a of fields.attachments) seen.add(a.id);
    return { ...cur, fields, dirty: true, seenIds: [...seen] };
  });
  scheduleSave(draft);
}

export function setDraftFrom(from: Addr) {
  const draft = draftOnScreen();
  if (draft) updateDraft(draft, { from });
}

export function hydrateDraft(draft: string, state: DraftState) {
  const cur = useCompose.getState().drafts[draft];
  if (!cur) return;
  if (state.gone) {
    if (!cur.loaded) leaveGoneDraft(draft);
    return;
  }
  if (!cur.loaded) {
    const fields = withLoaded(cur.fields, state);
    const seen = new Set([...cur.seenIds, ...fields.attachments.map((a) => a.id)]);
    patchDraft(draft, (e) => ({
      ...e,
      fields,
      loaded: true,
      rev: state.rev,
      loadedBody: state.bodyHtml,
      seenIds: [...seen],
    }));
    if (cur.dirty) scheduleSave(draft);
    return;
  }
  // seenIds distinguishes attachments the UI intentionally removed from ones
  // added asynchronously by Rust (e.g. carried forward attachments arriving late).
  const seen = new Set(cur.seenIds);
  const added = state.attachments.filter((a) => !seen.has(a.id));
  if (added.length === 0 && cur.rev === state.rev) return;
  for (const a of added) seen.add(a.id);
  patchDraft(draft, (e) => ({
    ...e,
    rev: state.rev,
    seenIds: [...seen],
    fields:
      added.length > 0
        ? { ...e.fields, attachments: [...e.fields.attachments, ...added] }
        : e.fields,
  }));
}

function takePendingSave(draft: string, commit: boolean): UpdateSave | null {
  if (commit) mountedComposer(draft)?.commitTyped();
  const entry = useCompose.getState().drafts[draft];
  if (!entry?.dirty) return null;
  let save: UpdateSave = {
    type: "update",
    fields: entry.fields,
    seenAttachments: entry.seenIds,
  };
  if (!entry.loaded) {
    const first = loadedDraft(draft);
    if (!first || first.gone) return null;
    const fields = withLoaded(entry.fields, first);
    const seen = new Set([...entry.seenIds, ...fields.attachments.map((a) => a.id)]);
    save = { type: "update", fields, seenAttachments: [...seen] };
  }
  clearSaveTimer(draft);
  patchDraft(draft, (e) => ({ ...e, dirty: false }));
  return save;
}

async function readFile(file: File): Promise<string> {
  if (typeof FileReader !== "undefined") {
    return new Promise<string>((resolve, reject) => {
      const reader = new FileReader();
      reader.addEventListener(
        "load",
        () => {
          const result = typeof reader.result === "string" ? reader.result : "";
          const comma = result.indexOf(",");
          resolve(comma === -1 ? "" : result.slice(comma + 1));
        },
        { once: true },
      );
      reader.addEventListener(
        "error",
        () => reject(reader.error ?? new Error("Couldn't read file")),
        { once: true },
      );
      reader.readAsDataURL(file);
    });
  }
  const bytes = new Uint8Array(await file.arrayBuffer());
  let binary = "";
  for (let i = 0; i < bytes.length; i += 0x8000) {
    binary += String.fromCodePoint(...bytes.subarray(i, i + 0x8000));
  }
  return btoa(binary);
}

function setAttaching(draft: string, change: (files: Attaching[]) => Attaching[]) {
  useCompose.setState((s) => {
    const { [draft]: now = [], ...others } = s.attaching;
    const next = change(now);
    return { attaching: next.length > 0 ? { ...others, [draft]: next } : others };
  });
}

export function attachFiles(draft: string, files: File[]) {
  const max = launch.maxAttachmentBytes;
  const fits = files.filter((file) => {
    if (file.size <= max) return true;
    toast.error(
      `Couldn't attach ${file.name}: attachments can be at most ${Math.floor(max / 2 ** 20)} MB`,
    );
    return false;
  });
  if (fits.length === 0) return;
  const picked = fits.map((file) => ({ file, key: ++attachSeq }));
  setAttaching(draft, (a) => [...a, ...picked.map((p) => ({ key: p.key, name: p.file.name }))]);
  const session = ensureSession(draft);
  const store = async (): Promise<boolean> => {
    const results = await Promise.all(
      picked.map(async ({ file }): Promise<DraftAttachment | null> => {
        try {
          return await addAttachment(draft, file.name, file.type, await readFile(file));
        } catch (err) {
          if (failedWith(err, "draftGone")) markGone(draft);
          else toast.error(`Couldn't attach ${file.name}: ${errorText(err)}`);
          return null;
        }
      }),
    );
    const added = results.filter((a): a is DraftAttachment => a !== null);
    if (added.length > 0) deliver(draft, added);
    session.uploads.delete(done);
    pruneSession(draft);
    const keys = new Set(picked.map((p) => p.key));
    setAttaching(draft, (a) => a.filter((x) => !keys.has(x.key)));
    return added.length === results.length;
  };
  const done = trackPending(store);
  session.uploads.add(done);
}

function deliver(draft: string, added: DraftAttachment[]) {
  if (isGone(draft)) return;
  const cur = useCompose.getState().drafts[draft];
  if (cur) {
    const seen = new Set(cur.seenIds);
    const fresh = added.filter((a) => !seen.has(a.id));
    if (fresh.length === 0) return;
    for (const a of fresh) seen.add(a.id);
    patchDraft(draft, (e) => ({
      ...e,
      seenIds: [...seen],
      fields: { ...e.fields, attachments: [...e.fields.attachments, ...fresh] },
    }));
  } else
    toast.error(
      `Couldn't attach ${added.map((a) => a.filename).join(", ")}: the draft closed before it was in`,
    );
}

function filesIn(draft: string): Promise<boolean> | null {
  const s = sessions.get(draft);
  if (!s || s.uploads.size === 0) return null;
  const all = Promise.all(s.uploads);
  return (async () => {
    const attached = (await all).every(Boolean);
    const laterFiles = filesIn(draft);
    return (laterFiles ? await laterFiles : true) && attached;
  })();
}

function whenReady(draft: string): Promise<boolean> | null {
  const files = filesIn(draft);
  const load = waitUntilQueries(() => !isDraftWatched(draft) || loadedDraft(draft) !== null);
  if (!files && !load) return null;
  return Promise.all([load, files]).then(([, ok]) => ok ?? true);
}

const draftOnScreen = (): string | null => composerOnScreen()?.draft ?? null;

function open(draft: string) {
  const left = cancelDeferred(draft);
  if (!left) {
    useCompose.setState((s) => ({
      drafts: { ...s.drafts, [draft]: emptyEdit() },
    }));
    watchDraft(draft, false);
    return;
  }
  const save = takePendingSave(draft, false);
  if (save) trackDraftWrite(draft, queueSaveDraft(draft, save));
  useCompose.setState((s) => ({
    drafts: { ...s.drafts, [draft]: emptyEdit() },
  }));
  watchDraft(draft, true);
}

export function openScreen(draft: string) {
  open(draft);
  useCompose.setState({ onScreen: { draft, thread: null }, blurred: false });
}

export function openInline(draft: string, thread: number, target: number | null) {
  open(draft);
  useCompose.setState({ onScreen: { draft, thread }, blurred: false });
  if (target !== null) useChrome.getState().selectMessage(target);
}

export function blurComposer() {
  blurs += 1;
  if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
  useCompose.setState({ blurred: true });
}

export function focusNextFrame(focus: () => void) {
  const at = blurs;
  requestAnimationFrame(() => {
    if (blurs === at) focus();
  });
}

export function composerFocused() {
  if (composeBlurred()) useCompose.setState({ blurred: false });
}

function cancelDeferred(draft: string): DeferredAction | null {
  const s = sessions.get(draft);
  const left = s?.deferred ?? null;
  if (!s || !left) return null;
  left.cancelled = true;
  s.deferred = null;
  pruneSession(draft);
  return left;
}

function defer(draft: string, ready: Promise<boolean>, then: (ok: boolean) => void) {
  const s = ensureSession(draft);
  const entry: DeferredAction = { done: Promise.resolve(), cancelled: false };
  entry.done = (async () => {
    const ok = await ready;
    if (entry.cancelled) return;
    if (s.deferred === entry) s.deferred = null;
    if (s.phase === "gone") {
      pruneSession(draft);
      return;
    }
    then(ok);
    pruneSession(draft);
  })();
  s.deferred = entry;
}

export function closeComposerOnScreen() {
  const draft = draftOnScreen();
  if (!draft) return;
  mountedComposer(draft)?.commitTyped();
  if (sessions.get(draft)?.deferred) {
    leave(draft, false);
    return;
  }
  const ready = whenReady(draft);
  leave(draft, false);
  if (ready) defer(draft, ready, () => close(draft));
  else close(draft);
}

export function closeComposers(): Promise<void> {
  closeComposerOnScreen();
  const pending = [...sessions.values()].flatMap((s) => (s.deferred ? [s.deferred.done] : []));
  return Promise.all(pending).then(() => undefined);
}

function close(draft: string) {
  const save = takePendingSave(draft, false);
  if (save) trackDraftWrite(draft, queueSaveDraft(draft, save));
  trackDraftWrite(draft, queueCloseComposer(draft));
  forgetDraft(draft);
  dropDraft(draft);
}

function replyGone(): boolean {
  const thread = composerOnScreen()?.thread ?? null;
  if (thread === null) return false;
  const screen = useChrome.getState().current()?.screen;
  if (screen?.kind !== "conversation" || screen.thread !== thread) return false;
  return useQueries.getState().conversations[convKey(thread, screen.trashMode)]?.gone === true;
}

export function closeGoneReplies() {
  useQueries.subscribe(closeIfGone);
  useCompose.subscribe(closeIfGone);
}

function closeIfGone() {
  if (replyGone()) closeComposerOnScreen();
}

export function leaveGoneDraft(draft: string) {
  if (draftOnScreen() !== draft) return;
  cancelDeferred(draft);
  leave(draft);
  dropDraft(draft);
  toast("Draft was sent or deleted elsewhere");
}

function leave(draft: string, forget = true) {
  if (forget) forgetDraft(draft);
  if (draftOnScreen() === draft) useCompose.setState({ onScreen: null, blurred: false });
  if (mounted?.draft === draft) mounted = null;
}

type Refused = (account: number, draft: string, thread: number | null, why: string) => void;

export function sendOnScreen(refused: Refused) {
  const draft = draftOnScreen();
  if (!draft || sessions.get(draft)?.deferred) return;
  mountedComposer(draft)?.commitTyped();
  const ready = whenReady(draft);
  if (!ready) {
    send(draft, refused);
    return;
  }
  defer(draft, ready, (ok) => {
    if (ok) {
      send(draft, refused);
      return;
    }
    toast.error("Not sent: a file could not be attached");
    if (draftOnScreen() !== draft) close(draft);
  });
}

function send(draft: string, refused: Refused) {
  const save = takePendingSave(draft, true);
  if (save) trackDraftWrite(draft, queueSaveDraft(draft, save));
  const fields = save?.fields ?? useCompose.getState().drafts[draft]?.fields ?? loadedDraft(draft);
  const invalid = fields
    ? [...fields.to, ...fields.cc, ...fields.bcc]
        .filter((a) => !isValidEmail(a.email))
        .map((a) => a.email)
    : [];
  if (invalid.length > 0) {
    toast.error(
      `Fix ${invalid.length === 1 ? "this address" : "these addresses"}: ${invalid.join(", ")}`,
    );
    if (draftOnScreen() !== draft) close(draft);
    return;
  }
  if (fields && fields.to.length + fields.cc.length + fields.bcc.length === 0) {
    toast.error("Add a recipient");
    if (draftOnScreen() !== draft) close(draft);
    return;
  }
  const sent = loadedDraft(draft);
  const account = sent?.account ?? useChrome.getState().account ?? 0;
  const thread = sent?.thread ?? composerOnScreen()?.thread ?? null;
  runSendDraft(account, draft, thread, (err) => {
    if (sent) refused(sent.account, draft, sent.thread, err.message);
    else toast.error(err.message);
  });
  leave(draft);
  dropDraft(draft);
}

export function discardOnScreen() {
  const draft = draftOnScreen();
  if (!draft) return;
  const cur = loadedDraft(draft);
  const account = cur?.account ?? useChrome.getState().account;
  const thread = cur?.thread ?? composerOnScreen()?.thread ?? null;
  markGone(draft);
  cancelDeferred(draft);
  runDiscardDraft(account, draft, thread);
  leave(draft);
  dropDraft(draft);
  toast("Draft discarded");
}
