use tear_run::test::{BatchConfig, BatchReport, SingleTest};
use tear_run::{HostCommand, LinkHost, ProcessLink};
use tempfile::TempDir;

fn run_model(
    test_id: &str,
    runs: usize,
    bug: Option<&str>,
    shrink: bool,
) -> (BatchReport, SingleTest<ProcessLink>, TempDir) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cmd = HostCommand::new(env!("CARGO_BIN_EXE_rain-tear")).ring2_only();
    let mut test: SingleTest<ProcessLink> =
        SingleTest::new(LinkHost::new(ProcessLink::new(cmd))).with_data_dir(tmp.path());
    let cfg = BatchConfig {
        test: Some(test_id.to_owned()),
        seed: 1,
        runs,
        bug: bug.map(str::to_owned),
        shrink: shrink && std::env::var("RAIN_TEAR_NO_SHRINK").is_err(),
        ..BatchConfig::default()
    };
    let report = test.run(&cfg);
    (report, test, tmp)
}

fn assert_passes(test_id: &str, runs: usize, shrink: bool) {
    let (report, _, _tmp) = run_model(test_id, runs, None, shrink);
    assert!(
        report.is_ok(),
        "model `{test_id}` failed: {:?} (replay: {:?})",
        report.failure,
        report.last_replay_token
    );
}

fn assert_catches_bug_and_replays(test_id: &str, runs: usize, bug: &str, shrink: bool) {
    let (report, mut test, _tmp) = run_model(test_id, runs, Some(bug), shrink);
    assert!(
        !report.is_ok(),
        "expected model `{test_id}` to catch planted bug `{bug}` in {runs} runs"
    );
    let token = report
        .last_replay_token
        .as_deref()
        .expect("failed run should produce a replay token");

    let cfg = BatchConfig {
        test: Some(test_id.to_owned()),
        seed: 1,
        runs: 1,
        bug: Some(bug.to_owned()),
        shrink,
        ..BatchConfig::default()
    };
    let replay = test
        .replay(&cfg, token, false)
        .expect("replay token should decode and run");
    assert!(
        replay.report.failure.is_some(),
        "replaying `{token}` for `{test_id}` with bug `{bug}` should reproduce failure"
    );
}

#[test]
fn vault_concurrent_sync_model_passes() {
    assert_passes("vault-concurrent-sync", 15, true);
}

#[test]
fn vault_concurrent_sync_catches_planted_bug_and_replays() {
    assert_catches_bug_and_replays("vault-concurrent-sync", 20, "skip-rev-check", true);
}

#[test]
fn pairing_auth_model_passes() {
    assert_passes("pairing-auth", 20, true);
}

#[test]
fn pairing_auth_catches_planted_bug_and_replays() {
    assert_catches_bug_and_replays("pairing-auth", 20, "reuse-pairing-code", true);
}

#[test]
fn folder_concurrent_sync_model_passes() {
    assert_passes("folder-concurrent-sync", 20, true);
}

#[test]
fn folder_concurrent_sync_catches_planted_bug_and_replays() {
    assert_catches_bug_and_replays(
        "folder-concurrent-sync",
        20,
        "skip-folder-link-rewrite",
        true,
    );
}

#[test]
fn spreadsheet_concurrent_edit_model_passes() {
    assert_passes("spreadsheet-concurrent-edit", 5, false);
}

#[test]
fn spreadsheet_concurrent_edit_catches_conflict_bug_and_replays() {
    assert_catches_bug_and_replays(
        "spreadsheet-concurrent-edit",
        20,
        "skip-spreadsheet-conflict",
        false,
    );
}

#[test]
fn spreadsheet_concurrent_edit_catches_outside_resync_bug_and_replays() {
    assert_catches_bug_and_replays(
        "spreadsheet-concurrent-edit",
        20,
        "skip-spreadsheet-outside-resync",
        false,
    );
}

#[test]
fn spreadsheet_v2_catches_condfmt_or_chart_bug_and_replays() {
    assert_catches_bug_and_replays(
        "spreadsheet-concurrent-edit",
        20,
        "drop-spreadsheet-condfmt-on-structure",
        true,
    );
}

#[test]
#[ignore = "long spreadsheet model stress run; set RAIN_TEAR_STRESS_SECS"]
fn spreadsheet_concurrent_edit_model_long_stress() {
    use std::time::{Duration, Instant};
    let secs: u64 = std::env::var("RAIN_TEAR_STRESS_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(900);
    let max_steps: usize = std::env::var("RAIN_TEAR_STRESS_MAX_STEPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let runs_per_seed: usize = std::env::var("RAIN_TEAR_STRESS_RUNS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let tmp = tempfile::tempdir().expect("tempdir");
    let cmd = HostCommand::new(env!("CARGO_BIN_EXE_rain-tear")).ring2_only();
    let mut test: SingleTest<ProcessLink> =
        SingleTest::new(LinkHost::new(ProcessLink::new(cmd))).with_data_dir(tmp.path());
    let start = Instant::now();
    let deadline = start + Duration::from_secs(secs);
    let mut seed = 1u64;
    let mut seeds = 0u64;
    let mut runs = 0usize;
    let mut steps = 0usize;
    while Instant::now() < deadline {
        let cfg = BatchConfig {
            test: Some("spreadsheet-concurrent-edit".to_owned()),
            seed,
            runs: runs_per_seed,
            max_steps,
            shrink: false,
            ..BatchConfig::default()
        };
        let report = test.run(&cfg);
        seeds += 1;
        runs += report.runs_executed;
        steps += report.total_steps;
        if !report.is_ok() {
            panic!(
                "stress seed {} failed after {} seeds, {} runs, {} steps (elapsed {:.1}s): {:?} replay {:?}",
                seed,
                seeds,
                runs,
                steps,
                start.elapsed().as_secs_f64(),
                report.failure,
                report.last_replay_token
            );
        }
        seed += 1;
    }
    println!(
        "spreadsheet stress ok: seeds={} runs={} steps={} elapsed={:.1}s",
        seeds,
        runs,
        steps,
        start.elapsed().as_secs_f64()
    );
}
