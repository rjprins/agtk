//! Shared domain and session-lifecycle code for agtk.

/// Errors passed between agtk's background workers and their callers.
pub type AppResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub mod agent_hooks;
pub mod agent_models;
pub mod agent_news;
pub mod agent_status;
pub mod appearance;
pub mod azure;
pub mod brief;
pub mod capture;
pub mod changes;
pub mod claude_defaults;
pub mod claude_presets;
pub mod command_runner;
pub mod control;
pub mod emacs;
pub mod explorer;
pub mod file_links;
pub mod focus;
pub mod git;
pub mod history;
pub mod instance;
pub mod io_worker;
pub mod language_server;
pub mod launch_model;
pub mod launch_preferences;
pub mod mcp;
pub mod navigation_history;
pub mod persist;
pub mod projects;
pub mod providers;
pub mod reader;
pub mod rebuild;
pub mod reply_suggestions;
pub mod session;
mod session_names;
pub mod shortcuts;
pub mod state_hook;
pub mod terminal_text;
mod text;
mod timestamps;
pub mod ui;
pub mod usage;
pub mod welcome;
pub mod workspace_tabs;
pub mod worktrees;
