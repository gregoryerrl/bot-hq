//! Resolve a saved model row to a native task’s launch settings. The catalog passes
//! model metadata across the planner boundary and keeps credentials in app storage.
//! Once a run is reserved, its commands use the snapshot stored on the run.

use crate::native::claude_cli::TaskSelection;
use std::sync::Arc;

use futures::future::BoxFuture;

/// What a start takes from a saved model row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRow {
    /// The row's id: a string, as the app keeps it.
    pub id: String,
    /// Its display name, as the user named it.
    pub label: String,
    /// The connector the row runs through: `claude_code`, `codex`, or what
    /// else the app writes there.
    pub runtime: String,
    /// The model name a command line is given (`--model`).
    pub model_name: String,
    /// `CLAUDE_CONFIG_DIR` as the row stores it (an absolute path minus a
    /// trailing slash, never canonicalized: the string is the account's
    /// credential slot). `None`: Claude Code's default folder.
    pub config_dir: Option<String>,
    /// The row names an endpoint of its own (a gateway).
    pub has_endpoint: bool,
    /// The row carries a token of its own (a gateway, or an API key).
    pub has_token: bool,
    /// The row carries settings merged into a participant's `--settings`.
    pub has_cli_settings: bool,
}

/// The catalog of saved model rows.
pub trait Models: Send + Sync {
    /// The row with this id, or `None` when there is none. An error is the
    /// catalog's own (it could not be read): not "no row".
    fn row<'a>(&'a self, id: &'a str) -> BoxFuture<'a, anyhow::Result<Option<ModelRow>>>;
}

/// A catalog with no rows: what the area has until it is given the app's.
pub struct NoModels;

impl Models for NoModels {
    fn row<'a>(&'a self, _id: &'a str) -> BoxFuture<'a, anyhow::Result<Option<ModelRow>>> {
        Box::pin(async { Ok(None) })
    }
}

/// A catalog of fixed rows, for tests and for a catalog read once.
#[cfg(test)]
pub struct FixedModels(pub Vec<ModelRow>);

#[cfg(test)]
impl Models for FixedModels {
    fn row<'a>(&'a self, id: &'a str) -> BoxFuture<'a, anyhow::Result<Option<ModelRow>>> {
        let found = self.0.iter().find(|row| row.id == id).cloned();
        Box::pin(async move { Ok(found) })
    }
}

/// The catalog as it is handed around the area.
pub type Catalog = Arc<dyn Models>;

/// The selection resolved at start. Keep this alongside the request in its operation.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, sqlx::FromRow)]
pub(crate) struct Chosen {
    pub account_dir: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub row: Option<String>,
    pub label: Option<String>,
    /// `codex` for a saved Codex row: the run is a Codex worker's, and
    /// `account_dir` is its worker home. `None` for Claude Code (every row
    /// and payload before schema 9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[sqlx(default)]
    pub runtime: Option<String>,
}

pub(crate) type Refusal = (&'static str, String);

/// A saved or recorded folder must still identify an account before Claude is invoked.
pub(super) fn validate_account_folder(folder: Option<&str>) -> Result<(), Refusal> {
    let Some(dir) = folder else { return Ok(()) };
    let path = std::path::Path::new(dir);
    if !path.is_absolute() || !path.is_dir() {
        return Err((
            "account_folder_missing",
            format!("Config folder `{dir}` must be an existing absolute directory. Check the path and sign in there first."),
        ));
    }
    Ok(())
}

impl Chosen {
    pub(crate) async fn resolve(models: &dyn Models, asked: &TaskSelection) -> Result<Self, Refusal> {
        asked.validate().map_err(|why| ("selection_unreadable", why))?;
        let mut chosen = Self {
            account_dir: None,
            model: asked.model.clone(),
            effort: asked.effort.clone(),
            row: None,
            label: None,
            runtime: None,
        };
        let Some(id) = &asked.model_id else { return Ok(chosen) };
        let row = models
            .row(id)
            .await
            .map_err(|why| ("model_catalog_unreadable", format!("Could not read saved model row `{id}`: {why}")))?
            .ok_or_else(|| {
                (
                    "model_unknown",
                    format!("No saved model row `{id}`. List saved models with app_control admin models."),
                )
            })?;
        let label = &row.label;
        // A Codex row starts a Codex worker's run: its folder is the worker home, checked against
        // the worker's rules and attested at the start itself ([`crate::native::codex`]). A runner
        // without the worker daemons refuses it as before; the app holds them on macOS only (the
        // daemon's generation is read in its macOS shape, and Linux is unmeasured: `area.rs`).
        let codex = row.runtime == "codex";
        if !codex && row.runtime != "claude_code" {
            return Err((
                "model_runtime",
                format!("`{label}` uses an unsupported runtime. Choose a Claude Code model row."),
            ));
        }
        if row.has_endpoint || row.has_token {
            return Err((
                "model_gateway",
                format!("`{label}` uses a gateway or token. Choose a row that uses the account's own sign-in."),
            ));
        }
        if row.has_cli_settings {
            return Err((
                "model_cli_settings",
                format!("`{label}` has custom CLI settings. The planner currently requires a row without cli_settings."),
            ));
        }
        if !TaskSelection::model_name_usable(&row.model_name) {
            return Err((
                "model_name_unusable",
                format!("The model name saved on `{label}` cannot be passed to --model."),
            ));
        }
        // A Codex worker runs only in a worker home named on its row: never a default one.
        if codex && row.config_dir.is_none() {
            return Err((
                "model_codex_home",
                format!("`{label}` uses Codex and names no worker home. Save the worker home as the row's config folder."),
            ));
        }
        validate_account_folder(row.config_dir.as_deref()).map_err(|(code, why)| (code, format!("Model row `{label}`: {why}")))?;
        chosen.account_dir = row.config_dir;
        chosen.model = Some(row.model_name);
        chosen.row = Some(row.id);
        chosen.label = Some(row.label);
        // A Claude row takes Claude's efforts; a Codex row's effort is checked against what the
        // daemon lists for its model, at the start itself.
        if !codex && asked.effort.as_deref().is_some_and(|effort| !TaskSelection::claude_effort(effort)) {
            return Err(("selection_unreadable", "invalid Claude effort level".into()));
        }
        chosen.runtime = codex.then(|| "codex".to_string());
        Ok(chosen)
    }

    pub(crate) fn arguments(&self) -> TaskSelection {
        TaskSelection {
            model: self.model.clone(),
            effort: self.effort.clone(),
            model_id: None,
        }
    }

    pub(crate) fn description(&self) -> String {
        let model = self.model.as_deref().unwrap_or("default");
        let effort = self.effort.as_deref().unwrap_or("from user settings");
        let folder = self.account_dir.as_deref().unwrap_or("default");
        match (&self.row, &self.label) {
            (Some(id), Some(label)) => {
                format!("Asked for model row `{label}` (`{id}`), --model {model}, effort {effort}, config folder {folder}.")
            }
            _ => format!("Asked for model {model}, effort {effort}, config folder {folder}."),
        }
    }
}
