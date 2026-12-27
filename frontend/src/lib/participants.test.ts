import { describe, it, expect } from "vitest";
import {
  authorLabel,
  participantAccount,
  capabilityGapWarning,
  rosterAdvisory,
  participantLabelIndex,
  participantLabel,
  participantNameIndex,
  namedNotice,
  participantHueIndex,
  participantRuntime,
  participantSlugIndex,
  takenColors,
  slugOrdinal,
  slotKey,
  spawnSlotOf,
  UNKNOWN_PARTICIPANT,
  type ParticipantView,
} from "./participants";
import { authorColorClass } from "../components/authorColor";

function p(over: Partial<ParticipantView> = {}): ParticipantView {
  return {
    id: 1,
    slug: "hands",
    role_display_name: "HANDS",
    model_display_name: "Claude Opus 5",
    turn_position: 0,
    participation_mode: "active",
    color: null,
    label: null,
    effort: null,
    ultracode: null,
    effort_at_spawn: null,
    ultracode_at_spawn: null,
    spawn_knobs_recorded: false,
    account_dir_at_spawn: null,
    account_email_at_spawn: null,
    enabled: true,
    ...over,
  };
}

describe("participantAccount — the account chip (0090)", () => {
  it("prefers the email, falls back to the dir's last segment, says nothing without a snapshot", () => {
    expect(participantAccount(p())).toBeNull();
    expect(participantAccount(p({ account_dir_at_spawn: "" }))).toBeNull();
    expect(participantAccount(p({ account_dir_at_spawn: "/Users/me/.claude-acct-2/" }))).toEqual({
      text: ".claude-acct-2",
      title: "Claude config dir: /Users/me/.claude-acct-2",
    });
    expect(
      participantAccount(p({ account_dir_at_spawn: "", account_email_at_spawn: "one@example.com" })),
    ).toEqual({ text: "one@example.com", title: "Bills one@example.com (~/.claude)" });
    expect(
      participantAccount(
        p({ account_dir_at_spawn: "/Users/me/.claude-acct-2", account_email_at_spawn: "two@example.com" }),
      ),
    ).toEqual({ text: "two@example.com", title: "Bills two@example.com (/Users/me/.claude-acct-2)" });
  });
});

describe("participantLabel — the contract's display rule", () => {
  it("joins role and model with a middle dot", () => {
    expect(participantLabel(p())).toBe("HANDS · Claude Opus 5");
  });

  it("falls back to the model alone when the role is gone", () => {
    expect(participantLabel(p({ role_display_name: null }))).toBe(
      "Claude Opus 5",
    );
  });

  it("falls back to the role alone when no model is set", () => {
    expect(participantLabel(p({ model_display_name: null }))).toBe("HANDS");
  });

  it("falls back to the slug only when both are null", () => {
    // The one path that can put an internal key on screen, and only when there
    // is nothing else to say.
    expect(
      participantLabel(
        p({ role_display_name: null, model_display_name: null }),
      ),
    ).toBe("hands");
  });

  it("treats a blank display name as absent, not as a label", () => {
    // A whitespace-only name would otherwise render as an empty byline.
    expect(participantLabel(p({ role_display_name: "   " }))).toBe(
      "Claude Opus 5",
    );
  });
});

/**
 * rc3 **D20** (migration 0053) — the user's own name for a participant.
 *
 * **Mirrors `participant_display_name`'s case table** in
 * `src/storage/participants.rs` one-for-one rather than adding a happy path.
 * The two implement one rule on two surfaces, and until round-4 F1 only the
 * Rust one had a label branch at all: a named participant read as `Driver ·
 * Claude Opus 5` in the agent's own prompt roster and as `HANDS · Claude Opus
 * 5` everywhere in the UI. The blank cases are here because the divergence
 * that fix could re-create is a `"  "` label rendering `"  · Claude Opus 5"`
 * on screen while the prompt still says `EYES-2 · DeepSeek V4 Pro`.
 */
