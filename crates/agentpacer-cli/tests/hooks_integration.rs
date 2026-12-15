use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use agentpacer_core::config::AppConfig;
use agentpacer_core::schema::{ProviderId, TelemetrySource};
use agentpacer_core::store::StateStore;
use serde_json::{Value, json};
use tempfile::TempDir;

struct IsolatedEnv {
    _temp: TempDir,
    home_dir: PathBuf,
    data_dir: PathBuf,
    config_dir: PathBuf,
}

impl IsolatedEnv {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("create tempdir");
        let home_dir = temp.path().join("home");
        let data_dir = temp.path().join("data");
        let config_dir = temp.path().join("config");
        fs::create_dir_all(&home_dir).expect("create temp home");
        fs::create_dir_all(&data_dir).expect("create temp data");
        fs::create_dir_all(&config_dir).expect("create temp config");
        Self {
            _temp: temp,
            home_dir,
            data_dir,
            config_dir,
        }
    }

    fn apply(&self, cmd: &mut Command) {
        cmd.env("USERPROFILE", &self.home_dir)
            .env("HOME", &self.home_dir)
            .env("AGENTPACER_DATA_DIR", &self.data_dir)
            .env("AGENTPACER_CONFIG_DIR", &self.config_dir);
    }

    fn run_cli(&self, args: &[&str]) -> std::process::Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_agentpacer"));
        cmd.args(args);
        self.apply(&mut cmd);
        cmd.output().expect("run agentpacer cli")
    }

    fn claude_settings_path(&self) -> PathBuf {
        self.home_dir.join(".claude").join("settings.json")
    }

    fn agy_settings_path(&self) -> PathBuf {
        self.home_dir
            .join(".gemini")
            .join("antigravity-cli")
            .join("settings.json")
    }

    fn agy_hooks_path(&self) -> PathBuf {
        self.home_dir
            .join(".gemini")
            .join("config")
            .join("hooks.json")
    }

    fn config_path(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }
}

fn fixture_bytes(rel: &str) -> Vec<u8> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("workspace root");
    fs::read(root.join("tests/fixtures").join(rel)).expect("read fixture")
}

fn read_json(path: &Path) -> Value {
    let raw = fs::read_to_string(path).expect("read json file");
    serde_json::from_str(&raw).expect("parse json file")
}

fn run_shell_with_stdin(
    shell: &mut Command,
    env: &IsolatedEnv,
    stdin_bytes: &[u8],
) -> std::process::Output {
    env.apply(shell);
    shell
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = shell.spawn().expect("spawn shell hook command");
    child
        .stdin
        .as_mut()
        .expect("piped stdin")
        .write_all(stdin_bytes)
        .expect("write fixture to hook stdin");
    child.wait_with_output().expect("wait for shell hook")
}

