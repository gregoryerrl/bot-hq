//! `projects` table: CL-index foreign-key parent + per-project working-repo /
//! cl_path resolution.

use super::*;
use std::path::PathBuf;

/// Full column projection for a `Project` — shared by every read so they can't
/// drift (mirrors `sessions.rs::SESSION_COLUMNS`).
const PROJECT_SELECT: &str = "SELECT p.name, p.display_name, p.working_repo_path, p.description, p.created_at, p.cl_path,
    p.unregistered = 0 AND p.name NOT IN ('_globals', 'projects') AS registered,
    d.session_id AS driver_session_id,
    CASE WHEN d.session_id IS NULL THEN 0 WHEN s.has_worked THEN 1 ELSE EXISTS(
        SELECT 1 FROM messages m WHERE m.session_id = d.session_id
        AND m.participant_id IS NOT NULL AND m.kind IN ('text', 'tool_use', 'tool_result')
    ) END AS driver_worked
    FROM projects p
    LEFT JOIN project_drivers d ON d.project = p.name AND d.ended_at IS NULL AND p.unregistered = 0
    LEFT JOIN sessions s ON s.id = d.session_id";

impl Storage {
    /// Supply the index's FK parent for a discovered CL folder, without
    /// changing any metadata the user already registered for that project.
    pub async fn ensure_project(&self, name: &str) -> Result<()> {
        sqlx::query("INSERT INTO projects (name, display_name, created_at) VALUES (?, ?, ?) ON CONFLICT(name) DO NOTHING")
            .bind(name).bind(name).bind(now_utc()).execute(&self.pool).await
            .with_context(|| format!("ensuring CL project {name}"))?;
        Ok(())
    }