describe("participantLabel — the user's label (rc3 D20)", () => {
  it("replaces the role half and keeps the model suffix", () => {
    // What a participant RUNS is a different fact from what the user named it.
    expect(participantLabel(p({ label: "Driver" }))).toBe(
      "Driver · Claude Opus 5",
    );
  });

  it("stands alone when there is no model", () => {
    expect(
      participantLabel(p({ label: "Driver", model_display_name: null })),
    ).toBe("Driver");
  });

  it("wins over the role AND its ordinal", () => {
    // The ordinal exists to tell two participants of one role apart; a label
    // the user chose does that job better, so it replaces both halves at once.
    expect(
      participantLabel(
        p({ slug: "eyes-2", role_display_name: "EYES", label: "Skeptic" }),
      ),
    ).toBe("Skeptic · Claude Opus 5");
  });

  it("renders the label without its padding", () => {
    expect(
      participantLabel(
        p({
          slug: "eyes-2",
          role_display_name: "EYES",
          model_display_name: null,
          label: "  Skeptic  ",
        }),
      ),
    ).toBe("Skeptic");
  });

  it.each(["", "   ", "\t", "\n "])(
    "treats %o as absent, falling back to the ordinal",
    (blank) => {
      // A UI that writes `""` for an untouched input must not thereby erase
      // the participant's name. Same four cases as the Rust side.
      expect(
        participantLabel(
          p({
            slug: "eyes-2",
            role_display_name: "EYES",
            model_display_name: "DeepSeek V4 Pro",
            label: blank,
          }),
        ),
      ).toBe("EYES-2 · DeepSeek V4 Pro");
    },
  );
});

// The busy map is slot-keyed and chat rows are slug-authored: the status line
// needs the slug behind a slot key (smoke after relaunch, s-3158eb35).
describe("participantSlugIndex", () => {
  it("maps both key spaces to the participant's slug", () => {
    const slugs = participantSlugIndex([
      p(),
      p({ id: 2, slug: "eyes", role_display_name: "EYES", turn_position: 1 }),
    ]);
    expect(slugs[slotKey(0)]).toBe("hands");
    expect(slugs[slotKey(1)]).toBe("eyes");
    expect(slugs.hands).toBe("hands");
  });
});

describe("authorLabel", () => {
  const labels = participantLabelIndex([
    p(),
    p({
      id: 2,
      slug: "eyes",
      role_display_name: "EYES",
      model_display_name: "R2",
      turn_position: 1,
    }),
  ]);

  it("resolves a participant slug through the roster", () => {
    expect(authorLabel("hands", labels)).toBe("HANDS · Claude Opus 5");
    expect(authorLabel("eyes", labels)).toBe("EYES · R2");
  });

  it("names the non-participant authors without inventing a role", () => {
    expect(authorLabel("user", labels)).toBe("You");
    expect(authorLabel("system", labels)).toBe("System");
  });

  it("lets the roster win over a reserved word", () => {
    // A role could legitimately be slugged `user`; the session's own roster is
    // the authority on who its participants are.
    const shadowed = participantLabelIndex([p({ slug: "user" })]);
    expect(authorLabel("user", shadowed)).toBe("HANDS · Claude Opus 5");
  });

  it("names an unresolvable author without printing its slug", () => {
    // rc3 D10 kept legacy rows renderable — "brian and rain's history can be
    // legacy data" — and every one of them carries `author = 'brian'` or
    // `'rain'`. Falling back to the slug put exactly the two names the decision
    // removed back on screen, so an author the roster cannot back is named by
    // what is actually known about it: nothing.
    expect(authorLabel("departed", labels)).toBe(UNKNOWN_PARTICIPANT);
    expect(authorLabel("brian", labels)).toBe(UNKNOWN_PARTICIPANT);
    expect(authorLabel("rain", labels)).toBe(UNKNOWN_PARTICIPANT);
    expect(UNKNOWN_PARTICIPANT).not.toMatch(/brian|rain/i);
    // Still attributed — an empty byline would be its own defect.
    expect(authorLabel("departed", labels)).not.toBe("");
    expect(authorLabel(null, labels)).toBe("");
  });

  it("returns a STRING for an author that collides with Object.prototype", () => {
    // A bare index answers `labels["toString"]` out of the prototype, and a
    // function is not null-ish, so `??` would not catch it — the byline would
    // render a function body. Every surface resolves its author through here.
    for (const author of ["toString", "constructor", "valueOf"]) {
      expect(authorLabel(author, labels)).toBe(UNKNOWN_PARTICIPANT);
    }
    // …and a real roster row under such a slug still wins.
    const odd = participantLabelIndex([p({ slug: "toString" })]);
    expect(authorLabel("toString", odd)).toBe("HANDS · Claude Opus 5");
  });
});

