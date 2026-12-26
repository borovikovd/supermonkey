import type { App } from "./app.ts";
import type { LoggedRequest } from "./control.ts";
import { expect, test } from "./fixtures.ts";
import { CONVERSATION_SUBS, liveMessageHas, messagesOf } from "./helpers.ts";
import * as seeds from "./seeds.ts";
import { A } from "./seeds.ts";

const MUTATING = new Set([
  "messages.batchModify",
  "labels.create",
  "drafts.create",
  "drafts.update",
  "drafts.delete",
  "drafts.send",
  "messages.trash",
]);

async function applied(app: App, afterSeq: number): Promise<LoggedRequest[]> {
  const all = await app.gmail.requests();
  return all.filter(
    (r) =>
      r.seq > afterSeq &&
      MUTATING.has(r.api) &&
      typeof r.answer === "number" &&
      r.answer >= 200 &&
      r.answer < 300,
  );
}

const isDraftWrite = (r: LoggedRequest): boolean => r.api.startsWith("drafts.");

async function lastSeq(app: App): Promise<number> {
  return (await app.gmail.requests()).at(-1)?.seq ?? -1;
}

type ModifyBody = { ids: string[]; addLabelIds: string[]; removeLabelIds: string[] };

function modifyBody(r: LoggedRequest | undefined): ModifyBody {
  const b = r?.body;
  if (typeof b !== "object" || b === null || !("ids" in b)) {
    throw new Error(`not a batchModify body: ${JSON.stringify(b)}`);
  }
  // oxlint-disable-next-line typescript/no-unsafe-type-assertion -- shape checked above
  return b as ModifyBody;
}

test("OFF-01 airplane mode: read, search, autocomplete, and act; it all lands when the network returns", async ({
  app,
  gmail,
}) => {
  const s = await seeds.standard(gmail, app);
  await gmail.offline(true);

  await app.highlight("Q4 plan", { settle: true });
  await app.press("Enter");
  await expect(app.conversationTitle).toHaveText("Q4 plan");
  await expect(
    app.conversation.locator("iframe[data-frame]").last().contentFrame().locator("body"),
  ).toContainText("Plan message 12");
  await app.press("Escape");

  await app.press("/");
  await app.type("venue");
  await app.advance(300);
  await expect(app.row("Offsite venue")).toHaveCount(1);
  await expect(app.page.getByText("Results from this Mac")).toBeVisible();
  await app.press("Escape");

  await app.compose();
  await app.type("car");
  await expect(app.suggestions("To").filter({ hasText: "carol@corp.test" })).toHaveCount(1);
  await app.press("Backspace", "Backspace", "Backspace", "Escape", "Escape");
  await expect(app.page.getByRole("heading", { name: "New Message" })).toHaveCount(0);
  await app.settle();

  const toastsBefore = await app.toasts.count();
  await app.highlight("Person 1", { settle: true });
  await app.press("e");
  await expect(app.row("Person 1")).toHaveCount(0);
  await app.expectNoErrorToasts();
  expect(await app.toasts.count()).toBeLessThanOrEqual(toastsBefore);

  await app.highlight("Person 2", { settle: true });
  await app.reply("r");
  await app.type("Written on the plane");
  await app.settle();
  await app.press("Meta+Enter");
  await expect(app.toast("Sending")).toHaveCount(1);
  await app.advance(10_000);
  await expect(app.toast("Email delayed")).toHaveCount(1);
  const offlineA = await gmail.gmail(A);
  expect(liveMessageHas(offlineA, s.thread("p1").threadId, "INBOX")).toBe(true);

  await gmail.offline(false);
  await app.settle();
  await expect(app.toast(/^Sent/)).toHaveCount(1);
  const a = await gmail.gmail(A);
  expect(liveMessageHas(a, s.thread("p1").threadId, "INBOX")).toBe(false);
  const reply = messagesOf(a, s.thread("p2").threadId).find((m) => m.labels.includes("SENT"));
  expect(reply?.raw).toContain("Written on the plane");
});

