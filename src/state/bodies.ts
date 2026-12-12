import { getBodies } from "../api/client";
import type { MessageBody } from "../api/types";

const MAX_CACHED_BODIES = 200;
const bodies = new Map<number, MessageBody>();
const waiting = new Map<number, Promise<void>>();
let batch: { ids: number[]; done: Promise<void> } | null = null;

function cacheBody(body: MessageBody) {
  bodies.delete(body.id);
  bodies.set(body.id, body);
  if (bodies.size > MAX_CACHED_BODIES) {
    const oldest = bodies.keys().next().value;
    if (oldest !== undefined) bodies.delete(oldest);
  }
}

export function cachedBody(id: number): MessageBody | undefined {
  return bodies.get(id);
}

export function clearBodyCache() {
  bodies.clear();
}

async function fetchBodies(ids: number[]): Promise<void> {
  await Promise.resolve();
  batch = null;
  try {
    for (const b of await getBodies(ids)) cacheBody(b);
  } catch (err) {
    console.warn("load message bodies", ids, err);
  } finally {
    for (const i of ids) waiting.delete(i);
  }
}

export function loadBody(id: number): Promise<void> {
  if (bodies.has(id)) return Promise.resolve();
  const pending = waiting.get(id);
  if (pending) return pending;
  if (!batch) {
    const ids: number[] = [];
    batch = { ids, done: fetchBodies(ids) };
  }
  batch.ids.push(id);
  waiting.set(id, batch.done);
  return batch.done;
}
