import { toast } from "sonner";
import { create } from "zustand";

import {
  addAttachment,
  errorText,
  failedWith,
  later,
  launch,
  queueCloseComposer,
  queueSaveDraft,
} from "../api/client";
import type { Addr, DraftAttachment, DraftFields, DraftSave, DraftState } from "../api/types";
import { dom, useChrome } from "../state/chrome";
import { runDiscardDraft, runSendDraft } from "../state/mutations";
import {
  convKey,
  forgetDraft,
  isDraftWatched,
  trackDraftWrite,
  useQueries,
  watchDraft,
} from "../state/queries";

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

export type Attaching = { key: number; name: string };

export type DraftEdit = {
  fields: DraftFields;
  loaded: boolean;
  dirty: boolean;
  rev: number;
  seenIds: string[];
  loadedBody: string;
};

export type ComposeState = {
  onScreen: { draft: string; thread: number | null } | null;
  blurred: boolean;
  attaching: Record<string, Attaching[]>;
  drafts: Record<string, DraftEdit>;
};

const SAVE_DELAY = 500;

export const EMPTY_FIELDS: DraftFields = {
  from: null,
  to: [],
  cc: [],
  bcc: [],
  subject: "",
  bodyHtml: "",
  attachments: [],
};

const emptyEdit = (): DraftEdit => ({
  fields: EMPTY_FIELDS,
  loaded: false,
  dirty: false,
  rev: 0,
  seenIds: [],
  loadedBody: "",
});

const utf8 = new TextEncoder();
const byteLength = (s: string) => utf8.encode(s).length;
const BAD_LOCAL = /[\p{White_Space}\p{Cc}<>()[\],;:\\"@]/u;
const DOMAIN_LABEL = /^[\p{Alphabetic}\p{N}-]+$/u;

export function isValidEmail(s: string): boolean {
  const at = s.lastIndexOf("@");
  if (at < 0) return false;
  const local = s.slice(0, at);
  const domain = s.slice(at + 1);
  if (
    byteLength(s) > 254 ||
    local === "" ||
    byteLength(local) > 64 ||
    BAD_LOCAL.test(local) ||
    local.startsWith(".") ||
    local.endsWith(".") ||
    local.includes("..")
  ) {
    return false;
  }
  const labels = domain.split(".");
  if (labels.length < 2) return false;
  for (const l of labels) {
    if (l === "" || byteLength(l) > 63 || l.startsWith("-") || l.endsWith("-")) return false;
    if (!DOMAIN_LABEL.test(l)) return false;
  }
  const tld = labels.at(-1) ?? "";
  return /^.{2,}$/su.test(tld) && !/^[0-9]*$/.test(tld);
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

const useCompose = create<ComposeState>(() => ({
  onScreen: null,
  blurred: false,
  attaching: {},
  drafts: {},
}));

export const useComposeState = <T>(select: (s: ComposeState) => T): T => useCompose(select);
export const subscribeCompose = (listener: () => void) => useCompose.subscribe(listener);

type ComposerKind = "inline" | "screen" | null;

export const composerKind = (s: ComposeState): ComposerKind =>
  s.onScreen === null ? null : s.onScreen.thread === null ? "screen" : "inline";

export const composeState = () => useCompose.getState();
export const composerOnScreen = () => useCompose.getState().onScreen;
export const composeBlurred = () => useCompose.getState().blurred;

let mounted: ComposerUi | null = null;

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

const timers = new Map<string, () => void>();
const uploads = new Map<string, Set<Promise<boolean>>>();
let attachSeq = 0;
const gone = new Set<string>();

function clearSaveTimer(draft: string) {
  timers.get(draft)?.();
  timers.delete(draft);
}

function scheduleSave(draft: string) {
  const entry = useCompose.getState().drafts[draft];
  if (!entry?.loaded) return;
  clearSaveTimer(draft);
  timers.set(
    draft,
    later(() => {
      timers.delete(draft);
      const save = takePendingSave(draft, false);
      if (save) trackDraftWrite(draft, queueSaveDraft(draft, save));
    }, SAVE_DELAY),
  );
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
  const pending = uploads.get(draft) ?? new Set<Promise<boolean>>();
  uploads.set(draft, pending);
  const store = async (): Promise<boolean> => {
    const results = await Promise.all(
      picked.map(async ({ file }): Promise<DraftAttachment | null> => {
        try {
          return await addAttachment(draft, file.name, file.type, await readFile(file));
        } catch (err) {
          if (failedWith(err, "draftGone")) gone.add(draft);
          else toast.error(`Couldn't attach ${file.name}: ${errorText(err)}`);
          return null;
        }
      }),
    );
    const added = results.filter((a): a is DraftAttachment => a !== null);
    if (added.length > 0) deliver(draft, added);
    pending.delete(done);
    if (pending.size === 0 && uploads.get(draft) === pending) uploads.delete(draft);
    const keys = new Set(picked.map((p) => p.key));
    setAttaching(draft, (a) => a.filter((x) => !keys.has(x.key)));
    return added.length === results.length;
  };
  const done = store();
  pending.add(done);
}

function deliver(draft: string, added: DraftAttachment[]) {
  if (gone.has(draft)) return;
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
  const pending = uploads.get(draft);
  if (!pending || pending.size === 0) return null;
  const all = Promise.all(pending);
  return (async () => {
    const attached = (await all).every(Boolean);
    const laterFiles = filesIn(draft);
    return (laterFiles ? await laterFiles : true) && attached;
  })();
}

function whenReady(draft: string): Promise<boolean> | null {
  const files = filesIn(draft);
  const loaded = () => !isDraftWatched(draft) || loadedDraft(draft) !== null;
  const load = loaded()
    ? null
    : new Promise<void>((resolve) => {
        const unsub = useQueries.subscribe(() => {
          if (!loaded()) return;
          unsub();
          resolve();
        });
      });
  if (!files && !load) return null;
  return Promise.all([load, files]).then(([, ok]) => ok ?? true);
}

const draftOnScreen = (): string | null => composerOnScreen()?.draft ?? null;

function open(draft: string) {
  const left = cancelWaiting(draft);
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

let blurs = 0;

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

type Waiting = { done: Promise<void>; cancelled: boolean };

const waiting = new Map<string, Waiting>();

function cancelWaiting(draft: string): Waiting | undefined {
  const left = waiting.get(draft);
  if (!left) return undefined;
  left.cancelled = true;
  waiting.delete(draft);
  return left;
}

function defer(draft: string, ready: Promise<boolean>, then: (ok: boolean) => void) {
  const entry: Waiting = { done: Promise.resolve(), cancelled: false };
  entry.done = (async () => {
    const ok = await ready;
    if (entry.cancelled) return;
    waiting.delete(draft);
    if (gone.has(draft)) return;
    then(ok);
  })();
  waiting.set(draft, entry);
}

export function closeComposerOnScreen() {
  const draft = draftOnScreen();
  if (!draft) return;
  mountedComposer(draft)?.commitTyped();
  if (waiting.has(draft)) {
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
  return Promise.all([...waiting.values()].map((w) => w.done)).then(() => undefined);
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
  cancelWaiting(draft);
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
  if (!draft || waiting.has(draft)) return;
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
  gone.add(draft);
  cancelWaiting(draft);
  runDiscardDraft(account, draft, thread);
  leave(draft);
  dropDraft(draft);
  toast("Draft discarded");
}
