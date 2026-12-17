import { expect, it, vi } from "vitest";
import { ensureRandomUUID } from "../webviewCrypto";

it("supports a webview without randomUUID and preserves native implementations", () => {
  const getRandomValues = vi.fn((bytes: Uint8Array) => bytes.fill(255));
  const api = { getRandomValues } as unknown as Crypto;
  ensureRandomUUID(api);
  expect(api.randomUUID()).toBe("ffffffff-ffff-4fff-bfff-ffffffffffff");
  expect(getRandomValues).toHaveBeenCalledOnce();
  const native = crypto.randomUUID;
  ensureRandomUUID(crypto);
  expect(crypto.randomUUID).toBe(native);
});
