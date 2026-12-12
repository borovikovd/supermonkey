import { useChrome } from "./chrome";
import { useQueries } from "./queries";

type ChromeState = ReturnType<typeof useChrome.getState>;

export function waitForQueries<T>(opts: {
  find: () => T | undefined;
  left: (s: ChromeState) => boolean;
  run: (found: T) => void;
  onAbort?: () => void;
  raf?: boolean;
}): (() => void) | null {
  const now = opts.find();
  if (now !== undefined) {
    opts.run(now);
    return null;
  }
  let frame = 0;
  let active = true;
  const stop = () => {
    if (!active) return;
    active = false;
    unsubQueries();
    unsubChrome();
    if (frame !== 0) cancelAnimationFrame(frame);
  };
  const check = () => {
    const found = opts.find();
    if (found === undefined) return;
    stop();
    opts.run(found);
  };
  const unsubChrome = useChrome.subscribe((s) => {
    if (!opts.left(s)) return;
    stop();
    opts.onAbort?.();
  });
  const unsubQueries = useQueries.subscribe(() => {
    if (opts.raf) {
      if (frame !== 0) cancelAnimationFrame(frame);
      frame = requestAnimationFrame(check);
    } else {
      check();
    }
  });
  return stop;
}

export function waitUntilQueries(ready: () => boolean): Promise<void> | null {
  if (ready()) return null;
  return new Promise<void>((resolve) => {
    const unsub = useQueries.subscribe(() => {
      if (!ready()) return;
      unsub();
      resolve();
    });
  });
}
