use tear_run::test::{BatchConfig, BatchReport, SingleTest};
use tear_run::{HostCommand, LinkHost, ProcessLink};
use tempfile::TempDir;

fn run_model(
    test_id: &str,
    runs: usize,
    bug: Option<&str>,
) -> (BatchReport, SingleTest<ProcessLink>, TempDir) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cmd = HostCommand::new(env!("CARGO_BIN_EXE_rain-tear")).ring2_only();
    let mut test = SingleTest::new(LinkHost::new(ProcessLink::new(cmd))).with_data_dir(tmp.path());
    let cfg = BatchConfig {
        test: Some(test_id.to_owned()),
        seed: 1,
        runs,
        bug: bug.map(str::to_owned),
        ..BatchConfig::default()
    };
    let report = test.run(&cfg);
    (report, test, tmp)
}

fn assert_passes(test_id: &str, runs: usize) {
    let (report, _, _tmp) = run_model(test_id, runs, None);
    assert!(
        report.is_ok(),
        "model `{test_id}` failed: {:?} (replay: {:?})",
        report.failure,
        report.last_replay_token
    );
}

fn assert_catches_bug_and_replays(test_id: &str, runs: usize, bug: &str) {
    let (report, mut test, _tmp) = run_model(test_id, runs, Some(bug));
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
    assert_passes("vault-concurrent-sync", 15);
}

#[test]
fn vault_concurrent_sync_catches_planted_bug_and_replays() {
    assert_catches_bug_and_replays("vault-concurrent-sync", 20, "skip-rev-check");
}

#[test]
fn pairing_auth_model_passes() {
    assert_passes("pairing-auth", 20);
}

#[test]
fn pairing_auth_catches_planted_bug_and_replays() {
    assert_catches_bug_and_replays("pairing-auth", 20, "reuse-pairing-code");
}

#[test]
fn folder_concurrent_sync_model_passes() {
    assert_passes("folder-concurrent-sync", 20);
}

#[test]
fn folder_concurrent_sync_catches_planted_bug_and_replays() {
    assert_catches_bug_and_replays("folder-concurrent-sync", 20, "skip-folder-link-rewrite");
}
