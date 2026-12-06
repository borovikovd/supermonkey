import { useEffect, useRef } from "react";
import { useShallow } from "zustand/react/shallow";

import { later } from "../../api/client";
import { useChrome } from "../../state/chrome";
import { unwatchConversation, watchConversation } from "../../state/queries";
import { listShowsTrash, visibleIds } from "../../state/selectors";

type Held = { thread: number; trashMode: boolean };

export function Prefetch() {
  const { thread, openTrashMode, row } = useChrome(
    useShallow((s) => {
      const cur = s.account === null ? undefined : s.perAccount[s.account];
      return cur?.screen.kind === "conversation"
        ? { thread: cur.screen.thread, openTrashMode: cur.screen.trashMode, row: null }
        : { thread: null, openTrashMode: false, row: cur?.highlight || null };
    }),
  );
  const held = useRef<Held[]>([]);

  useEffect(() => {
    const center = thread === null ? row : String(thread);
    if (center === null) return;
    return later(() => {
      const ids = visibleIds();
      const at = ids.indexOf(center);
      const trashMode = openTrashMode || listShowsTrash();
      const around = [ids[at - 1], thread === null ? center : undefined, ids[at + 1]].filter(
        (x): x is string => x !== undefined && !Number.isNaN(Number(x)),
      );
      const next: Held[] = around.map((x) => ({ thread: Number(x), trashMode }));
      for (const k of next) watchConversation(k.thread, k.trashMode, false);
      for (const k of held.current) unwatchConversation(k.thread, k.trashMode, false);
      held.current = next;
    }, 100);
  }, [thread, openTrashMode, row]);

  useEffect(
    () => () => {
      for (const k of held.current) unwatchConversation(k.thread, k.trashMode, false);
      held.current = [];
    },
    [],
  );
  return null;
}
