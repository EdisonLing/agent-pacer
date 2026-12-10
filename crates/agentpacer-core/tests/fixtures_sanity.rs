use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn read_fixture(rel: &str) -> String {
    let path = workspace_root().join("tests").join("fixtures").join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()))
}

fn assert_no_leaks(rel: &str, content: &str) {
    let disallowed_win = format!(":\\{}", "Users\\");
    let disallowed_win_fwd = format!(":/{}", "Users/");
    let disallowed_mac = format!("/{}/", "Users");
    let disallowed_linux = format!("/{}/", "home");

    assert!(
        !content.contains(&disallowed_win) && !content.contains(&disallowed_win_fwd),
        "fixture {rel} contains an absolute Windows home path"
    );
    assert!(
        !content.contains(&disallowed_mac) && !content.contains(&disallowed_linux),
        "fixture {rel} contains an absolute Unix home path"
    );

    for token in content.split_whitespace() {
        if let Some((_, domain)) = token
            .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '@' && c != '.')
            .split_once('@')
        {
            assert!(
                domain.eq_ignore_ascii_case("example.com")
                    || domain.eq_ignore_ascii_case("example.org")
                    || domain.eq_ignore_ascii_case("example.net"),
                "fixture {rel} contains non-placeholder email domain: {domain}"
            );
        }
    }
}

#[test]
fn json_fixtures_parse_and_have_expected_shapes() {
    let json_files = [
        "claude/statusline_full.json",
        "claude/statusline_no_limits.json",
        "agy/usage_json.json",
        "agy/statusline_with_quota.json",
        "agy/statusline_startup_no_quota.json",
    ];

    for rel in json_files {
        let content = read_fixture(rel);
        assert_no_leaks(rel, &content);
        let parsed: Value =
            serde_json::from_str(&content).unwrap_or_else(|e| panic!("invalid JSON in {rel}: {e}"));
        assert!(parsed.is_object(), "{rel} must parse as a JSON object");
    }
}

#[test]
fn jsonl_fixtures_parse_line_by_line() {
    let jsonl_files = [
        "codex/rollout_sample.jsonl",
        "codex/app_server_rate_limits_response.jsonl",
    ];

    for rel in jsonl_files {
        let content = read_fixture(rel);
        assert_no_leaks(rel, &content);
        let lines: Vec<&str> = content.lines().filter(|l| !l.trim().is_empty()).collect();
        assert!(!lines.is_empty(), "{rel} must have at least one line");
        for (idx, line) in lines.iter().enumerate() {
            let parsed: Value = serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("invalid JSONL in {rel} line {}: {e}", idx + 1));
            assert!(
                parsed.is_object(),
                "{rel} line {} must be an object",
                idx + 1
            );
        }
    }
}

#[test]
fn text_fixtures_load_cleanly() {
    let rel = "claude/usage_pty_screen_reader.txt";
    let content = read_fixture(rel);
    assert_no_leaks(rel, &content);
    assert!(content.contains("Refreshing usage"));
    assert!(content.contains("24% used"));
    assert!(content.contains("61% used"));
}
