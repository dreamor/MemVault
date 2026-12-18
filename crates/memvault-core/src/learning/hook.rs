//! Opt-in completion adapter. Host output is data, never a command to execute.
use super::{ExecutionReport, evidence_kind, record_bound_evidence};
use crate::compliance::ComplianceStore;
use crate::error::Result;
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{path::Path, sync::LazyLock};

fn digest(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    hex::encode(hash.finalize())
}

fn action_response(response: &Value) -> Option<Value> {
    if response.get("isError").is_some_and(|v| v != false) {
        return None;
    }
    if response.get("event_id").is_some() {
        return Some(response.clone());
    }
    if let Some(text) = response.as_str() {
        return serde_json::from_str(text).ok();
    }
    let [block] = response
        .get("content")
        .unwrap_or(response)
        .as_array()?
        .as_slice()
    else {
        return None;
    };
    if block.get("type")? != "text" {
        return None;
    }
    serde_json::from_str(block.get("text")?.as_str()?).ok()
}

struct Run<'a> {
    event: &'a str,
    report: ExecutionReport,
    failure: Option<String>,
}

// Accept one complete libtest target only; no pipelines, arbitrary flags or truncated summaries.
fn cargo_run<'a>(command: &'a str, response: &Value, failed_hook: bool) -> Option<Run<'a>> {
    static COMMAND: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^MEMVAULT_EVENT_ID=([0-9a-f-]{36}) cargo test(?: --locked)?(?: --offline)?(?: -p [a-zA-Z0-9_-]+)? (--lib|--test [a-zA-Z0-9_-]+)$"
    ).expect("cargo hook command")
    });
    static SUMMARY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^test result: (ok|FAILED)\. ([0-9]+) passed; ([0-9]+) failed; ([0-9]+) ignored; 0 measured; 0 filtered out; finished in [0-9.]+s$"
    ).expect("libtest summary")
    });
    let caps = COMMAND.captures(command)?;
    let event = caps.get(1)?.as_str();
    uuid::Uuid::parse_str(event).ok()?;
    if response.get("interrupted").is_some_and(|v| v != false)
        || response.get("truncated").is_some_and(|v| v != false)
    {
        return None;
    }
    let exit = response
        .get("exit_code")
        .or_else(|| response.get("exitCode"))?
        .as_i64()?;
    if failed_hook && exit == 0 {
        return None;
    }
    let output = response.get("stdout")?.as_str()?.trim();
    let mut lines = output.lines();
    let summary = SUMMARY.captures(lines.next_back()?)?;
    let passed = summary[2].parse::<u32>().ok()?;
    let failed = summary[3].parse::<u32>().ok()?;
    let ignored = summary[4].parse::<u32>().ok()?;
    let total = passed.checked_add(failed)?.checked_add(ignored)?;
    let suffix = if total == 1 { "test" } else { "tests" };
    if lines.next()? != format!("running {total} {suffix}")
        || (&summary[1] == "ok") != (failed == 0)
    {
        return None;
    }
    let mut names = Vec::new();
    let mut ok = 0;
    let mut skipped = 0;
    for line in lines {
        if line.starts_with("test result:") || line.starts_with("running ") {
            return None;
        }
        let Some(test) = line.strip_prefix("test ") else {
            continue;
        };
        if let Some(name) = test.strip_suffix(" ... FAILED") {
            names.push(name);
        } else if test.ends_with(" ... ok") {
            ok += 1;
        } else if test.contains(" ... ignored") {
            skipped += 1;
        }
    }
    if names.len() != failed as usize || ok != passed || skipped != ignored {
        return None;
    }
    names.sort_unstable();
    let failure = if names.is_empty() {
        None
    } else {
        names.push(command.split_once(' ')?.1);
        Some(digest(&names))
    };
    Some(Run {
        event,
        report: ExecutionReport {
            task_success: None,
            kind: if &caps[2] == "--lib" {
                "unit"
            } else {
                "integration"
            }
            .into(),
            duration_ms: response["duration_ms"]
                .as_u64()
                .and_then(|n| n.try_into().ok()),
            exit_code: Some(i32::try_from(exit).ok()?),
            passed: Some(passed),
            failed: Some(failed),
        },
        failure,
    })
}

