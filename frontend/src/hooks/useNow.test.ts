import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useSharedNow } from "./useNow";

describe("useSharedNow", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-10-18T07:00:00Z"));
  });
  afterEach(() => vi.useRealTimers());

  it("shares one timer aligned to :30 and :00 from a first subscription at :17", () => {
    const minute = Date.now();
    vi.setSystemTime(minute + 17_000);
    const first = renderHook(() => useSharedNow());
    const second = renderHook(() => useSharedNow());
    expect(vi.getTimerCount()).toBe(1);
    act(() => vi.advanceTimersByTime(12_999));
    expect(first.result.current).toBe(minute + 17_000);
    act(() => vi.advanceTimersByTime(1));
    expect(first.result.current).toBe(minute + 30_000);
    expect(second.result.current).toBe(first.result.current);
    first.unmount();
    expect(vi.getTimerCount()).toBe(1);
    act(() => vi.advanceTimersByTime(30_000));
    expect(second.result.current).toBe(minute + 60_000);
    second.unmount();
    expect(vi.getTimerCount()).toBe(0);
  });

  it("realigns after a tick arrives seven seconds late", () => {
    const minute = Date.now();
    const clock = renderHook(() => useSharedNow());
    // Change wall time without running timers, then deliver the scheduled tick.
    vi.setSystemTime(minute + 7_000);
    act(() => vi.advanceTimersByTime(30_000));
    expect(clock.result.current).toBe(minute + 37_000);
    act(() => vi.advanceTimersByTime(23_000));
    expect(clock.result.current).toBe(minute + 60_000);
    clock.unmount();
    expect(vi.getTimerCount()).toBe(0);
  });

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
