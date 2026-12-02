use super::*;
use serde_json::{json, Value};
use std::{fs, io::Write};
use tempfile::tempdir;

const ID: &str = "01234567-0000-4000-8000-0123456789ab";
const OTHER: &str = "01234567-0000-4000-8000-000000000001";
const AT: &str = "2026-01-02T00:00:00Z";

fn write(root: &Path, rel: &str, rows: &[Value]) -> PathBuf {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = File::create(&path).unwrap();
    for row in rows {
        writeln!(file, "{row}").unwrap();
    }
    path
}

fn rollout(day: &str, id: &str) -> String {
    format!("sessions/2026/01/{day}/rollout-2026-01-{day}T00-00-00-{id}.jsonl")
}

fn token(at: &str, used: u64, percent: u32, reset: i64) -> Value {
    json!({"type":"event_msg","timestamp":at,"payload":{"type":"token_count",
        "info":{"last_token_usage":{"input_tokens":used,"cached_input_tokens":123},"total_token_usage":{"input_tokens":9999999},"model_context_window":900000},
        "rate_limits":{"primary":{"window_minutes":300,"used_percent":20,"resets_at":reset},
                       "secondary":{"window_minutes":10080,"used_percent":percent,"resets_at":reset}}}})
}

fn read(root: &Path, runtime: Runtime) -> RecordReads {
    read_home(
        root,
        runtime,
        &[ID.to_string()],
        &HashMap::new(),
        &mut (32 * 1024 * 1024),
    )
    .unwrap()
}

#[test]
fn usage_records_keep_the_provider_reset_and_the_participants_own_last_call() {
    let home = tempdir().unwrap();
    let old = write(
        home.path(),
        &rollout("01", ID),
        &[token("2026-01-01T00:00:00Z", 810111, 94, 1767500000)],
    );
    File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH)
        .unwrap();
    let fresh = write(
        home.path(),
        &rollout("02", OTHER),
        &[
            token(AT, 7, 2, 1768000000),
            json!({"type":"event_msg","timestamp":AT,"payload":{"type":"token_count","info":null,"rate_limits":null}}),
        ],
    );
    File::options()
        .append(true)
        .open(fresh)
        .unwrap()
        .write_all(b"{\"type\":")
        .unwrap();
    let out = read(home.path(), Runtime::Codex);
    let call = out.calls[ID].as_ref().unwrap();
    assert_eq!(call.value.used_tokens, 810111);
    assert_eq!(call.value.window, Some(900000));
    let meter = out.meter.unwrap();
    assert_eq!(meter.at, AT.parse::<DateTime<Utc>>().unwrap());
    assert_eq!(meter.value.windows[1].used_percent, 2.0);
    assert_eq!(meter.value.windows[1].window_minutes, 10080);
}

#[test]
fn usage_records_claude_sums_cache_and_skips_errors_sidechains_and_other_sessions() {
    let home = tempdir().unwrap();
    let row = json!({"type":"assistant","sessionId":ID,"timestamp":AT,"message":{"model":"model-a",
        "content":[{"type":"text","text":"private fixture"}],"usage":{"input_tokens":2,"cache_read_input_tokens":214818,"cache_creation_input_tokens":804}}});
    let mut failed = row.clone();
    failed["isApiErrorMessage"] = json!(true);
    failed["message"]["usage"] = json!({"input_tokens":0});
    let mut synthetic = failed.clone();
    synthetic["isApiErrorMessage"] = json!(false);
    synthetic["message"]["model"] = json!("<synthetic>");
    let mut side = failed.clone();
    side["isApiErrorMessage"] = json!(false);
    side["isSidechain"] = json!(true);
    let mut foreign = row.clone();
    foreign["sessionId"] = json!(OTHER);
    foreign["message"]["usage"] = json!({"input_tokens":9});
    write(
        home.path(),
        &format!("projects/project/{ID}.jsonl"),
        &[row, failed, synthetic, side, foreign],
    );
    let out = read(home.path(), Runtime::ClaudeCode);
    let call = out.calls[ID].as_ref().unwrap();
    assert_eq!(call.value.used_tokens, 215624);
    assert_eq!(call.value.model.as_deref(), Some("model-a"));
    assert_eq!(call.value.window, None);
}

#[test]
fn usage_records_respect_byte_limits_identity_and_file_type() {
    let home = tempdir().unwrap();
    let path = write(
        home.path(),
        &rollout("02", ID),
        &[token(AT, 0, 0, 1768000000)],
    );
    let out = read_home(
        home.path(),
        Runtime::Codex,
        &[ID.into(), "../outside".into()],
        &HashMap::new(),
        &mut 8,
    )
    .unwrap();
    assert_eq!(out.calls[ID].as_ref().unwrap_err(), &Issue::TailLimit);
    assert_eq!(
        out.calls["../outside"].as_ref().unwrap_err(),
        &Issue::InvalidId
    );
    let alias = home.path().join(rollout("01", ID));
    fs::create_dir_all(alias.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&path, &alias).unwrap();
    let out = read(home.path(), Runtime::Codex);
    assert!(
        out.calls[ID].is_err(),
        "a record link cannot supply an identity"
    );
    fs::remove_file(&alias).unwrap();
    fs::copy(path, alias).unwrap();
    assert_eq!(
        read(home.path(), Runtime::Codex).calls[ID]
            .as_ref()
            .unwrap_err(),
        &Issue::Ambiguous
    );
}

