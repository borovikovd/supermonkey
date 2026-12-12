import { create } from "zustand";

import type { DraftFields } from "../api/types";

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

export type ComposerKind = "inline" | "screen" | null;

export const EMPTY_FIELDS: DraftFields = {
  from: null,
  to: [],
  cc: [],
  bcc: [],
  subject: "",
  bodyHtml: "",
  attachments: [],
};

export const emptyEdit = (): DraftEdit => ({
  fields: EMPTY_FIELDS,
  loaded: false,
  dirty: false,
  rev: 0,
  seenIds: [],
  loadedBody: "",
});

export const useCompose = create<ComposeState>(() => ({
  onScreen: null,
  blurred: false,
  attaching: {},
  drafts: {},
}));

export const useComposeState = <T>(select: (s: ComposeState) => T): T => useCompose(select);
export const subscribeCompose = (listener: () => void) => useCompose.subscribe(listener);

export const composerKind = (s: ComposeState): ComposerKind =>
  s.onScreen === null ? null : s.onScreen.thread === null ? "screen" : "inline";

export const composeState = () => useCompose.getState();
export const composerOnScreen = () => useCompose.getState().onScreen;
export const composeBlurred = () => useCompose.getState().blurred;
