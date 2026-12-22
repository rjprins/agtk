use agtk::agent_models::{CLAUDE_OWN_DEFAULT, claude_default_models, claude_model_label};
use agtk::claude_defaults::ClaudeDefaults;
use serde_json::json;

fn args(values: &[&str]) -> Vec<String> {
    values.iter().copied().map(str::to_owned).collect()
}

fn defaults(model: &str, effort: &str) -> ClaudeDefaults {
    ClaudeDefaults {
        model: model.to_owned(),
        effort: effort.to_owned(),
    }
}

#[test]
fn a_launch_that_names_no_model_or_effort_gets_the_defaults() {
    let defaults = defaults("claude-opus-5-6", "xhigh");
    assert_eq!(
        defaults.launch_args(args(&["--permission-mode", "auto"])),
        args(&[
            "--permission-mode",
            "auto",
            "--model",
            "claude-opus-5-6",
            "--effort",
            "xhigh"
        ])
    );
    // Before a `--`, so they stay Claude's own options.
    assert_eq!(
        defaults.launch_args(args(&["--", "prompt"])),
        args(&[
            "--model",
            "claude-opus-5-6",
            "--effort",
            "xhigh",
            "--",
            "prompt"
        ])
    );
}

#[test]
fn a_launch_keeps_the_model_and_effort_it_chose() {
    let defaults = defaults("claude-opus-5-6", "xhigh");
    assert_eq!(
        defaults.launch_args(args(&["--model", "sonnet"])),
        args(&["--model", "sonnet", "--effort", "xhigh"])
    );
    assert_eq!(
        defaults.launch_args(args(&["--effort=low", "--model=haiku"])),
        args(&["--effort=low", "--model=haiku"])
    );
    // A flag that only starts with the same letters is another flag.
    assert_eq!(
        defaults.launch_args(args(&["--models-dir", "x"])),
        args(&[
            "--models-dir",
            "x",
            "--model",
            "claude-opus-5-6",
            "--effort",
            "xhigh"
        ])
    );
}

#[test]
fn empty_defaults_leave_the_choice_to_claude() {
    let launch = args(&["--permission-mode", "auto"]);
    assert_eq!(
        ClaudeDefaults::default().launch_args(launch.clone()),
        launch
    );
    assert_eq!(
        defaults("", "high").launch_args(Vec::new()),
        args(&["--effort", "high"])
    );
}

#[test]
fn saved_defaults_drop_what_claude_would_refuse() {
    assert_eq!(
        ClaudeDefaults::from_value_lossy(&json!({"model":"claude-opus-5-6","effort":"xhigh"})),
        defaults("claude-opus-5-6", "xhigh")
    );
    assert_eq!(
        ClaudeDefaults::from_value_lossy(&json!({"model":"two words","effort":"ultracode"})),
        ClaudeDefaults::default()
    );
    assert_eq!(
        ClaudeDefaults::from_value_lossy(&json!("nonsense")),
        ClaudeDefaults::default()
    );
}

#[test]
fn defaults_offer_claude_own_choice_then_pinned_models_then_aliases() {
    let models = claude_default_models();
    assert_eq!(models[0].value, "");
    assert_eq!(models[0].label, CLAUDE_OWN_DEFAULT);
    let opus = models
        .iter()
        .position(|model| model.value == "claude-opus-5-6")
        .unwrap();
    let alias = models
        .iter()
        .position(|model| model.value == "opus")
        .unwrap();
    assert!(opus < alias);
    assert_eq!(claude_model_label("claude-opus-5-6"), "Opus 5.6");
    assert_eq!(claude_model_label("claude-new-9"), "claude-new-9");
    assert_eq!(defaults("", "").model_label(), CLAUDE_OWN_DEFAULT);
    assert_eq!(defaults("opus", "high").model_label(), "Opus");
    assert_eq!(defaults("opus", "high").effort_label(), "high");
}
