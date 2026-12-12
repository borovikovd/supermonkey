import { describe, expect, test } from "vite-plus/test";

import { isValidEmail } from "./compose-session";

describe("isValidEmail", () => {
  test("matches Rust ASCII local-part and international domain rules", () => {
    expect(isValidEmail("kim@kite.test")).toBe(true);
    expect(isValidEmail("o'brien_1-x+tag@kite.test")).toBe(true);
    expect(isValidEmail("kim@例え.テスト")).toBe(true);
    expect(isValidEmail("josé@kite.test")).toBe(false);
    expect(isValidEmail("kim\x7f@kite.test")).toBe(false);
    expect(isValidEmail("kim..lee@kite.test")).toBe(false);
    expect(isValidEmail("kim@kite")).toBe(false);
  });
});
