-- Keep unregistered CL rows without treating them as eligible for a Driver.
-- Legacy rows could represent either a registered repo-less project or a
-- previously unregistered one. Keep them eligible as in the project picker.
ALTER TABLE projects ADD COLUMN unregistered INTEGER NOT NULL DEFAULT 0
    CHECK (unregistered IN (0, 1));

-- The turn holder is cleared on halt. Retain the fact that the ring dealt
-- a turn even if it produced no channel rows or the transcript is pruned.
ALTER TABLE sessions ADD COLUMN has_worked INTEGER NOT NULL DEFAULT 0
    CHECK (has_worked IN (0, 1));
UPDATE sessions SET has_worked = 1 WHERE current_turn_participant_id IS NOT NULL;

CREATE TABLE project_drivers (
    session_id TEXT NOT NULL PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    project TEXT NOT NULL REFERENCES projects(name) ON UPDATE CASCADE ON DELETE CASCADE
        CHECK (project NOT IN ('_globals', 'projects')),
    ended_at TEXT
);
CREATE UNIQUE INDEX project_drivers_one_current ON project_drivers(project) WHERE ended_at IS NULL;
CREATE INDEX project_drivers_by_project ON project_drivers(project);

CREATE INDEX session_documents_project_page ON session_documents(session_id, updated_at DESC, id DESC);
CREATE INDEX session_documents_open_for_you ON session_documents(session_id, slug)
    WHERE kind = 'user_action' AND dismissed_at IS NULL;