/// A selection hook binds the event once. A marked run must match the same host context.
pub async fn capture_tool_event(db: &Path, agent: &str, raw: &[u8]) -> Result<bool> {
    if raw.len() > 1_048_576 || agent.trim().is_empty() {
        return Ok(false);
    }
    let Ok(value) = serde_json::from_slice::<Value>(raw) else {
        return Ok(false);
    };
    let field = |name: &str| value.get(name)?.as_str().filter(|s| !s.trim().is_empty());
    let (Some(session), Some(cwd), Some(tool), Some(hook), Some(_)) = (
        field("session_id"),
        field("cwd"),
        field("tool_name"),
        field("hook_event_name"),
        field("tool_use_id"),
    ) else {
        return Ok(false);
    };
    if !Path::new(cwd).is_absolute() {
        return Ok(false);
    }
    let binding = digest(&[session, cwd]);
    let input = &value["tool_input"];
    let response = &value["tool_response"];
    match (hook, tool) {
        (
            "PostToolUse",
            "mcp__memvault__learned_action" | "mcp__plugin_memvault_memvault__learned_action",
        ) => {
            if input["agent_id"] != agent {
                return Ok(false);
            }
            let Some(action) = action_response(response) else {
                return Ok(false);
            };
            let (Some(event), Some(rule)) = (action["event_id"].as_str(), action["rule"].as_str())
            else {
                return Ok(false);
            };
            if !matches!(evidence_kind(rule), Some("unit" | "integration")) {
                return Ok(false);
            }
            let log = ComplianceStore::new(&db.to_string_lossy())?;
            log.bind_action_hook(agent, event, &binding, rule).await
        }
        ("PostToolUse" | "PostToolUseFailure", "Bash") => {
            let Some(command) = input["command"].as_str() else {
                return Ok(false);
            };
            let Some(run) = cargo_run(command, response, hook == "PostToolUseFailure") else {
                return Ok(false);
            };
            let log = ComplianceStore::new(&db.to_string_lossy())?;
            let result = record_bound_evidence(
                &log,
                agent,
                run.event,
                run.report,
                Some(&binding),
                run.failure.as_deref(),
            )
            .await?;
            Ok(result.recorded)
        }
        _ => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const COMMAND: &str = "MEMVAULT_EVENT_ID=61b911cf-c86e-4c17-a807-38b6b6386cc4 cargo test --lib";
    const PASS: &str = "running 1 test\ntest example ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s";

    #[test]
    fn only_complete_marked_runs_are_consumed() {
        let response = json!({"exitCode":0,"stdout":PASS});
        let run = cargo_run(COMMAND, &response, false).unwrap();
        assert_eq!(run.report.kind, "unit");
        assert_eq!(run.report.passed, Some(1));
        assert!(run.failure.is_none());
        assert!(cargo_run(COMMAND, &response, true).is_none());
        for bad in [
            "cargo test --lib".to_owned(),
            format!("{COMMAND} | tail"),
            format!("{COMMAND}\ntrue"),
            format!("{COMMAND} -- --ignored"),
        ] {
            assert!(cargo_run(&bad, &response, false).is_none());
        }
        for bad in [
            json!({"stdout":PASS}),
            json!({"exit_code":0,"stdout":PASS,"truncated":true}),
            json!({"exit_code":0,"stdout":PASS,"interrupted":true}),
            json!({"exit_code":0,"stdout":format!("{PASS}\n{PASS}")}),
            json!({"exit_code":0,"stdout":PASS.replace("1 passed", "2 passed")}),
            json!({"exit_code":0,"stdout":PASS.replace("0 filtered", "1 filtered")}),
        ] {
            assert!(cargo_run(COMMAND, &bad, false).is_none());
        }
    }

    #[test]
    fn failure_identity_ignores_order_but_not_target_or_test_names() {
        let fingerprint = |names: &str, command: &str| {
            let output = format!(
                "running 2 tests\n{names}\ntest result: FAILED. 0 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s"
            );
            cargo_run(command, &json!({"exit_code":101,"stdout":output}), true)
                .unwrap()
                .failure
                .unwrap()
        };
        let names = "test one ... FAILED\ntest two ... FAILED";
        let hash = fingerprint(names, COMMAND);
        assert_eq!(
            hash,
            fingerprint("test two ... FAILED\ntest one ... FAILED", COMMAND)
        );
        assert_ne!(hash, fingerprint(&names.replace("one", "three"), COMMAND));
        assert_ne!(
            hash,
            fingerprint(names, &COMMAND.replace("--lib", "--test api"))
        );
    }

    #[test]
    fn ambiguous_mcp_output_is_not_a_binding() {
        let item = json!({"type":"text","text":"{\"event_id\":\"test\"}"});
        assert!(action_response(&json!({"isError":true,"content":[item]})).is_none());
        assert!(action_response(&json!([item, item])).is_none());
        assert_eq!(action_response(&json!([item])).unwrap()["event_id"], "test");
    }
}
