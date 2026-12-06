import type { View } from "../api/types";

export type StaticViewKind = Exclude<View["kind"], "label">;

export type ViewMeta = {
  kind: StaticViewKind;
  command: `g-${string}`;
  title: string;
  button?: string;
  key?: string;
  removable: boolean;
};

export const STATIC_VIEWS = [
  { kind: "inbox", command: "g-inbox", title: "Inbox", button: "Inbox", removable: true },
  { kind: "done", command: "g-done", title: "Done", button: "Done", key: "g e", removable: false },
  { kind: "allMail", command: "g-all", title: "All Mail", key: "g a", removable: false },
  {
    kind: "snoozed",
    command: "g-snoozed",
    title: "Snoozed",
    button: "Snoozed",
    key: "g h",
    removable: false,
  },
  {
    kind: "starred",
    command: "g-starred",
    title: "Starred",
    button: "Starred",
    key: "g s",
    removable: true,
  },
  { kind: "sent", command: "g-sent", title: "Sent", button: "Sent", key: "g t", removable: false },
  {
    kind: "drafts",
    command: "g-drafts",
    title: "Drafts",
    button: "Drafts",
    key: "g d",
    removable: false,
  },
  { kind: "trash", command: "g-trash", title: "Trash", key: "g #", removable: true },
  { kind: "spam", command: "g-spam", title: "Spam", key: "g !", removable: true },
] as const satisfies readonly ViewMeta[];

export type StaticViewCommand = (typeof STATIC_VIEWS)[number]["command"];

const BY_KIND = new Map<StaticViewKind, ViewMeta>(STATIC_VIEWS.map((v) => [v.kind, v]));

export const viewTitle = (view: View, labelName?: string): string =>
  view.kind === "label" ? (labelName ?? view.label) : (BY_KIND.get(view.kind)?.title ?? view.kind);

export const canRemoveFromView = (view: View): boolean =>
  view.kind === "label" || (BY_KIND.get(view.kind)?.removable ?? false);