test("OFF-02 every kind of queued action replays, mail changes and draft writes each in order", async ({
  app,
  gmail,
}) => {
  const s = await seeds.standard(gmail, app);

  await app.press("/");
  await app.type("Archived before");
  await app.advance(300);
  await expect(app.row("Archived before")).toHaveCount(1);
  await app.press("Escape");
  await app.highlight("Alias note", { settle: true });
  await app.pick("h");
  await expect(app.row("Alias note")).toHaveCount(0);
  const spare = await gmail.createDraft(
    A,
    { subject: "Spare draft", to: ["kim@kite.test"], html: "<p>Delete me.</p>" },
    { poll: true },
  );
  await app.settle();
  const since = await lastSeq(app);

  await gmail.offline(true);
  await app.highlight("Person 1", { settle: true });
  await app.press("e");
  await app.highlight("Person 2", { settle: true });
  await app.press("#");
  await app.highlight("Person 3", { settle: true });
  await app.press("!");
  await app.highlight("Person 4", { settle: true });
  await app.press("s");
  await app.highlight("Person 6", { settle: true });
  await app.press("u");
  await expect(app.row("Person 6")).toHaveAttribute("data-unread");
  await app.press("/");
  await app.type("Archived before");
  await expect(app.row("Archived before")).toHaveCount(1);
  await app.press("Enter");
  await app.highlight("Archived before", { settle: true });
  await app.press("Shift+E");
  await app.settle();
  await app.press("/");
  await expect(app.page.getByPlaceholder("Search")).toBeFocused();
  await app.press("Escape");
  await expect(app.row("Archived before")).toHaveCount(1);
  await app.highlight("Fold check", { settle: true });
  await app.pick("l", "Travel");
  await app.highlight("Guild meetup", { settle: true });
  await app.press("l");
  await app.type("NewL");
  await expect(app.palette.getByText('Create label "NewL"')).toBeVisible();
  await app.press("Enter");
  await expect(app.palette).toHaveCount(0);
  await app.highlight("Budget draft", { settle: true });
  await app.pick("h");
  await expect(app.row("Budget draft")).toHaveCount(0);
  await app.press("g", "h");
  await app.highlight("Alias note", { settle: true });
  await app.press("Shift+E");
  await expect(app.row("Alias note")).toHaveCount(0);
  await app.press("g", "i");
  await app.highlight("Ticket #42", { settle: true });
  await app.reply("r");
  await app.type("Queued draft text");
  await app.settle();
  await app.press("Escape", "Escape");
  await expect(app.editor).toHaveCount(0);
  await app.press("Escape", "g", "d");
  await app.highlight("Spare draft", { settle: true });
  await app.press("Enter");
  await expect(app.editor).toBeVisible();
  await app.settle();
  await app.press("Meta+Shift+Comma");
  await expect(app.toast("Draft discarded")).toHaveCount(1);
  await app.settle();
  expect(await applied(app, since)).toEqual([]);

  await gmail.offline(false);
  await app.settle();

  const a = await gmail.gmail(A);
  const t = (key: string) => s.thread(key).threadId;
  expect(liveMessageHas(a, t("p1"), "INBOX")).toBe(false);
  expect(liveMessageHas(a, t("p2"), "INBOX")).toBe(false);
  expect(messagesOf(a, t("p2")).every((m) => m.labels.includes("TRASH"))).toBe(true);
  expect(messagesOf(a, t("p3")).every((m) => m.labels.includes("SPAM"))).toBe(true);
  expect(liveMessageHas(a, t("p3"), "INBOX")).toBe(false);
  expect(liveMessageHas(a, t("p4"), "STARRED")).toBe(true);
  expect(liveMessageHas(a, t("p6"), "UNREAD")).toBe(true);
  expect(liveMessageHas(a, t("archivedOld"), "INBOX")).toBe(true);
  expect(liveMessageHas(a, t("fold"), s.label(A, "Travel"))).toBe(true);
  const newL = a.labels.find((l) => l.name === "NewL");
  expect(newL).toBeDefined();
  expect(liveMessageHas(a, t("alias"), newL?.id ?? "missing")).toBe(true);
  expect(liveMessageHas(a, t("own"), "INBOX")).toBe(false);
  expect(liveMessageHas(a, t("ownAlias"), "INBOX")).toBe(true);
  const replyDraft = a.drafts.find((d) => d.message.threadId === t("replyto"));
  expect(replyDraft?.message.raw).toContain("Queued draft text");
  expect(a.drafts.map((d) => d.id)).not.toContain(spare.id);

  const log = await applied(app, since);
  expect(log.filter((r) => !isDraftWrite(r)).map((r) => r.api)).toEqual([
    ...Array.from({ length: 7 }, () => "messages.batchModify"),
    "labels.create",
    ...Array.from({ length: 3 }, () => "messages.batchModify"),
  ]);
  const draftWrites = log.filter(isDraftWrite);
  expect(draftWrites.map((r) => r.api)).toEqual(["drafts.create", "drafts.delete"]);
  const ids = (key: string) =>
    s
      .thread(key)
      .messages.map((m) => m.id)
      .toSorted();
  const modifies = log.filter((r) => r.api === "messages.batchModify").map(modifyBody);
  expect(modifies.map((b) => b.ids.toSorted())).toEqual([
    ids("p1"),
    ids("p2"),
    ids("p3"),
    ids("p4"),
    [s.latest("p6").id],
    ids("archivedOld"),
    ids("fold"),
    ids("alias"),
    ids("own"),
    ids("ownAlias"),
  ]);
  expect(modifies[6]?.addLabelIds).toEqual([s.label(A, "Travel")]);
  expect(modifies[7]?.addLabelIds).toEqual([newL?.id]);
  expect(draftWrites.at(-1)?.path).toContain(spare.id);

  await app.expectNoErrorToasts();
  await expect(app.toasts.filter({ hasNotText: "Draft discarded" })).toHaveCount(0);
});

