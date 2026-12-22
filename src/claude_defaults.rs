//! The model and effort agtk starts Claude sessions with when their launch
//! names none.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent_models::{CLAUDE_EFFORTS, CLAUDE_OWN_DEFAULT, claude_model_label};
use crate::claude_presets::valid_model;

pub const PREFERENCE_KEY: &str = "claudeDefaults";

/// An empty field leaves that choice to Claude Code's own settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeDefaults {
    pub model: String,
    pub effort: String,
}

impl ClaudeDefaults {
    /// The saved defaults, without a value Claude Code would refuse.
    pub fn from_value_lossy(value: &Value) -> Self {
        let field = |key| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        Self {
            model: field("model"),
            effort: field("effort"),
        }
        .valid()
    }

    /// These defaults with a value Claude Code would refuse left empty.
    pub fn valid(mut self) -> Self {
        if !valid_model(&self.model) {
            self.model.clear();
        }
        if !CLAUDE_EFFORTS.contains(&self.effort.as_str()) {
            self.effort.clear();
        }
        self
    }

    /// `args` with the default model and effort for whichever of the two they
    /// do not choose themselves.
    pub fn launch_args(&self, mut args: Vec<String>) -> Vec<String> {
        // Before any `--`, which ends Claude's options.
        let end = args
            .iter()
            .position(|arg| arg == "--")
            .unwrap_or(args.len());
        let mut added = Vec::new();
        for (flag, value) in [("--model", &self.model), ("--effort", &self.effort)] {
            if !value.is_empty() && !chooses(&args[..end], flag) {
                added.extend([flag.to_owned(), value.clone()]);
            }
        }
        args.splice(end..end, added);
        args
    }

    /// The default model as the menus name it.
    pub fn model_label(&self) -> String {
        if self.model.is_empty() {
            CLAUDE_OWN_DEFAULT.to_owned()
        } else {
            claude_model_label(&self.model)
        }
    }

    /// The default effort as the menus name it.
    pub fn effort_label(&self) -> String {
        if self.effort.is_empty() {
            CLAUDE_OWN_DEFAULT.to_owned()
        } else {
            self.effort.clone()
        }
    }
}

/// Whether `args` give `flag`, as `--flag value` or `--flag=value`.
fn chooses(args: &[String], flag: &str) -> bool {
    args.iter().any(|arg| {
        arg == flag
            || arg
                .strip_prefix(flag)
                .is_some_and(|rest| rest.starts_with('='))
    })
}
