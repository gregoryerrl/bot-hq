import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useSharedNow } from "./useNow";

describe("useSharedNow", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-10-18T07:00:00Z"));
  });
  afterEach(() => vi.useRealTimers());

  it("is the current time for the first subscriber after a while without any", () => {
    const first = renderHook(() => useSharedNow());
    expect(first.result.current).toBe(Date.parse("2026-10-18T07:00:00Z"));
    first.unmount();
    vi.setSystemTime(new Date("2026-10-18T07:37:00Z"));
    const back = renderHook(() => useSharedNow());
    expect(back.result.current).toBe(Date.parse("2026-10-18T07:37:00Z"));
    act(() => vi.advanceTimersByTime(30_000));
    expect(back.result.current).toBe(Date.parse("2026-10-18T07:37:30Z"));
  });
});