describe("namedNotice", () => {
  const names = participantNameIndex([p(), p({ id: 2, slug: "eyes", role_display_name: "EYES", label: "operator" })]);

  it.each([
    ["⚠ hands's context is at 91 %", "⚠ HANDS's context is at 91 %"],
    ["⚠ hands's context is at 310,000 of 367,000 tokens", "⚠ HANDS's context is at 310,000 of 367,000 tokens"],
    ["⚠ [bot-hq] eyes hit a provider limit", "⚠ [bot-hq] operator hit a provider limit"],
    ["⚠ transient error on hands's turn (x) — retrying", "⚠ transient error on HANDS's turn (x) — retrying"],
    ["⏳ hands has been on one turn for 40 min", "⏳ HANDS has been on one turn for 40 min"],
    ["⏸ Paused while hands held the turn (4s in)", "⏸ Paused while HANDS held the turn (4s in)"],
    [
      "[System: eyes started a turn on its own while hands held the turn — it was stopped]",
      "[System: operator started a turn on its own while HANDS held the turn — it was stopped]",
    ],
    ["[System: a turn hands started on its own ended]", "[System: a turn HANDS started on its own ended]"],
    ["hands was removed from the active session.", "HANDS was removed from the active session."],
  ])("names the participant where bot-hq's sentence puts it: %j", (content, shown) => {
    expect(namedNotice(content, names)).toBe(shown);
  });

  it.each([
    "Delegated message from driver of s-drv:\n\nhands's work\nhands held the turn",
    "Direct command result for hands: echo eyes's",
    "[System: driver's temporary halt expired]",
    "[System: toString's turn ended]",
    "The gate in your hands is open",
  ])("leaves every other word as it is: %j", (content) => {
    expect(namedNotice(content, names)).toBe(content);
  });
});

describe("the two runtime key spaces", () => {
  // Two of the backend's runtime payloads are a frozen fixed pair naming TURN
  // SLOTS (`SessionActivityEvent.slot0_busy` / `SessionRuntime.slot0_health`,
  // filled from `slugs.get(0)` / `participants.get(0)`), while the live
  // `session:agent_health` / `session:agent_context` events key by the
  // participant's slug. Both have to reach the same participant.
  const first = p({
    slug: "eyes",
    role_display_name: "EYES",
    turn_position: 0,
  });
  const second = p({
    id: 2,
    slug: "eyes-2",
    role_display_name: "EYES",
    model_display_name: "DeepSeek R2",
    turn_position: 1,
  });
  const ROSTER = [first, second];

  it("keeps a slot key from ever colliding with a slug", () => {
    // `slugify` (src/storage/participants.rs) emits `[a-z0-9-]` only, trimmed
    // of leading dashes and never empty — so a key outside that alphabet can
    // share one map with slugs and neither space can overwrite the other.
    expect(slotKey(0)).toBe("#slot0");
    expect(slotKey(1)).not.toBe(slotKey(0));
    for (const k of [slotKey(0), slotKey(1), slotKey(2)]) {
      expect(k).not.toMatch(/^[a-z0-9-]+$/);
    }
  });

  it("resolves a participant's runtime state through EITHER key space", () => {
    // The backfill seeds health by slot; the live event seeds it by slug. A
    // reader keyed to one space alone goes blank the moment the other produces.
    expect(
      participantRuntime({ [slotKey(0)]: "stalled" }, ROSTER, first),
    ).toBe("stalled");
    expect(participantRuntime({ eyes: "dead" }, ROSTER, first)).toBe("dead");
    expect(participantRuntime({ [slotKey(1)]: "dead" }, ROSTER, second)).toBe(
      "dead",
    );
  });

  it("prefers the live slug over the snapshot slot", () => {
    // The slug comes from an event, the slot key from a mount-time snapshot.
    expect(
      participantRuntime(
        { eyes: "running", [slotKey(0)]: "dead" },
        ROSTER,
        first,
      ),
    ).toBe("running");
  });

  it("reads nothing for a participant nothing has reported", () => {
    expect(
      participantRuntime({ "eyes-2": "dead" }, ROSTER, first),
    ).toBeUndefined();
    expect(participantRuntime(undefined, ROSTER, first)).toBeUndefined();
    // A third participant has no slot on the wire at all (the pair reports 0
    // and 1) — it resolves by slug once the live events supply one.
    const third = p({ id: 3, slug: "hands-2", turn_position: 2 });
    const trio = [...ROSTER, third];
    expect(
      participantRuntime({ [slotKey(0)]: "dead" }, trio, third),
    ).toBeUndefined();
    expect(participantRuntime({ "hands-2": "running" }, trio, third)).toBe(
      "running",
    );
  });

  it("indexes a label under BOTH keys, so one lookup serves either producer", () => {
    // This is what lets `authorLabel` be the single lookup for the chat byline
    // (slug-keyed) and the turn-status line (slot-keyed) at once.
    const labels = participantLabelIndex(ROSTER);
    expect(labels["eyes"]).toBe("EYES · Claude Opus 5");
    expect(labels[slotKey(0)]).toBe("EYES · Claude Opus 5");
    // `EYES-2`, not `EYES` — this fixture is exactly the case rc3 D20 fixes:
    // two participants of one role, which used to render the same string in the
    // same colour on every surface.
    expect(labels[slotKey(1)]).toBe("EYES-2 · DeepSeek R2");
    expect(authorLabel(slotKey(0), labels)).toBe("EYES · Claude Opus 5");
  });
});

