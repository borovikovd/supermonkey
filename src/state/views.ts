import type { View } from "../api/types";

export type StaticViewKind = Exclude<View["kind"], "label">;

export type ViewMeta = {
  kind: StaticViewKind;
  command: `g-${string}`;
  title: string;
  button?: string;
  key?: string;
  label: string | null;
};

export const STATIC_VIEWS = [
  { kind: "inbox", command: "g-inbox", title: "Inbox", button: "Inbox", label: "INBOX" },
  { kind: "done", command: "g-done", title: "Done", button: "Done", key: "g e", label: null },
  { kind: "allMail", command: "g-all", title: "All Mail", key: "g a", label: null },
  {
    kind: "snoozed",
    command: "g-snoozed",
    title: "Snoozed",
    button: "Snoozed",
    key: "g h",
    label: null,
  },
  {
    kind: "starred",
    command: "g-starred",
    title: "Starred",
    button: "Starred",
    key: "g s",
    label: "STARRED",
  },
  { kind: "sent", command: "g-sent", title: "Sent", button: "Sent", key: "g t", label: "SENT" },
  {
    kind: "drafts",
    command: "g-drafts",
    title: "Drafts",
    button: "Drafts",
    key: "g d",
    label: null,
  },
  { kind: "trash", command: "g-trash", title: "Trash", key: "g #", label: "TRASH" },
  { kind: "spam", command: "g-spam", title: "Spam", key: "g !", label: "SPAM" },
] as const satisfies readonly ViewMeta[];

export type StaticViewCommand = (typeof STATIC_VIEWS)[number]["command"];

const BY_KIND = new Map<StaticViewKind, ViewMeta>(STATIC_VIEWS.map((v) => [v.kind, v]));

export const viewTitle = (view: View, labelName?: string): string =>
  view.kind === "label" ? (labelName ?? view.label) : (BY_KIND.get(view.kind)?.title ?? view.kind);

export const viewLabel = (view: View): string | null =>
  view.kind === "label" ? view.label : (BY_KIND.get(view.kind)?.label ?? null);
