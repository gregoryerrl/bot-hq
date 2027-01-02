import { describe, it, expect, beforeEach } from "vitest";
import { CHAT_KEPT, useChatStore } from "./chat";
import type { AgentMessage } from "../lib/bindings";

function msg(id: number, session: string, content: string): AgentMessage {
  return {
    id,
    session_id: session,
    author: "brian",
    kind: "text",
    content,
    created_at: "2026-05-26T18:00:00Z",
  };
}

describe("chat store", () => {
  beforeEach(() => {
    useChatStore.setState(useChatStore.getInitialState());
  });

  it("setMessages replaces the list and sets watermark to last id", () => {
    useChatStore.getState().setMessages("s1", [msg(1, "s1", "a"), msg(3, "s1", "b")]);
    expect(useChatStore.getState().messages.s1).toHaveLength(2);
    expect(useChatStore.getState().watermarks.s1).toBe(3);
  });

  it("setMessages keeps the rows that came live after the page was read, and no others", () => {
    const { setMessages, applyBatch } = useChatStore.getState();
    setMessages("s1", [msg(1, "s1", "a"), msg(2, "s1", "b")]);
    applyBatch([msg(3, "s1", "live")]);
    setMessages("s1", [msg(2, "s1", "b")]);
    expect(useChatStore.getState().messages.s1.map((m) => m.id)).toEqual([2, 3]);
    expect(useChatStore.getState().watermarks.s1).toBe(3);
    setMessages("s1", [msg(2, "s1", "b"), msg(3, "s1", "live"), msg(4, "s1", "d")]);
    expect(useChatStore.getState().messages.s1.map((m) => m.id)).toEqual([2, 3, 4]);
  });

  describe("rows read further back, when the newest page is read again", () => {
    const rows = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, i) => msg(from + i, "s1", `${from + i}`));
    const ids = () => useChatStore.getState().messages.s1.map((m) => m.id);
    const to = (from: number, last: number) => rows(from, last).map((m) => m.id);

    it("stay for who reads among them, with what is known of older ones, and go for who does not", () => {
      const { setMessages, prependOlder } = useChatStore.getState();
      for (const more of [true, false]) {
        setMessages("s1", rows(101, 200), true);
        prependOlder("s1", rows(51, 100), more);
        setMessages("s1", rows(111, 210), true, true);
        expect(ids()).toEqual(to(51, 210));
        expect(useChatStore.getState().hasOlder.s1).toBe(more);
      }
      setMessages("s1", rows(112, 211), true);
      expect(ids()).toEqual(to(112, 211));
      expect(useChatStore.getState().hasOlder.s1).toBe(true);
    });

    it("go where the new page does not begin among them", () => {
      const { setMessages } = useChatStore.getState();
      setMessages("s1", rows(101, 200), true);
      setMessages("s1", rows(202, 300), true, true);
      expect(ids()).toEqual(to(202, 300));
    });

    it("go where the page begins among rows that came live after a gap, also when an earlier read failed", () => {
      const { setMessages, opened, applyBatch } = useChatStore.getState();
      setMessages("s1", rows(101, 200), true);
      // Opened again; nobody heard 201 to 249, and the page never comes.
      opened("s1");
      applyBatch(rows(250, 260));
      opened("s1");
      applyBatch(rows(261, 270));
      setMessages("s1", rows(255, 280), true, true);
      expect(ids()).toEqual(to(255, 280));
      // From then on it has none.
      applyBatch(rows(281, 290));
      setMessages("s1", rows(285, 295), true, true);
      expect(ids()).toEqual(to(255, 295));
    });

    it("may have older ones before them where no read has said so", () => {
      const { setMessages, prependOlder, opened, applyBatch } = useChatStore.getState();
      // The first read failed, and all that is held came live.
      opened("s1");
      applyBatch(rows(101, 200));
      opened("s1");
      setMessages("s1", rows(150, 210), true, true);
      expect(ids()).toEqual(to(101, 210));
      expect(useChatStore.getState().hasOlder.s1).toBe(true);
      prependOlder("s1", []);
      expect(useChatStore.getState().hasOlder.s1).toBe(false);
    });

    it("stay up to a bound once the chat is left, and the older ones can be read again", () => {
      const { setMessages, left } = useChatStore.getState();
      const last = CHAT_KEPT + 500;
      setMessages("s1", rows(501, last));
      left("s1");
      expect(ids()).toEqual(to(501, last));
      expect(useChatStore.getState().hasOlder.s1).toBe(false);
      setMessages("s1", rows(1, last));
      // Not while it is drawn: who reads far back stays there.
      setMessages("s1", rows(last - 99, last), true, true);
      expect(ids()).toEqual(to(1, last));
      left("s1");
      expect(ids()).toEqual(to(501, last));
      expect(useChatStore.getState().hasOlder.s1).toBe(true);
    });
  });

  it("applyBatch appends and advances watermark", () => {
    useChatStore.getState().setMessages("s1", [msg(1, "s1", "a")]);
    useChatStore.getState().applyBatch([msg(2, "s1", "b"), msg(3, "s1", "c")]);
    expect(useChatStore.getState().messages.s1).toHaveLength(3);
    expect(useChatStore.getState().watermarks.s1).toBe(3);
  });

  it("applyBatch dedupes messages with id <= watermark", () => {
    useChatStore.getState().setMessages("s1", [msg(1, "s1", "a"), msg(2, "s1", "b")]);
    // Duplicate id 2 + new id 3
    useChatStore.getState().applyBatch([msg(2, "s1", "dup"), msg(3, "s1", "c")]);
    expect(useChatStore.getState().messages.s1).toHaveLength(3);
    expect(useChatStore.getState().messages.s1[2].content).toBe("c");
  });

  it("clear drops a session", () => {
    useChatStore.getState().setMessages("s1", [msg(1, "s1", "a")], true);
    useChatStore.getState().opened("s1");
    useChatStore.getState().clear("s1");
    const { messages, hasOlder, wholeTo } = useChatStore.getState();
    expect([messages.s1, hasOlder.s1, wholeTo.s1]).toEqual([undefined, undefined, undefined]);
  });
});
