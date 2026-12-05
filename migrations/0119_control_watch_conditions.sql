-- 0119 (Stage B item 3): a watch on a condition the host checks itself, and a
-- halt held for one watch's wake.
--
-- A condition watch is a `control_watches` row whose `condition` holds the
-- normalized condition as JSON ({"kind": "ci_run" | "git_ref" | "path" |
-- "process" | "time", …}); NULL is an event watch, as before. The host reads
-- `condition_base` (what it read at registration: a ref's commit, a path's
-- size and modification time, a process's start time) and checks the
-- condition every `every_secs` until `deadline` (RFC 3339 UTC, at most 48 h
-- ahead); `next_check_at` is when the scheduler next looks, `probe_errors`
-- counts consecutive failed checks (three end the watch). `ended` is `met`,
-- `expired` or `failed` once the one control event saying so is written, and
-- `ended_event` is that event's id: both are written in the event's own
-- transaction, so a condition ends once.
ALTER TABLE control_watches ADD COLUMN condition TEXT;
ALTER TABLE control_watches ADD COLUMN condition_base TEXT;
ALTER TABLE control_watches ADD COLUMN every_secs INTEGER;
ALTER TABLE control_watches ADD COLUMN deadline TEXT;
ALTER TABLE control_watches ADD COLUMN next_check_at TEXT;
ALTER TABLE control_watches ADD COLUMN probe_errors INTEGER NOT NULL DEFAULT 0;
ALTER TABLE control_watches ADD COLUMN ended TEXT;
ALTER TABLE control_watches ADD COLUMN ended_event INTEGER;

-- `halt_held_for` is "<halt_id> <watch row id>": the halt with that id may be
-- released by that watch's wake and by no other. It is written in the same
-- statement as the halt it holds and honoured only while the slot's
-- `halt_id` is that id, so any later declaration voids it.
ALTER TABLE sessions ADD COLUMN halt_held_for TEXT;