describe("spawnSlotOf — a slot is a place in the SPAWNABLE roster", () => {
  // `turn_position` counts every roster row (`insert_roster` writes the
  // un-filtered enumerate index), while both slot-shaped producers index
  // `spawnable(roster)` — `SessionHandle.participants.get(0)/.get(1)` in
  // `get_session_runtime`, and `slugs.get(0)/.get(1)` in `ActivityTracker`.
  // The two agree only while every row is spawnable.
  const hands = p({ id: 1, slug: "hands", turn_position: 0 });
  const eyes = p({
    id: 2,
    slug: "eyes",
    role_display_name: "EYES",
    turn_position: 1,
  });

  it("is the turn position when every row spawns", () => {
    expect(spawnSlotOf([hands, eyes], hands)).toBe(0);
    expect(spawnSlotOf([hands, eyes], eyes)).toBe(1);
  });

  it("closes the gap a disabled row leaves, instead of shifting everyone", () => {
    // `spawnable` drops `enabled = 0`, so the row at turn position 1 IS the
    // backend's slot 0. Keying off `turn_position` would look up `#slot1`,
    // which nothing fills, and hand `#slot0` to the row that is not running.
    const roster = [{ ...hands, enabled: false }, eyes];
    expect(spawnSlotOf(roster, eyes)).toBe(0);
    expect(spawnSlotOf(roster, roster[0])).toBeNull();
  });

  it("gives an on_demand row no slot either", () => {
    // Nothing wakes one yet (rc3 D1), so `spawnable` excludes it for the same
    // reason: no subprocess, nothing to report.
    const specialist = p({
      id: 3,
      slug: "specialist",
      turn_position: 0,
      participation_mode: "on_demand",
    });
    const roster = [specialist, hands, eyes];
    expect(spawnSlotOf(roster, specialist)).toBeNull();
    expect(spawnSlotOf(roster, hands)).toBe(0);
    expect(spawnSlotOf(roster, eyes)).toBe(1);
  });

  it("keeps a summonable participant in the slot count", () => {
    // An `on_mention` participant IS spawned (rc3 D17) — the user can hand it
    // the next turn by name, and a summons cannot reach a process that was
    // never started — so it takes a slot like anyone else.
    const summonable = p({ id: 4, slug: "advisor", participation_mode: "on_mention" });
    expect(spawnSlotOf([summonable, eyes], eyes)).toBe(1);
  });

  it("does not hand one participant's runtime state to another", () => {
    // The defect in one assertion: the backfill reports `slot0_health` for its
    // slot 0, which here is EYES. Reading by turn position showed it on the
    // disabled row and left EYES blank.
    const roster = [{ ...hands, enabled: false }, eyes];
    const health = { [slotKey(0)]: "stalled" };
    expect(participantRuntime(health, roster, eyes)).toBe("stalled");
    expect(participantRuntime(health, roster, roster[0])).toBeUndefined();
  });

  it("labels the slot key after the participant that actually fills it", () => {
    const roster = [{ ...hands, enabled: false }, eyes];
    const labels = participantLabelIndex(roster);
    expect(labels[slotKey(0)]).toBe("EYES · Claude Opus 5");
    // The non-running row is still nameable by its own slug.
    expect(labels["hands"]).toBe("HANDS · Claude Opus 5");
  });
});