test("OFF-03 the queue survives a restart", async ({ app, gmail }) => {
  const s = await seeds.standard(gmail, app);
  await gmail.offline(true);
  await app.highlight("Person 1", { settle: true });
  await app.press("e");
  await app.highlight("Person 2", { settle: true });
  await app.press("s");
  await expect(app.row("Person 2")).toHaveAttribute("data-starred");
  await app.settle();

  await app.restart();
  await expect(app.row("Person 3")).toHaveCount(1);
  await expect(app.row("Person 1")).toHaveCount(0);
  await expect(app.row("Person 2")).toHaveAttribute("data-starred");
  const offline = await gmail.gmail(A);
  expect(liveMessageHas(offline, s.thread("p1").threadId, "INBOX")).toBe(true);
  expect(liveMessageHas(offline, s.thread("p2").threadId, "STARRED")).toBe(false);

  await gmail.offline(false);
  await app.settle();
  const a = await gmail.gmail(A);
  expect(liveMessageHas(a, s.thread("p1").threadId, "INBOX")).toBe(false);
  expect(liveMessageHas(a, s.thread("p2").threadId, "STARRED")).toBe(true);
});

test("OFF-04 a queued action wins on the messages it recorded, without hiding newer mail", async ({
  app,
  gmail,
}) => {
  const s = await seeds.standard(gmail, app);
  const m1 = s.message("p1", 1);
  await gmail.offline(true);
  await app.highlight("Person 1", { settle: true });
  await app.press("e");
  await expect(app.row("Person 1")).toHaveCount(0);
  await app.settle();

  await gmail.modify(A, m1.id, ["STARRED", "INBOX"], []);
  const m2 = await gmail.deliver({
    account: A,
    from: seeds.PERSONS[0] ?? "",
    subject: "Re: Person 1",
    text: "A newer message.",
    threadId: m1.threadId,
    inReplyTo: m1.messageId,
    labels: ["INBOX", "UNREAD", "CATEGORY_PERSONAL"],
    poll: false,
  });

  await gmail.offline(false);
  await app.settle();

  const a = await gmail.gmail(A);
  const g1 = a.messages.find((m) => m.id === m1.id);
  const g2 = a.messages.find((m) => m.id === m2.id);
  expect(g1?.labels).not.toContain("INBOX");
  expect(g1?.labels).toContain("STARRED");
  expect(g2?.labels).toContain("INBOX");
  const row = app.row("Person 1");
  await expect(row).toHaveCount(1);
  await expect(row).toHaveAttribute("data-starred");
  await expect(row).toHaveAttribute("data-unread");
});

test("OFF-09 a poll during the replay of a queued action keeps the action applied", async ({
  app,
  gmail,
}) => {
  const s = await seeds.standard(gmail, app);
  const m1 = s.message("p1", 1);
  await gmail.offline(true);
  await app.highlight("Person 1", { settle: true });
  await app.press("e");
  await expect(app.row("Person 1")).toHaveCount(0);
  await app.settle();
  await gmail.modify(A, m1.id, ["STARRED"], []);
  await gmail.fault("messages.batchModify", { kind: "status", status: 503 });
  const since = await lastSeq(app);

  await gmail.offline(false);
  await app.settle();
  const after = (await gmail.requests()).filter((r) => r.seq > since);
  expect(after.some((r) => r.api === "history.list" && r.answer === 200)).toBe(true);
  expect(after.filter((r) => r.api === "messages.batchModify").map((r) => r.answer)).toContain(503);
  await expect(app.row("Person 1")).toHaveCount(0);

  await gmail.clearFaults();
  await app.settle();
  const g1 = (await gmail.gmail(A)).messages.find((m) => m.id === m1.id);
  expect(g1?.labels).not.toContain("INBOX");
  expect(g1?.labels).toContain("STARRED");
  await expect(app.row("Person 1")).toHaveCount(0);
});