#[test]
fn usage_records_find_a_busy_old_partition_and_keep_partial_windows_explicit() {
    let home = tempdir().unwrap();
    let mut newer = token(AT, 11, 3, 1768000000);
    newer["payload"]["rate_limits"]["secondary"] = Value::Null;
    newer["payload"]["rate_limits"]["rate_limit_reached_type"] = json!("private fixture");
    let old = write(home.path(), &rollout("01", ID), &[newer]);
    let later = write(
        home.path(),
        &rollout("02", OTHER),
        &[token("2026-01-01T00:00:00Z", 2, 99, 1767500000)],
    );
    for (path, age) in [(old, 600), (later, 30)] {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(age))
            .unwrap();
    }
    let m = read(home.path(), Runtime::Codex).meter.unwrap();
    assert_eq!(m.at, AT.parse::<DateTime<Utc>>().unwrap());
    assert_eq!(m.warning, Some("weekly_not_reported"));
    assert!(!serde_json::to_string(&m.value)
        .unwrap()
        .contains("private fixture"));
}

#[test]
fn usage_records_skip_large_unrelated_rows_and_refuse_an_overflow() {
    let home = tempdir().unwrap();
    let row = json!({"type":"assistant","sessionId":ID,"timestamp":AT,"message":{"model":"m","usage":{"input_tokens":10}}});
    let rel = format!("projects/project/{ID}.jsonl");
    let path = write(
        home.path(),
        &rel,
        &[
            row.clone(),
            json!({"type":"user","message":{"content":"x".repeat(BLOCK*2)}}),
        ],
    );
    assert_eq!(
        read(home.path(), Runtime::ClaudeCode).calls[ID]
            .as_ref()
            .unwrap()
            .value
            .used_tokens,
        10
    );
    File::options()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(&vec![b'x'; FILE_BYTES + 1])
        .unwrap();
    assert_eq!(
        read(home.path(), Runtime::ClaudeCode).calls[ID]
            .as_ref()
            .unwrap_err(),
        &Issue::TailLimit
    );
    let mut overflow = row;
    overflow["message"]["usage"] = json!({"input_tokens":u64::MAX,"cache_read_input_tokens":1});
    write(home.path(), &rel, &[overflow]);
    assert_eq!(
        read(home.path(), Runtime::ClaudeCode).calls[ID]
            .as_ref()
            .unwrap_err(),
        &Issue::Malformed
    );
    assert_eq!(
        read_home(
            &home.path().join("absent"),
            Runtime::ClaudeCode,
            &[],
            &HashMap::new(),
            &mut 80
        )
        .unwrap_err(),
        Issue::Missing
    );
}

#[test]
fn usage_records_pinned_project_precedes_a_copy_and_over_limit_is_observable() {
    let home = tempdir().unwrap();
    let row = json!({"type":"assistant","sessionId":ID,"timestamp":AT,"message":{"model":"m","usage":{"input_tokens":13}}});
    write(
        home.path(),
        &format!("projects/-work-one/{ID}.jsonl"),
        &[row.clone()],
    );
    write(home.path(), &format!("projects/copy/{ID}.jsonl"), &[row]);
    let dirs = HashMap::from([(ID.to_string(), PathBuf::from("/work/one"))]);
    let got = read_home(
        home.path(),
        Runtime::ClaudeCode,
        &[ID.into()],
        &dirs,
        &mut 10000,
    )
    .unwrap();
    assert_eq!(got.calls[ID].as_ref().unwrap().value.used_tokens, 13);
    let high = token(AT, 12, 101, 1768000000);
    let m = read_limits(AT.parse().unwrap(), &high["payload"]["rate_limits"]).unwrap();
    assert_eq!(m.value.windows[1].used_percent, 101.0);
    assert_eq!(m.warning, Some("above_100_percent"));
}

#[test]
fn usage_records_scan_newer_partitions_first_and_keep_coverage_separate() {
    let home = tempdir().unwrap();
    for i in 1..=5 {
        let id = format!("44444444-4444-4444-8444-{i:012}");
        let mut row = token(AT, 8, 8, 1768000000);
        row["payload"]["rate_limits"]["secondary"] = Value::Null;
        let path = write(home.path(), &rollout(&format!("{i:02}"), &id), &[row]);
        let changed = AT.parse::<DateTime<Utc>>().unwrap() + chrono::Duration::seconds(i);
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(changed.into())
            .unwrap();
    }
    let mut index = Index {
        fs: RepoReads::new(home.path()).unwrap(),
        left: 8,
        incomplete: false,
        files: vec![],
    };
    index.codex(Path::new("sessions"), 0).unwrap();
    assert!(index.incomplete);
    assert_eq!(index.files.len(), 1);
    assert!(index.files[0].id.ends_with("000000000005"));
    let meter = read(home.path(), Runtime::Codex).meter.unwrap();
    assert_eq!(meter.warning, Some("weekly_not_reported"));
    assert_eq!(meter.value.coverage_warning, Some("scan_limit"));
}