#[cfg(windows)]
fn resolve_test_git_bash() -> PathBuf {
    if let Some(explicit) = std::env::var_os("CLAUDE_CODE_GIT_BASH_PATH") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return p;
        }
    }
    if let Ok(git_exe) = which::which("git") {
        for ancestor in git_exe.ancestors().skip(1) {
            for rel in ["bin\\bash.exe", "usr\\bin\\bash.exe"] {
                let candidate = ancestor.join(rel);
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
    }
    for env_key in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Some(base) = std::env::var_os(env_key) {
            let root = PathBuf::from(base);
            for rel in [
                "Git\\bin\\bash.exe",
                "Git\\usr\\bin\\bash.exe",
                "Programs\\Git\\bin\\bash.exe",
            ] {
                let candidate = root.join(rel);
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
    }
    panic!("Git Bash (bash.exe) not found for Windows Claude hook test");
}

#[test]
fn setup_agy_hook_executes_via_host_shell_and_ingests_fixture() {
    let env = IsolatedEnv::new();

    let setup_out = env.run_cli(&["setup", "agy"]);
    assert!(
        setup_out.status.success(),
        "setup agy failed: {}",
        String::from_utf8_lossy(&setup_out.stderr)
    );

    let settings = read_json(&env.agy_settings_path());
    let status_line = settings
        .get("statusLine")
        .expect("agy statusLine section exists");
    assert_eq!(
        status_line.get("type").and_then(Value::as_str),
        Some("command")
    );
    assert_eq!(
        status_line.get("enabled").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        status_line
            .get("stack_with_default")
            .and_then(Value::as_bool),
        Some(true)
    );

    let hook_cmd = status_line
        .get("command")
        .and_then(Value::as_str)
        .expect("agy statusLine.command");
    assert!(
        hook_cmd.ends_with(" ingest agy"),
        "unexpected cmd: {hook_cmd}"
    );

    let bin_path = env!("CARGO_BIN_EXE_agentpacer");
    if !bin_path.chars().any(char::is_whitespace) {
        assert!(
            !hook_cmd.contains('"'),
            "spaceless binary path should not be quoted for Windows cmd /c: {hook_cmd}"
        );
    }

    #[cfg(windows)]
    let mut shell = {
        let mut cmd = Command::new("cmd");
        cmd.args(["/c", hook_cmd]);
        cmd
    };
    #[cfg(not(windows))]
    let mut shell = {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", hook_cmd]);
        cmd
    };

    let hook_out = run_shell_with_stdin(
        &mut shell,
        &env,
        &fixture_bytes("agy/statusline_with_quota.json"),
    );
    assert!(
        hook_out.status.success(),
        "host shell execution failed (status={}): stderr={}",
        hook_out.status,
        String::from_utf8_lossy(&hook_out.stderr)
    );
    assert!(
        hook_out.stderr.is_empty(),
        "unexpected stderr from agy hook: {}",
        String::from_utf8_lossy(&hook_out.stderr)
    );

    let store = StateStore::new(env.data_dir.clone());
    let state = store.load().expect("load state.json");
    let agy = state
        .providers
        .get(&ProviderId::Agy)
        .expect("agy provider stored");
    assert_eq!(agy.source, Some(TelemetrySource::Statusline));
    assert_eq!(agy.windows.len(), 2);
    assert_eq!(agy.windows[0].name, "5h");
    assert!((agy.windows[0].used_pct - 18.0).abs() < 1e-6);
    assert_eq!(agy.windows[1].name, "7d");
    assert!((agy.windows[1].used_pct - 42.0).abs() < 1e-6);

    let uninstall_out = env.run_cli(&["setup", "agy", "--uninstall"]);
    assert!(uninstall_out.status.success());
    let after = read_json(&env.agy_settings_path());
    assert_eq!(
        after["statusLine"].get("enabled").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        after["statusLine"].get("command").and_then(Value::as_str),
        Some("")
    );
}

#[test]
fn setup_claude_preserves_passthrough_executes_via_bash_and_ingests_fixture() {
    let env = IsolatedEnv::new();
    let original_cmd = "cat >/dev/null; printf 'custom-status-ok\\n'";

    fs::create_dir_all(env.claude_settings_path().parent().unwrap()).unwrap();
    fs::write(
        env.claude_settings_path(),
        serde_json::to_string_pretty(&json!({
            "statusLine": {
                "type": "command",
                "command": original_cmd
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let setup_out = env.run_cli(&["setup", "claude"]);
    assert!(
        setup_out.status.success(),
        "setup claude failed: {}",
        String::from_utf8_lossy(&setup_out.stderr)
    );

    let settings = read_json(&env.claude_settings_path());
    let hook_cmd = settings["statusLine"]
        .get("command")
        .and_then(Value::as_str)
        .expect("claude statusLine.command");
    assert!(
        hook_cmd.ends_with(" ingest claude"),
        "unexpected cmd: {hook_cmd}"
    );
    #[cfg(windows)]
    assert!(
        !hook_cmd.contains('\\'),
        "claude hook command on Windows should use forward slashes: {hook_cmd}"
    );

    let cfg = AppConfig::load_from(&env.config_path()).expect("load config.toml");
    assert_eq!(
        cfg.claude_statusline_passthrough.as_deref(),
        Some(original_cmd)
    );

    #[cfg(windows)]
    let mut shell = {
        let bash = resolve_test_git_bash();
        let mut cmd = Command::new(bash);
        cmd.args(["-c", hook_cmd]);
        cmd
    };
    #[cfg(not(windows))]
    let mut shell = {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", hook_cmd]);
        cmd
    };

    let hook_out = run_shell_with_stdin(
        &mut shell,
        &env,
        &fixture_bytes("claude/statusline_full.json"),
    );
    assert!(
        hook_out.status.success(),
        "bash execution failed: {}",
        String::from_utf8_lossy(&hook_out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&hook_out.stdout).trim(),
        "custom-status-ok",
        "Claude passthrough stdout missing (stderr: {})",
        String::from_utf8_lossy(&hook_out.stderr)
    );

    let store = StateStore::new(env.data_dir.clone());
    let state = store.load().expect("load state.json");
    let claude = state
        .providers
        .get(&ProviderId::Claude)
        .expect("claude provider stored");
    assert_eq!(claude.source, Some(TelemetrySource::Statusline));
    assert_eq!(claude.windows.len(), 2);
    assert_eq!(claude.windows[0].name, "5h");
    assert!((claude.windows[0].used_pct - 24.0).abs() < 1e-6);
    assert_eq!(claude.windows[1].name, "7d");
    assert!((claude.windows[1].used_pct - 61.5).abs() < 1e-6);

    let uninstall_out = env.run_cli(&["setup", "claude", "--uninstall"]);
    assert!(uninstall_out.status.success());
    let restored = read_json(&env.claude_settings_path());
    assert_eq!(
        restored["statusLine"]
            .get("command")
            .and_then(Value::as_str),
        Some(original_cmd)
    );
    let cfg_after = AppConfig::load_from(&env.config_path()).expect("load config.toml");
    assert_eq!(cfg_after.claude_statusline_passthrough, None);
}

#[test]
fn setup_is_idempotent_and_preserves_original_passthrough() {
    let env = IsolatedEnv::new();
    let claude_orig = "echo claude-orig";
    let agy_orig = "echo agy-orig";

    fs::create_dir_all(env.claude_settings_path().parent().unwrap()).unwrap();
    fs::write(
        env.claude_settings_path(),
        serde_json::to_string_pretty(&json!({
            "statusLine": { "type": "command", "command": claude_orig }
        }))
        .unwrap(),
    )
    .unwrap();

    fs::create_dir_all(env.agy_settings_path().parent().unwrap()).unwrap();
    fs::write(
        env.agy_settings_path(),
        serde_json::to_string_pretty(&json!({
            "statusLine": { "type": "command", "command": agy_orig, "enabled": true }
        }))
        .unwrap(),
    )
    .unwrap();

    assert!(env.run_cli(&["setup", "claude"]).status.success());
    assert!(env.run_cli(&["setup", "claude"]).status.success());
    assert!(env.run_cli(&["setup", "agy"]).status.success());
    assert!(env.run_cli(&["setup", "agy"]).status.success());

    let cfg = AppConfig::load_from(&env.config_path()).expect("load config.toml");
    assert_eq!(
        cfg.claude_statusline_passthrough.as_deref(),
        Some(claude_orig)
    );
    assert_eq!(cfg.agy_statusline_passthrough.as_deref(), Some(agy_orig));

    assert!(
        env.run_cli(&["setup", "claude", "--uninstall"])
            .status
            .success()
    );
    assert!(
        env.run_cli(&["setup", "agy", "--uninstall"])
            .status
            .success()
    );

    assert_eq!(
        read_json(&env.claude_settings_path())["statusLine"]["command"].as_str(),
        Some(claude_orig)
    );
    assert_eq!(
        read_json(&env.agy_settings_path())["statusLine"]["command"].as_str(),
        Some(agy_orig)
    );
}

#[test]
fn setup_agy_ide_configures_watcher_cleans_legacy_hooks_json_and_notify_outputs_empty_json() {
    let env = IsolatedEnv::new();
    fs::create_dir_all(env.agy_hooks_path().parent().unwrap()).unwrap();
    fs::write(
        env.agy_hooks_path(),
        serde_json::to_string_pretty(&json!({
            "existing-lint": {
                "PostToolUse": []
            },
            "agentpacer": {
                "Stop": [{
                    "type": "command",
                    "command": "agentpacer notify agy",
                    "timeout": 5
                }]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    assert!(env.run_cli(&["setup", "agy-ide"]).status.success());
    assert!(env.run_cli(&["setup", "agy-ide"]).status.success());

    let cfg = AppConfig::load_from(&env.config_path()).expect("load config.toml");
    assert!(cfg.agy_ide_watcher_enabled);

    let hooks = read_json(&env.agy_hooks_path());
    assert!(hooks.get("existing-lint").is_some());
    assert!(
        hooks.get("agentpacer").is_none(),
        "legacy hooks.json entry must be cleaned up: {hooks:?}"
    );

    let mut notify_cmd = Command::new(env!("CARGO_BIN_EXE_agentpacer"));
    notify_cmd.args(["notify", "agy"]);
    let hook_out = run_shell_with_stdin(&mut notify_cmd, &env, b"{\"hookEventName\":\"Stop\"}");
    assert!(
        hook_out.status.success(),
        "notify agy failed: {}",
        String::from_utf8_lossy(&hook_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&hook_out.stdout).trim(), "{}");

    assert!(
        env.run_cli(&["setup", "agy-ide", "--uninstall"])
            .status
            .success()
    );
    let after_cfg = AppConfig::load_from(&env.config_path()).expect("reload config.toml");
    assert!(!after_cfg.agy_ide_watcher_enabled);
}

#[test]
fn setup_claude_ide_merges_stop_hooks_and_uninstalls_cleanly() {
    let env = IsolatedEnv::new();
    fs::create_dir_all(env.claude_settings_path().parent().unwrap()).unwrap();
    fs::write(
        env.claude_settings_path(),
        serde_json::to_string_pretty(&json!({
            "hooks": {
                "Stop": [
                    {
                        "hooks": [{ "type": "command", "command": "echo existing-stop" }]
                    }
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    assert!(env.run_cli(&["setup", "claude-ide"]).status.success());
    assert!(env.run_cli(&["setup", "claude-ide"]).status.success());

    let settings = read_json(&env.claude_settings_path());
    let stop_arr = settings["hooks"]["Stop"].as_array().unwrap();
    assert_eq!(
        stop_arr.len(),
        2,
        "install must be idempotent: {stop_arr:?}"
    );
    let stop_cmd = stop_arr[1]["hooks"][0]["command"].as_str().unwrap();
    assert!(
        stop_cmd.ends_with(" notify claude"),
        "unexpected: {stop_cmd}"
    );

    assert!(
        env.run_cli(&["setup", "claude-ide", "--uninstall"])
            .status
            .success()
    );
    let after = read_json(&env.claude_settings_path());
    let stop_after = after["hooks"]["Stop"].as_array().unwrap();
    assert_eq!(stop_after.len(), 1);
    assert_eq!(
        stop_after[0]["hooks"][0]["command"].as_str(),
        Some("echo existing-stop")
    );
}
