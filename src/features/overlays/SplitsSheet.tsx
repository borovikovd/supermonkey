import { useEffect, useRef, useState } from "react";
import { toast } from "sonner";

import { queueSaveSplits } from "../../api/client";
import type { SplitInfo } from "../../api/types";
import { closeSheet } from "../../commands/navigation";
import { useChrome } from "../../state/chrome";
import { useCurrent, useSummary } from "../../state/queries";
import { Sheet, Toggle } from "./Sheet";

const STARTERS: [string, string][] = [
  ["Newsletters", "is:list"],
  ["Promotions", "label:CATEGORY_PROMOTIONS"],
  ["Social", "label:CATEGORY_SOCIAL"],
  ["Updates", "label:CATEGORY_UPDATES"],
];

export function SplitsSheet() {
  const { account } = useCurrent();
  const summary = useSummary(account);
  const [edited, setEdited] = useState<SplitInfo[] | null>(null);
  const [deleted, setDeleted] = useState<number[]>([]);
  const [refused, setRefused] = useState<Record<number, string>>({});
  const [saving, setSaving] = useState(false);
  const nextNewId = useRef(-1);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);
  if (!summary || account === null) return null;
  const rows = edited ?? summary.splits;
  const update = (i: number, patch: Partial<SplitInfo>) => {
    const id = rows[i]?.id;
    if (patch.query !== undefined && id !== undefined && id in refused) {
      setRefused(Object.fromEntries(Object.entries(refused).filter(([k]) => k !== String(id))));
    }
    setEdited(rows.map((r, j) => (i === j ? { ...r, ...patch } : r)));
  };
  const save = () => {
    if (saving) return;
    setSaving(true);
    void queueSaveSplits(account, rows, deleted, {
      onOk: () => {
        if (!alive.current) return;
        setSaving(false);
        if (useChrome.getState().sheet === "splits") closeSheet();
      },
      onErr: (err) => {
        if (!alive.current) {
          toast.error(err.message);
          return;
        }
        setSaving(false);
        if (err.kind === "splitRule" && err.split !== null) {
          setRefused({ [err.split]: err.message });
        } else {
          toast.error(err.message);
        }
      },
    });
  };
  const move = (i: number, d: number) => {
    const j = i + d;
    const a = rows[i];
    const b = rows[j];
    if (!a || !b || a.kind !== "custom" || b.kind !== "custom") return;
    const next = [...rows];
    next[i] = b;
    next[j] = a;
    setEdited(next);
  };
  const add = (name: string, query: string) => {
    const id = nextNewId.current--;
    setEdited((current) => {
      const r = current ?? summary.splits;
      const fixed = r.findIndex((x) => x.kind !== "custom");
      const s: SplitInfo = {
        id,
        name,
        kind: "custom",
        query,
        enabled: true,
        hideWhenEmpty: true,
      };
      return fixed < 0 ? [...r, s] : [...r.slice(0, fixed), s, ...r.slice(fixed)];
    });
  };
  return (
    <Sheet title={`Split Inbox · ${summary.account.email}`}>
      {rows.map((s, i) => (
        <div key={s.id} className="border-b border-border-2 py-2 text-row">
          <div className="flex items-center gap-2">
            <div className="flex flex-col">
              <button className="text-hint text-text-3" onClick={() => move(i, -1)}>
                ▲
              </button>
              <button className="text-hint text-text-3" onClick={() => move(i, 1)}>
                ▼
              </button>
            </div>
            <input
              className="w-28 rounded-md border border-border px-1.5 py-0.5"
              value={s.name}
              onChange={(e) => update(i, { name: e.target.value })}
            />
            {s.kind === "custom" ? (
              <input
                className="flex-1 rounded-md border border-border px-1.5 py-0.5 font-mono text-code"
                value={s.query}
                placeholder="from:boss@acme.com OR label:Receipts"
                aria-invalid={s.id in refused || undefined}
                aria-describedby={s.id in refused ? `split-rule-${s.id}` : undefined}
                onChange={(e) => update(i, { query: e.target.value })}
              />
            ) : (
              <span className="flex-1 text-text-3">
                {s.kind === "important" ? "Person-to-person mail" : "Everything else"}
              </span>
            )}
            <label
              className="flex items-center gap-1 text-hint text-text-2"
              title="Hide while empty"
            >
              <input
                type="checkbox"
                checked={s.hideWhenEmpty}
                onChange={(e) => update(i, { hideWhenEmpty: e.target.checked })}
              />
              hide empty
            </label>
            {s.kind !== "other" && (
              <Toggle
                label={`Turn ${s.name} on or off`}
                on={s.enabled}
                onChange={(on) => update(i, { enabled: on })}
              />
            )}
            {s.kind === "custom" && (
              <button
                className="text-danger"
                onClick={() => {
                  if (s.id > 0) setDeleted([...deleted, s.id]);
                  setEdited(rows.filter((_, j) => j !== i));
                }}
              >
                ×
              </button>
            )}
          </div>
          {refused[s.id] !== undefined && (
            <p id={`split-rule-${s.id}`} role="alert" className="mt-1 text-hint text-danger">
              {refused[s.id]}
            </p>
          )}
        </div>
      ))}
      <div className="mt-3 flex flex-wrap gap-2">
        <button
          className="rounded-md border border-border px-2 py-1 text-row"
          onClick={() => add("New split", "")}
        >
          Add split
        </button>
        {STARTERS.filter(([n]) => !rows.some((r) => r.name === n)).map(([n, q]) => (
          <button
            key={n}
            className="rounded-md border border-border px-2 py-1 text-row text-text-2"
            onClick={() => add(n, q)}
          >
            + {n}
          </button>
        ))}
        <div className="flex-1" />
        <button className="rounded-md bg-accent px-3 py-1 text-row text-inverse" onClick={save}>
          Save
        </button>
      </div>
    </Sheet>
  );
}
