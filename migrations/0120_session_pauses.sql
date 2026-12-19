-- 0120 (#199): a classic session's Pause, kept across a relaunch.
--
-- Until 0120 a Pause lived only in the live session's activity tracker, so a
-- relaunch of the app (an install, a crash, a quit) dropped it: the boot
-- passes started the session again and its wakes fired as if nobody had
-- paused it. A row here says the session is paused; it is written when the
-- Pause is latched and deleted when the Pause is released (a Send, Resume, a
-- controller's resume) or the session is closed. The live tracker stays the
-- authority while the session runs; the row is what a boot honours.
--
-- `paused_by` is 'user' or 'controller' (then `controller_session` and
-- `controller_slug` name it). `state` is the last reading taken while the
-- session ran (stopping | turn_in_flight | exit_unconfirmed | at_rest), for
-- display only — no safety decision reads it. `turn_participant_id` is the
-- participant that held the turn when the Pause was taken (the turn the Pause
-- cut), else NULL. `carried` is 1 once a boot found the row: the Pause
-- outlived a relaunch, and whatever the session held only in memory is gone.
CREATE TABLE session_pauses (
    session_id          TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    paused_at           TEXT NOT NULL,
    paused_by           TEXT NOT NULL,
    controller_session  TEXT,
    controller_slug     TEXT,
    state               TEXT NOT NULL,
    state_at            TEXT NOT NULL,
    turn_participant_id INTEGER,
    carried             INTEGER NOT NULL DEFAULT 0
);
