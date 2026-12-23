import { readFileSync } from "node:fs";
import path from "node:path";

import { describe, expect, test } from "vite-plus/test";

import { isValidEmail } from "../src/api/email.ts";

type Case = {
  address: string;
  valid: boolean;
  why: string;
};

function isCase(value: unknown): value is Case {
  if (typeof value !== "object" || value === null) return false;
  return (
    typeof Reflect.get(value, "address") === "string" &&
    typeof Reflect.get(value, "valid") === "boolean" &&
    typeof Reflect.get(value, "why") === "string"
  );
}

function loadCases(): Case[] {
  const fixturePath = path.resolve(
    import.meta.dirname,
    "../src-tauri/tests/fixtures/email-addresses.json",
  );
  const parsed: unknown = JSON.parse(readFileSync(fixturePath, "utf8"));
  if (!Array.isArray(parsed) || !parsed.every(isCase)) {
    throw new Error("email-addresses.json has unexpected shape");
  }
  return parsed;
}

describe("isValidEmail matches Rust fixture", () => {
  test("every case in email-addresses.json matches", () => {
    const cases = loadCases();
    expect(cases.length).toBeGreaterThan(0);
    for (const c of cases) {
      expect(isValidEmail(c.address), `${c.address} (${c.why})`).toBe(c.valid);
    }
  });
});