test("OFF-10 a draft write on its way to Gmail does not hold up an archive made after it", async ({
  app,
  gmail,
}) => {
  const s = await seeds.standard(gmail, app);
  const create = await gmail.hold("drafts.create");
  await app.highlight("Ticket #42", { settle: true });
  await app.reply("r");
  await app.type("Slow draft");
  await app.settle();
  await app.press("Escape", "Escape");
  await expect(app.editor).toHaveCount(0);
  await app.press("Escape");
  await expect
    .poll(async () => (await gmail.requests("drafts.create")).some((r) => r.held))
    .toBe(true);

  await app.highlight("Person 1", { settle: true });
  await app.press("e");
  await app.settle();
  expect(liveMessageHas(await gmail.gmail(A), s.thread("p1").threadId, "INBOX")).toBe(false);

  await create.release();
  await app.settle();
  const draft = (await gmail.gmail(A)).drafts.find(
    (d) => d.message.threadId === s.thread("replyto").threadId,
  );
  expect(draft?.message.raw).toContain("Slow draft");
});

test("OFF-07 a Gmail answer read before an action landed does not undo it", async ({
  app,
  gmail,
}) => {
  const s = await seeds.standard(gmail, app);
  const m1 = s.message("p1", 1);
  const history = await gmail.holdAnswer("history.list");
  await gmail.modify(A, m1.id, ["STARRED"], [], { poll: true });
  await expect
    .poll(async () => (await gmail.requests("history.list")).some((r) => r.held))
    .toBe(true);

  await app.highlight("Person 1", { settle: true });
  await app.press("e");
  await app.settle();
  const before = (await gmail.gmail(A)).messages.find((m) => m.id === m1.id);
  expect(before?.labels, "the archive reached Gmail first").not.toContain("INBOX");

  await history.release();
  await app.settle();
  await expect(app.row("Person 1")).toHaveCount(0);
  await app.page.getByRole("navigation").getByRole("button", { name: /^Done/ }).click();
  const row = app.row("Person 1");
  await expect(row).toHaveCount(1);
  await expect(row, "the star from the stale answer is kept").toHaveAttribute("data-starred");
});

test("OFF-05 a rejection during replay rolls back that one action, and replay continues", async ({
  app,
  gmail,
}) => {
  const s = await seeds.standard(gmail, app);
  await gmail.offline(true);
  await app.highlight("Person 1", { settle: true });
  await app.press("e");
  await app.highlight("Person 2", { settle: true });
  await app.press("s");
  await app.settle();
  await gmail.fault(
    "messages.batchModify",
    { kind: "status", status: 400, reason: "Invalid label" },
    { nth: 1 },
  );

  await gmail.offline(false);
  await app.settle();

  await expect(app.row("Person 1")).toHaveCount(1);
  await expect(app.errorToasts).toHaveCount(1);
  await expect(app.errorToasts).toContainText("Injected fault");
  const a = await gmail.gmail(A);
  expect(liveMessageHas(a, s.thread("p1").threadId, "INBOX")).toBe(true);
  expect(liveMessageHas(a, s.thread("p2").threadId, "STARRED")).toBe(true);

  await app.press("Meta+,");
  const settings = app.sheet("Settings");
  await settings.getByRole("button", { name: "Remove account" }).first().click();
  await expect(settings.getByText(`Remove ${A}?`)).toBeVisible();
  await expect(settings.getByText(/queued actions/)).toHaveCount(0);
  await settings.getByRole("button", { name: "Cancel" }).click();
});