describe("capabilityGapWarning — rc3 D11", () => {
  const READ_ONLY = { capabilities: ["read_channel", "post_channel"] };
  const EDITOR = { capabilities: ["read_channel", "edit_files"] };

  it("warns when the union holds no edit_files", () => {
    expect(capabilityGapWarning([READ_ONLY])).toMatch(
      /no participant can edit files/i,
    );
  });

  it("warns the same way for two of the SAME role", () => {
    // Duplicate roles are not blocked and not special-cased — this is simply
    // one roster whose union is missing the box.
    expect(capabilityGapWarning([READ_ONLY, READ_ONLY])).toMatch(
      /no participant can edit files/i,
    );
  });

  it("is silent as soon as ONE participant holds edit_files", () => {
    expect(capabilityGapWarning([READ_ONLY, EDITOR])).toBeNull();
    expect(capabilityGapWarning([EDITOR])).toBeNull();
  });

  it("names what the SET cannot do, never who the roles are", () => {
    const msg = capabilityGapWarning([READ_ONLY])!;
    expect(msg).toMatch(/review, but nothing in it can act/i);
    expect(msg).not.toMatch(/reviewer|EYES|HANDS|brian|rain/i);
  });

  it("says nothing about an empty roster", () => {
    expect(capabilityGapWarning([])).toBeNull();
  });
});

// ===========================================================================
// rc3 D20 — two participants of one role must not render identically
// ===========================================================================

describe("participantLabel ordinals", () => {
  const eyes = {
    slug: "eyes",
    role_display_name: "EYES",
    model_display_name: "DeepSeek V4 Pro",
    label: null,
  };

  it("numbers the second participant of a role", () => {
    // The reported case: two reviewers, one role, one model, one colour.
    expect(participantLabel(eyes)).toBe("EYES · DeepSeek V4 Pro");
    expect(participantLabel({ ...eyes, slug: "eyes-2" })).toBe(
      "EYES-2 · DeepSeek V4 Pro",
    );
    expect(participantLabel({ ...eyes, slug: "eyes-3" })).toBe(
      "EYES-3 · DeepSeek V4 Pro",
    );
  });

  it("leaves the first of a role alone", () => {
    // The common case — one reviewer — must read exactly as it did.
    expect(participantLabel({ ...eyes, slug: "eyes" })).toBe(
      "EYES · DeepSeek V4 Pro",
    );
    expect(slugOrdinal("eyes")).toBeNull();
    expect(slugOrdinal("code-reviewer")).toBeNull();
    expect(slugOrdinal("eyes-1")).toBeNull();
  });

  it("gives the two of them different colours, which is the point", () => {
    // `authorColor` hashes the LABEL, so identical labels were identical hues.
    // The ordinal is what separates them; no second mechanism is needed.
    const a = authorColorClass(participantLabel(eyes));
    const b = authorColorClass(participantLabel({ ...eyes, slug: "eyes-2" }));
    expect(a).not.toBe(b);
  });

  it("numbers the role, never the model", () => {
    // Two models are not "the second EYES" — with no role there is nothing to
    // number, and the label falls through as before.
    expect(
      participantLabel({ ...eyes, slug: "eyes-2", role_display_name: null }),
    ).toBe("DeepSeek V4 Pro");
    expect(
      participantLabel({
        slug: "eyes-2",
        role_display_name: null,
        model_display_name: null,
        label: null,
      }),
    ).toBe("eyes-2");
  });
});

// ===========================================================================
// rc3 D20 — colour ROTATES, so a session cannot render two the same
// ===========================================================================