    /// Upsert a project. Used by the project-registration flow and by the
    /// startup backfill (which auto-creates a row for every projects/<name>
    /// directory it scans).
    ///
    /// `None` for `working_repo_path`, `description`, or `cl_path` PRESERVES
    /// the existing value on conflict (via COALESCE). Pass `Some("")` to
    /// explicitly clear (except for `cl_path` where `Some("")` is also treated
    /// as "use the default convention" by readers — see [`cl_path_for_project`]).
    /// `display_name` is always overwritten because the startup loop passes
    /// the directory name and that's the truth post-rename.
    pub async fn upsert_project(
        &self,
        name: &str,
        display_name: &str,
        working_repo_path: Option<&str>,
        description: Option<&str>,
        cl_path: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO projects (name, display_name, working_repo_path, description, cl_path, created_at) \
             VALUES (?, ?, ?, ?, ?, ?) \
             ON CONFLICT(name) DO UPDATE SET \
                display_name = excluded.display_name, \
                working_repo_path = COALESCE(excluded.working_repo_path, projects.working_repo_path), \
                description = COALESCE(excluded.description, projects.description), \
                cl_path = COALESCE(excluded.cl_path, projects.cl_path)",
        )
        .bind(name)
        .bind(display_name)
        .bind(working_repo_path)
        .bind(description)
        .bind(cl_path)
        .bind(now_utc())
        .execute(&self.pool)
        .await
        .with_context(|| format!("upserting project {name}"))?;
        Ok(())
    }

    /// Register a new or explicitly unregistered project in one statement.
    /// Concurrent registrations cannot replace the winner's metadata.
    /// `false` means the name is already registered.
    pub async fn claim_project(&self, name: &str, working_repo_path: Option<&str>, description: Option<&str>) -> Result<bool> {
        let made = sqlx::query(
            "INSERT INTO projects (name, display_name, working_repo_path, description, created_at) VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT(name) DO UPDATE SET
                working_repo_path = excluded.working_repo_path,
                description = COALESCE(excluded.description, projects.description),
                unregistered = 0
             WHERE projects.unregistered = 1",
        )
        .bind(name)
        .bind(name)
        .bind(working_repo_path)
        .bind(description)
        .bind(now_utc())
        .execute(&self.pool)
        .await
        .with_context(|| format!("registering project {name}"))?;
        Ok(made.rows_affected() == 1)
    }

    /// Soft-unregister: clear `cl_path` + `working_repo_path` but KEEP the
    /// projects row and all child rows (cl_index, cl_folders, cl_reads). The
    /// folder reverts to "just a folder" in the tree but its descriptions
    /// stay so the user can re-register without losing context.
    pub async fn unregister_project(&self, name: &str) -> Result<()> {
        let mut conn = self.pool.acquire().await?;
        Self::unregister_project_on(&mut conn, name).await
    }

    async fn unregister_project_on(conn: &mut sqlx::SqliteConnection, name: &str) -> Result<()> {
        sqlx::query("UPDATE projects SET cl_path = NULL, working_repo_path = NULL, unregistered = 1 WHERE name = ?")
            .bind(name)
            .execute(conn)
            .await
            .with_context(|| format!("unregistering project {name}"))?;
        Ok(())
    }

    /// The runtime has already stopped. Publish the end of its designation
    /// and, for an unregister, the registry change together.
    pub(crate) async fn close_project_driver_after_stop(&self, id: &str, unregister: Option<&str>) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::close_session_on(&mut tx, id, true).await?;
        if let Some(project) = unregister {
            Self::unregister_project_on(&mut tx, project).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Only an explicit registration clears the unregistered marker.
    pub async fn mark_project_registered(&self, name: &str) -> Result<()> {
        sqlx::query("UPDATE projects SET unregistered = 0 WHERE name = ?")
            .bind(name)
            .execute(&self.pool)
            .await
            .with_context(|| format!("marking project {name} registered"))?;
        Ok(())
    }

    /// Attach an open session to its project. Both uniqueness constraints are
    /// enforced by SQLite. An ended association can only be revived in place.
    pub async fn link_project_driver(&self, project: &str, session_id: &str) -> Result<bool> {
        let mut conn = self.pool.acquire().await?;
        Self::link_project_driver_on(&mut conn, project, session_id).await
    }

    pub(crate) async fn link_project_driver_on(
        conn: &mut sqlx::SqliteConnection,
        project: &str,
        session_id: &str,
    ) -> Result<bool> {
        let result = sqlx::query(
            "INSERT INTO project_drivers (project, session_id)
             SELECT p.name, s.id FROM projects p CROSS JOIN sessions s
             WHERE p.name = ? AND p.unregistered = 0 AND p.name NOT IN ('_globals', 'projects')
             AND s.id = ? AND s.closed_at IS NULL AND s.archived = 0
             ON CONFLICT(session_id) DO UPDATE SET ended_at = NULL
             WHERE project_drivers.project = excluded.project AND project_drivers.ended_at IS NOT NULL",
        )
        .bind(project)
        .bind(session_id)
        .execute(conn)
        .await
        .with_context(|| format!("linking Driver {session_id} to project {project}"))?;
        Ok(result.rows_affected() != 0)
    }

    /// Keep the session, snapshot, and designation together. A losing or
    /// failed attempt must not leave an extra ordinary controller behind.
    pub(crate) async fn create_project_driver_record(
        &self, project: &str, id: &str, title: &str, working_repo_path: Option<&str>,
        draft: &ParticipantDraft,
    ) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let role = Self::role_by_id_on(&mut tx, draft.role_id).await?
            .context("the Driver role no longer exists")?;
        let grants: Vec<String> = serde_json::from_str(&role.capabilities)?;
        anyhow::ensure!(!role.archived && role.participation_mode == MODE_ACTIVE
            && grants.iter().any(|grant| grant == CONTROL_GRANT),
            "the Driver role must be active and hold application control");
        Self::insert_session_on(&mut tx, id, title, working_repo_path).await?;
        Self::insert_roster_on(&mut tx, id, std::slice::from_ref(draft), &[role], None).await?;
        anyhow::ensure!(Self::link_project_driver_on(&mut tx, project, id).await?,
            "the project is no longer eligible for a Driver");
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn current_project_driver(&self, project: &str) -> Result<Option<String>> {
        Ok(sqlx::query_scalar("SELECT session_id FROM project_drivers WHERE project = ? AND ended_at IS NULL")
            .bind(project).fetch_optional(&self.pool).await?)
    }

    pub(crate) async fn has_unworked_project_driver(&self, session_id: &str) -> Result<bool> {
        let worked: Option<bool> = sqlx::query_scalar(&format!(
            "SELECT driver_worked FROM ({PROJECT_SELECT}) WHERE driver_session_id = ?"
        )).bind(session_id).fetch_optional(&self.pool).await?;
        Ok(worked == Some(false))
    }

    /// Reconcile a configured direct checkout before a runtime can use it.
    /// An unset project path leaves an adopted checkout alone. An explicit
    /// empty string clears an unstarted Driver's binding. A saved conversation,
    /// checkout anchor, or earlier runtime work pins the existing folder.
    pub(crate) async fn sync_project_driver_repo(&self, session_id: &str) -> Result<bool> {
        let change = sqlx::query(
            "UPDATE sessions AS s SET working_repo_path = repo.path
             FROM (
                 SELECT CASE WHEN trim(p.working_repo_path, ' ' || char(9, 10, 11, 12, 13)) <> ''
                             THEN p.working_repo_path END AS path
                 FROM project_drivers d JOIN projects p ON p.name = d.project
                 WHERE d.session_id = ?1 AND d.ended_at IS NULL AND p.unregistered = 0
                   AND p.working_repo_path IS NOT NULL
             ) repo
             WHERE s.id = ?1 AND s.base_repo_path IS NULL AND s.closed_at IS NULL
               AND s.archived = 0 AND s.working_repo_path IS NOT repo.path
               AND s.session_start_sha IS NULL AND s.has_worked = 0
               AND NOT EXISTS (
                   SELECT 1 FROM session_participants p
                   WHERE p.session_id = s.id AND p.claude_session_id IS NOT NULL
               )
               AND NOT EXISTS (
                   SELECT 1 FROM messages m WHERE m.session_id = s.id
                   AND (m.kind = 'boot' OR
                        (m.participant_id IS NOT NULL AND m.kind IN ('text', 'tool_use', 'tool_result')))
               )",
        ).bind(session_id).execute(&self.pool).await?;
        Ok(change.rows_affected() != 0)
    }

    /// Current Drivers and their historical associations share this lookup.
    /// A historical association supplies project membership, never authority.
    pub async fn project_driver_association(&self, session_id: &str) -> Result<Option<(String, bool)>> {
        Ok(sqlx::query_as("SELECT project, ended_at IS NULL FROM project_drivers WHERE session_id = ?")
            .bind(session_id)
            .fetch_optional(&self.pool)
            .await?)
    }

    /// Hard-delete a project: removes the `projects` row, which CASCADES (FK
    /// `ON DELETE CASCADE`, `foreign_keys` pragma is on) to `cl_index` +
    /// `cl_folders`, and `cl_reads` via its FK to `cl_index`. `cl_atoms` is an
    /// FTS5 table with no FK, so its rows are deleted here by name (feedback
    /// #49: two deleted projects left 116 atoms behind, still answering
    /// retrieval). The on-disk CL directory is NOT touched here — the command
    /// layer decides that, and only for managed default-convention dirs (never
    /// a custom `cl_path` / repo).
    pub async fn delete_project(&self, name: &str) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM projects WHERE name = ?")
            .bind(name)
            .execute(&mut *tx)
            .await
            .with_context(|| format!("deleting project {name}"))?;
        sqlx::query("DELETE FROM cl_atoms WHERE project_id = ?")
            .bind(name)
            .execute(&mut *tx)
            .await
            .with_context(|| format!("deleting the atoms of project {name}"))?;
        tx.commit().await?;
        Ok(())
    }

    /// Atoms whose project has neither a `projects` row nor any `cl_index` row
    /// — left behind by a delete or rename before 0049 repointed them, and by
    /// nothing since. Runs at startup; returns how many went. `cl_atoms` has no
    /// FK to lean on (an FTS5 table), so this is the sweep.
    pub async fn purge_orphan_atoms(&self) -> Result<u64> {
        let res = sqlx::query(
            "DELETE FROM cl_atoms WHERE project_id NOT IN (SELECT name FROM projects) \
             AND project_id NOT IN (SELECT DISTINCT project_id FROM cl_index)",
        )
        .execute(&self.pool)
        .await
        .context("purging orphan CL atoms")?;
        Ok(res.rows_affected())
    }

    /// Rename a project: repoint the `projects` row name + display_name and all
    /// child CL rows (`cl_index`, `cl_folders`) from `old` to `new`. The FK is
    /// `ON DELETE CASCADE` only (no `ON UPDATE CASCADE`), so children are
    /// repointed explicitly; `PRAGMA defer_foreign_keys` holds the constraint
    /// until commit so update order doesn't matter. `cl_reads` rides along
    /// unchanged (it keys on `cl_index.id`, not the project name).
    pub async fn rename_project(&self, old: &str, new: &str, new_display: &str) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("PRAGMA defer_foreign_keys = ON")
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE projects SET name = ?, display_name = ? WHERE name = ?")
            .bind(new)
            .bind(new_display)
            .bind(old)
            .execute(&mut *tx)
            .await
            .with_context(|| format!("renaming project {old} -> {new}"))?;
        sqlx::query("UPDATE cl_index SET project_id = ? WHERE project_id = ?")
            .bind(new)
            .bind(old)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE cl_folders SET project_id = ? WHERE project_id = ?")
            .bind(new)
            .bind(old)
            .execute(&mut *tx)
            .await?;
        // `cl_atoms` has no FK (FTS5): repointed by name, like the rest
        // (feedback #49 — a renamed project's atoms kept the old name and
        // stopped answering retrieval for the new one).
        sqlx::query("UPDATE cl_atoms SET project_id = ? WHERE project_id = ?")
            .bind(new)
            .bind(old)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Resolve a project's CL root. `_globals` maps to the CL dir
    /// (`<data_dir>/library/`). Otherwise: uses `cl_path` from the projects row
    /// if set, else falls back to the default convention
    /// `<data_dir>/library/projects/<name>/` (via [`crate::paths::Paths::project_dir`]).
    /// Missing rows also fall back to the convention so callers can use the
    /// helper uniformly without pre-checking existence.
    pub async fn cl_path_for_project(&self, data_dir: &Path, project: &str) -> Result<PathBuf> {
        let paths = crate::paths::Paths::for_data_dir(data_dir.to_path_buf());
        if project == Project::GLOBALS {
            return Ok(paths.cl_dir);
        }
        let row = self.get_project(project).await?;
        match row.and_then(|r| r.cl_path) {
            Some(p) if !p.is_empty() => Ok(PathBuf::from(p)),
            _ => Ok(paths.project_dir(project)),
        }
    }

    /// Set `working_repo_path` for a project ONLY if it's currently NULL or
    /// empty, so the convention (`~/Projects/<name>`) can populate an unset
    /// project without clobbering a value the user deliberately set.
    ///
    /// **No caller yet — the startup backfill this was written for was never
    /// built.** Kept rather than deleted because the intent is the useful part
    /// and `git rm` buries it; audited 2026-08-17 (round 6, G2). Before wiring
    /// one, note that a project's `working_repo_path` does NOT feed a session's:
    /// `create_session` binds the session column from its own `repo_path`
    /// argument, and the create dialog is what resolves a selected project to a
    /// path (`Dashboard.tsx`, `adHocRepo || proj?.working_repo_path`). Only
    /// three project rows are unset (`_globals`, a client project, `test-folder`), none of
    /// them real repos — so the backfill's practical value is near zero and that
    /// is the reason it stays unwritten, not an oversight.
    pub async fn set_project_working_repo_path_if_unset(
        &self,
        name: &str,
        path: &str,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE projects SET working_repo_path = ? \
             WHERE name = ? AND (working_repo_path IS NULL OR working_repo_path = '')",
        )
        .bind(path)
        .bind(name)
        .execute(&self.pool)
        .await
        .with_context(|| format!("setting working_repo_path for {name}"))?;
        Ok(())
    }

    /// Resolve the registered project whose `working_repo_path` points at
    /// `path`. Paths are canonicalized before comparing (falling back to the
    /// raw path when canonicalization fails, e.g. the dir is gone) so
    /// symlinks and `./`-style variants can't defeat the match. Returns
    /// `None` unless EXACTLY ONE project matches — two projects sharing a
    /// repo is ambiguous, logged, and treated as no-match so the caller's
    /// fallback applies.
    pub async fn project_by_repo_path(&self, path: &Path) -> Result<Option<String>> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT name, working_repo_path FROM projects \
             WHERE working_repo_path IS NOT NULL AND working_repo_path != ''",
        )
        .fetch_all(&self.pool)
        .await
        .context("listing projects with a working repo")?;
        let canon =
            |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let target = canon(path);
        let mut matches = rows.into_iter().filter_map(|(name, wrp)| {
            if name == Project::GLOBALS {
                return None;
            }
            (canon(Path::new(&wrp)) == target).then_some(name)
        });
        match (matches.next(), matches.next()) {
            (Some(only), None) => Ok(Some(only)),
            (Some(a), Some(b)) => {
                tracing::warn!(
                    path = %path.display(),
                    first = %a,
                    second = %b,
                    "multiple projects share this working repo — not inferring one"
                );
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    pub async fn list_projects(&self) -> Result<Vec<Project>> {
        let rows = sqlx::query_as::<_, Project>(&format!(
            "{PROJECT_SELECT} ORDER BY p.name ASC"
        ))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    pub async fn get_project(&self, name: &str) -> Result<Option<Project>> {
        let row = sqlx::query_as::<_, Project>(&format!(
            "{PROJECT_SELECT} WHERE p.name = ?"
        ))
        .bind(name)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tauri_cmd::{cl::ProjectView, sessions::SessionInfo};

    #[tokio::test]
    async fn project_driver_constraints_and_history() {
        let storage = seeded().await;
        for id in ["first", "second"] {
            storage.create_session(id, id, None).await.unwrap();
        }
        assert!(storage.link_project_driver("alpha", "first").await.unwrap());
        assert!(!storage.link_project_driver("alpha", "first").await.unwrap());

        for (project, session) in [("alpha", "second"), ("beta", "first")] {
            let error = sqlx::query("INSERT INTO project_drivers (project, session_id) VALUES (?, ?)")
                .bind(project)
                .bind(session)
                .execute(storage.pool())
                .await
                .unwrap_err();
            assert!(error.as_database_error().unwrap().is_unique_violation(), "{error}");
        }

        storage.rename_project("alpha", "renamed", "Renamed").await.unwrap();
        let session = storage.get_session("first").await.unwrap().unwrap();
        assert_eq!(session.driver_of.as_deref(), Some("renamed"));
        storage.close_session("first", true).await.unwrap();
        assert_eq!(
            storage.project_driver_association("first").await.unwrap(),
            Some(("renamed".into(), false)),
        );
        assert!(storage.link_project_driver("renamed", "second").await.unwrap());
        assert!(storage.reopen_session("first").await.unwrap());
        assert_eq!(storage.get_session("first").await.unwrap().unwrap().driver_of, None);
        storage.delete_project("renamed").await.unwrap();
        for id in ["first", "second"] {
            assert_eq!(storage.project_driver_association(id).await.unwrap(), None);
            assert!(storage.get_session(id).await.unwrap().is_some());
        }
    }

    #[tokio::test]
    async fn project_driver_fields_distinguish_registration_and_first_turn() {
        let storage = seeded().await;
        storage.ensure_project(Project::GLOBALS).await.unwrap();
        storage.create_session("first", "First", None).await.unwrap();
        assert!(!storage.link_project_driver(Project::GLOBALS, "first").await.unwrap());
        assert!(storage.link_project_driver("beta", "first").await.unwrap());

        let project = |p| serde_json::to_value(ProjectView::from(p)).unwrap();
        let rows = storage.list_projects().await.unwrap();
        let globals = project(rows.into_iter().find(|row| row.name == Project::GLOBALS).unwrap());
        assert_eq!(globals["registered"], false);
        assert!(globals["driver_session_id"].is_null());
        let beta = project(storage.get_project("beta").await.unwrap().unwrap());
        assert_eq!(beta["registered"], true);
        assert_eq!(beta["driver_session_id"], "first");
        assert_eq!(beta["driver_worked"], false);
        let preview = storage.list_active_sessions_with_preview().await.unwrap().pop().unwrap();
        assert_eq!(serde_json::to_value(SessionInfo::from(preview)).unwrap()["driver_of"], "beta");

        storage.set_current_turn("first", Some(1)).await;
        storage.set_current_turn("first", None).await;
        assert!(storage.get_project("beta").await.unwrap().unwrap().driver_worked);
        storage.unregister_project("beta").await.unwrap();
        // Simulate the startup and indexing writes of a surviving CL folder.
        storage.upsert_project("beta", "beta", None, None, None).await.unwrap();
        storage.ensure_project("beta").await.unwrap();
        let beta = project(storage.get_project("beta").await.unwrap().unwrap());
        assert_eq!(beta["registered"], false);
        assert!(beta["driver_session_id"].is_null());
        assert_eq!(beta["driver_worked"], false);
        storage.mark_project_registered("beta").await.unwrap();
        assert!(storage.get_project("beta").await.unwrap().unwrap().registered);
    }

    #[tokio::test]
    async fn project_driver_migration_upgrades_the_bp_schema() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("upgrade.db");
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = sqlx::sqlite::SqlitePoolOptions::new().max_connections(1)
            .connect_with(options).await.unwrap();
        let all = &super::super::MIGRATOR;
        let bp = sqlx::migrate::Migrator {
            migrations: std::borrow::Cow::Owned(all.iter().filter(|m| m.version <= 121).cloned().collect()),
            ignore_missing: all.ignore_missing,
            locking: all.locking,
            no_tx: all.no_tx,
        };
        bp.run(&pool).await.unwrap();
        let version: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
            .fetch_one(&pool).await.unwrap();
        assert_eq!(version, 121);
        sqlx::query("INSERT INTO projects (name, display_name, created_at) VALUES ('archive', 'Archive', 'now')")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO sessions (id, title, created_at, current_turn_participant_id) VALUES ('old', 'Old', 'now', 7)")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO session_documents (session_id, slug, body, created_at, updated_at) VALUES ('old', 'work', 'saved text', 'now', 'now')")
            .execute(&pool).await.unwrap();
        pool.close().await;

        let storage = Storage::open(&path).await.unwrap();
        let version: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
            .fetch_one(storage.pool()).await.unwrap();
        assert!(version >= 122);
        let project = storage.get_project("archive").await.unwrap().unwrap();
        assert!(project.registered);
        assert_eq!(project.driver_session_id, None);
        assert!(storage.link_project_driver("archive", "old").await.unwrap());
        assert!(storage.get_project("archive").await.unwrap().unwrap().driver_worked);
        assert_eq!(
            storage.session_document_by_slug("old", "work").await.unwrap().unwrap().body,
            "saved text",
        );
    }

    async fn seeded() -> Storage {
        let s = Storage::memory().await.unwrap();
        s.upsert_project("alpha", "alpha", Some("/repos/alpha-web"), None, None)
            .await
            .unwrap();
        s.upsert_project("beta", "beta", Some("/repos/beta"), None, None)
            .await
            .unwrap();
        s
    }

    /// A project's name is claimed by whoever asks first, and a later claim
    /// changes nothing of the row: not its repository, not its description.
    #[tokio::test]
    async fn a_claimed_project_name_is_not_claimed_or_changed_again() {
        let s = Storage::memory().await.unwrap();
        assert!(s.claim_project("alpha", Some("/repos/one"), Some("first")).await.unwrap());
        assert!(!s.claim_project("alpha", Some("/repos/two"), Some("second")).await.unwrap());
        let row = s.get_project("alpha").await.unwrap().unwrap();
        assert_eq!((row.working_repo_path.as_deref(), row.description.as_deref()), (Some("/repos/one"), Some("first")));
    }

    #[tokio::test]
    async fn project_by_repo_path_matches_exact() {
        let s = seeded().await;
        let hit = s
            .project_by_repo_path(Path::new("/repos/alpha-web"))
            .await
            .unwrap();
        assert_eq!(hit.as_deref(), Some("alpha"));
    }

    #[tokio::test]
    async fn project_by_repo_path_none_when_unregistered() {
        let s = seeded().await;
        let hit = s
            .project_by_repo_path(Path::new("/repos/unknown"))
            .await
            .unwrap();
        assert_eq!(hit, None);
    }

    #[tokio::test]
    async fn project_by_repo_path_trailing_slash_matches() {
        let s = seeded().await;
        // The dirs don't exist, so canonicalize falls back to the raw path;
        // Path equality is component-based, which normalizes the trailing `/`.
        let hit = s
            .project_by_repo_path(Path::new("/repos/beta/"))
            .await
            .unwrap();
        assert_eq!(hit.as_deref(), Some("beta"));
    }

    #[tokio::test]
    async fn project_by_repo_path_ambiguous_is_none() {
        let s = seeded().await;
        s.upsert_project("alpha-fork", "alpha-fork", Some("/repos/alpha-web"), None, None)
            .await
            .unwrap();
        let hit = s
            .project_by_repo_path(Path::new("/repos/alpha-web"))
            .await
            .unwrap();
        assert_eq!(hit, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn project_by_repo_path_resolves_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real-repo");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link-repo");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let s = Storage::memory().await.unwrap();
        s.upsert_project("gamma", "gamma", Some(real.to_str().unwrap()), None, None)
            .await
            .unwrap();
        let hit = s.project_by_repo_path(&link).await.unwrap();
        assert_eq!(hit.as_deref(), Some("gamma"));
    }

    #[tokio::test]
    async fn delete_project_cascades_children() {
        let s = Storage::memory().await.unwrap();
        s.upsert_project("p", "p", Some("/r"), None, None)
            .await
            .unwrap();
        let cl_id = s.upsert_cl_index("p", "a.md", "desc", None).await.unwrap();
        s.upsert_folder_description("p", "", "root", None)
            .await
            .unwrap();
        // Audit row so the full cl_reads -> cl_index -> projects cascade is hit.
        s.record_cl_read(cl_id, Some("s1"), "hands").await.unwrap();
        assert_eq!(s.cl_reads_for_session("s1").await.unwrap().len(), 1);

        s.delete_project("p").await.unwrap();

        assert!(s.get_project("p").await.unwrap().is_none());
        assert!(s.cl_index_search(Some("p"), None).await.unwrap().is_empty());
        assert!(s
            .cl_folder_search(Some("p"), None)
            .await
            .unwrap()
            .is_empty());
        // cl_reads cascades off cl_index (cl_index_id FK ON DELETE CASCADE).
        assert!(s.cl_reads_for_session("s1").await.unwrap().is_empty());
    }

    async fn atom_count(s: &Storage, project: &str) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM cl_atoms WHERE project_id = ?")
            .bind(project)
            .fetch_one(s.pool())
            .await
            .unwrap()
    }

    fn atom(text: &str) -> crate::storage::Atom {
        crate::storage::Atom { heading_path: "notes > a".into(), body: text.into(), code_hash: None }
    }

    /// Feedback #49: `cl_atoms` (FTS5, no FK) follows its project through a
    /// rename and a delete, and atoms a project no longer owns — neither a
    /// `projects` row nor a `cl_index` row names them — are swept at startup
    /// (116 such rows sat in the live DB from two deleted projects).
    #[tokio::test]
    async fn atoms_follow_a_rename_and_a_delete_and_orphans_are_swept() {
        let s = Storage::memory().await.unwrap();
        s.upsert_project("old", "old", Some("/r"), None, None).await.unwrap();
        s.upsert_cl_index("old", "notes.md", "d", None).await.unwrap();
        s.replace_atoms_for_file("old", "notes.md", &[atom("the lodestone plan")], "2026-01-01T00:00:00Z")
            .await
            .unwrap();
        s.rename_project("old", "new", "new").await.unwrap();
        assert_eq!((atom_count(&s, "old").await, atom_count(&s, "new").await), (0, 1), "repointed with the project");
        assert_eq!(s.cl_retrieve("new", "lodestone", None, 1_000, false).await.unwrap().len(), 1);
        s.delete_project("new").await.unwrap();
        assert_eq!(atom_count(&s, "new").await, 0, "deleted with the project");
        // Orphans from before: atoms of a project with no row and no index.
        s.replace_atoms_for_file("ghost", "x.md", &[atom("left behind")], "2026-01-01T00:00:00Z").await.unwrap();
        // …but a project that still has an index row keeps its atoms, with or
        // without a `projects` row (an external CL folder indexed on its own).
        s.upsert_project("keep", "keep", Some("/k"), None, None).await.unwrap();
        s.upsert_cl_index("keep", "k.md", "d", None).await.unwrap();
        s.replace_atoms_for_file("keep", "k.md", &[atom("kept")], "2026-01-01T00:00:00Z").await.unwrap();
        assert_eq!(s.purge_orphan_atoms().await.unwrap(), 1);
        assert_eq!((atom_count(&s, "ghost").await, atom_count(&s, "keep").await), (0, 1));
        assert_eq!(s.purge_orphan_atoms().await.unwrap(), 0, "idempotent");
    }

    #[tokio::test]
    async fn rename_project_repoints_children() {
        let s = Storage::memory().await.unwrap();
        s.upsert_project("old", "old", Some("/r"), None, None)
            .await
            .unwrap();
        s.upsert_cl_index("old", "a.md", "desc", None)
            .await
            .unwrap();
        s.upsert_folder_description("old", "sub", "d", None)
            .await
            .unwrap();

        s.rename_project("old", "new", "new").await.unwrap();

        assert!(s.get_project("old").await.unwrap().is_none());
        assert!(s.get_project("new").await.unwrap().is_some());
        assert_eq!(s.cl_index_search(Some("new"), None).await.unwrap().len(), 1);
        assert!(s
            .cl_index_search(Some("old"), None)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            s.cl_folder_search(Some("new"), None).await.unwrap().len(),
            1
        );
    }
}