test("OFF-06 losing the network during replay leaves the rest queued", async ({ app, gmail }) => {
  const s = await seeds.standard(gmail, app);
  const keys = await Promise.all(
    ["Person 1", "Person 2", "Person 3"].map((subject) => app.rowKey(subject)),
  );
  await gmail.offline(true);
  await app.highlight("Person 1", { settle: true });
  await app.press("e", "#", "!");
  await expect(app.row("Person 3")).toHaveCount(0);
  await expect(app.highlighted).toContainText("Person 4");
  await app.settle();
  const probe = await app.watchRows();
  const since = await lastSeq(app);

  await gmail.fault("messages.batchModify", { kind: "drop" }, { nth: 2 });
  await gmail.offline(false);
  await app.settle();
  await gmail.clearFaults();
  await app.settle();

  const added = await probe.added();
  expect(added).not.toContain(keys[1]);
  expect(added).not.toContain(keys[2]);
  await expect(app.row(/Person [123]\b/)).toHaveCount(0);
  const a = await gmail.gmail(A);
  for (const key of ["p1", "p2", "p3"]) {
    expect(liveMessageHas(a, s.thread(key).threadId, "INBOX"), key).toBe(false);
  }
  expect(messagesOf(a, s.thread("p2").threadId).every((m) => m.labels.includes("TRASH"))).toBe(
    true,
  );
  expect(messagesOf(a, s.thread("p3").threadId).every((m) => m.labels.includes("SPAM"))).toBe(true);
  const tries = (await gmail.requests("messages.batchModify")).filter((r) => r.seq > since);
  expect(tries.filter((r) => r.answer === "dropped")).toHaveLength(1);
  const done = tries.filter((r) => r.answer === 204 || r.answer === 200).map(modifyBody);
  expect(done.map((b) => b.ids)).toEqual([
    [s.message("p1", 1).id],
    [s.message("p2", 1).id],
    [s.message("p3", 1).id],
  ]);
});

test("OFF-11 Gmail going unreachable without notice is noticed, and what was queued lands once Gmail answers again", async ({
  app,
  gmail,
}) => {
  const s = await seeds.standard(gmail, app);
  await gmail.offline(true, { probe: true });

  await app.highlight("Person 1", { settle: true });
  await app.press("e");
  await expect(app.row("Person 1")).toHaveCount(0);
  await app.settle();

  await app.press("/");
  await app.type("venue");
  await app.advance(300);
  await expect(app.row("Offsite venue")).toHaveCount(1);
  await expect(app.page.getByText("Results from this Mac")).toBeVisible();
  await app.settle();
  await app.press("Escape");

  await app.highlight("Person 2", { settle: true });
  await app.reply("r");
  await app.type("Written in a tunnel");
  await app.settle();
  await app.press("Meta+Enter");
  await expect(app.toast("Sending")).toHaveCount(1);
  await app.advance(10_000);
  await expect(app.toast("Email delayed")).toHaveCount(1);
  expect(liveMessageHas(await gmail.gmail(A), s.thread("p1").threadId, "INBOX")).toBe(true);

  await gmail.offline(false, { probe: true });
  await app.advance(10_000);
  await app.settle();
  await expect(app.toast("Email delayed")).toHaveCount(0);
  const a = await gmail.gmail(A);
  expect(liveMessageHas(a, s.thread("p1").threadId, "INBOX")).toBe(false);
  const reply = messagesOf(a, s.thread("p2").threadId).find((m) => m.labels.includes("SENT"));
  expect(reply?.raw).toContain("Written in a tunnel");
  await app.expectNoErrorToasts();
});

test("OFF-08 conversations opened offline read only the bodies still on screen when the network returns", async ({
  app,
  gmail,
}) => {
  await seeds.standard(gmail, app);
  const fullRead = { api: "threads.get", query: { format: "full" } } as const;
  await gmail.fault(fullRead, { kind: "status", status: 400, reason: "invalidArgument" });
  const subjects = ["Read 1", "Read 2", "Read 3", "Read 4", "Read 5", "Read 6"];
  const delivered = await gmail.deliverMany(
    subjects.map((subject, i) => ({
      account: A,
      from: "Lee Lane <lee@lane.test>",
      subject,
      text: `Body ${i + 1}.`,
      labels: ["INBOX", "UNREAD", "CATEGORY_PERSONAL"],
    })),
  );
  await app.settle();
  await gmail.clearFaults();
  const keys = await Promise.all(subjects.map((subject) => app.rowKey(subject)));
  const gmailIds = new Map(keys.map((key, i) => [key, delivered[i]?.threadId ?? ""]));

  await gmail.offline(true);
  await app.row("Read 6").click();
  await expect(app.conversationTitle).toHaveText("Read 6");
  await ["j", "j", "j", "j", "k", "k", "k", "j", "j"].reduce(async (before, key) => {
    await before;
    await app.press(key);
    await app.settle();
  }, Promise.resolve());
  const shown = Object.keys(await app.page.evaluate<Record<string, string>>(CONVERSATION_SUBS));
  const needed = shown.flatMap((key) => gmailIds.get(key) ?? []);
  expect(needed.length).toBeGreaterThan(0);
  const since = await lastSeq(app);

  await gmail.offline(false);
  await app.settle();
  const reads = (await gmail.requests("threads.get"))
    .filter((r) => r.seq > since && r.params.format === "full")
    .map((r) => r.path.split("/").at(-1) ?? "");
  expect(reads.toSorted()).toEqual(needed.toSorted());
});