describe("participantHueIndex", () => {
  const roster = (n: number) =>
    Array.from({ length: n }, (_, i) =>
      p({
        id: i + 1,
        slug: i === 0 ? "hands" : i === 1 ? "eyes" : `eyes-${i}`,
        role_display_name: i === 0 ? "HANDS" : "EYES",
        turn_position: i,
      }),
    );

  it("gives every participant of a full roster its own hue", () => {
    // The reported bug: "HANDS and EYES-2 have the same color." The palette held
    // two hues against a roster of three, so a collision was CERTAIN — pigeonhole,
    // not luck. Four is the dialog's cap, so four hues is the whole fix for
    // certainty; rotation is what removes the chance.
    for (const n of [2, 3, 4]) {
      const hues = Object.values(participantHueIndex(roster(n)));
      expect(hues).toHaveLength(n);
      expect(new Set(hues).size).toBe(n);
    }
  });

  it("assigns by roster position, not by hashing the label", () => {
    // Rotation is a property of the ASSIGNMENT. A hash is stable and only
    // probably distinct, which is what shipped and what collided.
    const hues = participantHueIndex(roster(3));
    const labels = Object.keys(hues);
    expect(hues[labels[0]]).not.toBe(hues[labels[1]]);
    expect(hues[labels[1]]).not.toBe(hues[labels[2]]);
    expect(hues[labels[0]]).not.toBe(hues[labels[2]]);
  });

  it("keeps a picked hue out of the rotation (feedback #11/#12)", () => {
    // The leftover: the rotation ran by roster position whatever was picked,
    // so participant 1 rotated onto the orange participant 3 had picked.
    const r = roster(3);
    r[2] = { ...r[2], color: "Orange" };
    const hues = Object.values(participantHueIndex(r));
    expect(hues[2]).toBe("text-author-orange");
    expect(new Set(hues).size).toBe(3);
  });

  it("numbers the rotation among the unpicked, so a full roster never repeats a hue (EYES P10)", () => {
    // By roster position, participants 7 and 8 rotated onto Sky and Pink —
    // the two hues participants 3 and 6 had picked.
    const r = roster(8);
    r[2] = { ...r[2], color: "Pink" };
    r[5] = { ...r[5], color: "Sky" };
    expect(new Set(Object.values(participantHueIndex(r))).size).toBe(8);
  });

  it("takenColors names who holds each picked colour, never the row asking", () => {
    const rows = [{ color: "Orange" }, { color: null }, { color: " cyan " }];
    expect([...takenColors(rows, 1)]).toEqual([["Orange", 1], ["Cyan", 3]]);
    expect(takenColors(rows, 0).has("Orange")).toBe(false);
  });

  it("is what authorColorClass prefers when it has one", () => {
    const hues = participantHueIndex(roster(3));
    const [first, , third] = Object.keys(hues);
    // With the map, the roster's answer wins.
    expect(authorColorClass(first, hues)).toBe(hues[first]);
    expect(authorColorClass(third, hues)).toBe(hues[third]);
    // Without it the hash still answers — a surface showing one author at a
    // time (a dashboard tile) has no roster and must still get a colour.
    expect(authorColorClass(first)).toMatch(/^text-author-/);
  });
});

describe("rosterAdvisory — round 8", () => {
  const HANDS = { id: 1, display_name: "HANDS", capabilities: ["read_channel", "edit_files"] };
  const EYES = { id: 2, display_name: "EYES", capabilities: ["read_channel", "file_finding"] };
  const READ_ONLY = { id: 3, display_name: "ADVISOR", capabilities: ["read_channel"] };

  it("keeps the D11 gap as the first word", () => {
    expect(rosterAdvisory([READ_ONLY])).toMatch(/no participant can edit files/i);
  });

  it("says nothing about a solo executor — the product default", () => {
    expect(rosterAdvisory([HANDS])).toBeNull();
  });

  it("warns a roster of two with no reviewer, and names a duplicated role", () => {
    // The `hands` + `hands-2` session: two executors, nobody to file findings.
    const msg = rosterAdvisory([HANDS, HANDS])!;
    expect(msg).toMatch(/no participant can file findings/i);
    expect(msg).toMatch(/HANDS picked more than once/);
    expect(msg).toMatch(/HANDS-2/);
  });

  it("is silent for the executor + reviewer pair", () => {
    expect(rosterAdvisory([HANDS, EYES])).toBeNull();
  });

  it("notes a duplicate even when a reviewer is present", () => {
    expect(rosterAdvisory([HANDS, EYES, EYES])).toMatch(/EYES picked more than once/);
  });
});
