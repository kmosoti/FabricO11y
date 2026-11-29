//! Opt-in, local process qualification for protected adapter custody.
use fabric::{
    observation::{self, Data},
    spindle::{self, Reply, Request},
};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Owned(Child);
impl Drop for Owned {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn bounded_wait(child: &mut Child) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        assert!(Instant::now() < deadline, "fixture child timed out");
        thread::sleep(Duration::from_millis(20));
    }
}
fn binary(name: &str) -> PathBuf {
    let path = PathBuf::from(std::env::var_os(name).expect("explicit fixture binary"));
    assert!(
        path.is_absolute() && path.is_file(),
        "invalid fixture binary"
    );
    path
}
fn sha256(bytes: &[u8]) -> String {
    // Independent of the implementation's hash helper, as in deployment_profiles.
    let mut child = Owned(
        Command::new("/usr/bin/sha256sum")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    child.0.stdin.take().unwrap().write_all(bytes).unwrap();
    let mut stdout = child.0.stdout.take().unwrap();
    let mut digest = String::new();
    use std::io::Read;
    assert!(bounded_wait(&mut child.0).success());
    stdout.read_to_string(&mut digest).unwrap();
    digest.split_whitespace().next().unwrap().to_owned()
}
fn start_spindle(bin: &Path, config: &Path, log: &Path) -> Owned {
    let err = File::create(log).unwrap();
    Owned(
        Command::new(bin)
            .env_clear()
            .arg("serve")
            .arg(config)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(err)
            .spawn()
            .unwrap(),
    )
}
fn request(socket: &Path, request: &Request) -> Result<Reply, String> {
    spindle::transport::request(socket, request, Instant::now() + Duration::from_secs(2))
}
fn ready(socket: &Path, child: &mut Child) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(Reply::FabricProgress { origin, .. }) = request(socket, &Request::FabricProgress)
        {
            return origin;
        }
        assert!(
            child.try_wait().unwrap().is_none(),
            "spindle exited before readiness"
        );
        assert!(Instant::now() < deadline, "spindle readiness timeout");
        thread::sleep(Duration::from_millis(25));
    }
}
fn clean(bytes: &[u8], secrets: &[&str]) {
    for secret in secrets {
        assert!(
            !bytes.windows(secret.len()).any(|b| b == secret.as_bytes()),
            "restricted material appeared in fixture output"
        );
    }
}
fn scan_tree(dir: &Path, secrets: &[&str]) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            scan_tree(&entry.path(), secrets);
        } else if kind.is_file() {
            let metadata = entry.metadata().unwrap();
            assert!(
                metadata.len() <= 64 * 1024 * 1024,
                "fixture file exceeds scan bound"
            );
            clean(&fs::read(entry.path()).unwrap(), secrets);
        }
    }
}
#[test]
#[ignore = "requires explicit packaged spindle and fabric-adapter binary paths"]
fn protected_adapter_persists_only_captured_bytes_across_spindle_restart() {
    let spindle_bin = binary("FABRIC_PROTECTED_SPINDLE_TEST_BIN");
    let adapter_bin = binary("FABRIC_PROTECTED_ADAPTER_TEST_BIN");
    let root = tempfile::tempdir_in(std::env::var_os("TMPDIR").expect("disk TMPDIR")).unwrap();
    assert!(!root.path().starts_with("/tmp") && !root.path().starts_with("/dev/shm"));
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let socket = root.path().join("spindle.sock");
    let store = root.path().join("custody");
    let outbox = root.path().join("outbox");
    let config = root.path().join("spindle.json");
    let policy = root.path().join("policy.json");
    let policy_text = r#"{"version":2,"policy_id":"fixture","max_input_bytes":4096,"max_work":1000000,"rules":[],"paths":[{"path":["env","REGION"],"action":{"kind":"scalar","scalar_type":"text"}},{"path":["env","TOKEN"],"action":{"kind":"redact"}},{"path":["samples"],"action":{"kind":"scalar_array","scalar_type":"integer","max_items":3}}]}"#;
    fs::write(&policy, policy_text).unwrap();
    fs::set_permissions(&policy, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&config, serde_json::to_vec(&json!({"socket":socket,"storage":store,"quota_bytes":67108864,"max_connections":8,"client_timeout_ms":2000,"files":[],"journal":null,"host":null})).unwrap()).unwrap();
    let mut spindle = start_spindle(&spindle_bin, &config, &root.path().join("spindle-1.log"));
    let origin = ready(&socket, &mut spindle.0);
    let raw = r#"{"env":{"REGION":"visible","TOKEN":"FORBIDDEN-TOKEN","FORBIDDEN-NAME":"FORBIDDEN-VALUE"},"samples":[1,2]}"#;
    let captured = br#"{"env":{"REGION":"visible","TOKEN":"[REDACTED]"},"samples":[1,2]}"#;
    let raw_digest = sha256(raw.as_bytes());
    let capture_digest = sha256(captured);
    let policy_digest = sha256(policy_text.as_bytes());
    assert_ne!(raw_digest, capture_digest);
    let secrets = [
        "FORBIDDEN-TOKEN",
        "FORBIDDEN-NAME",
        "FORBIDDEN-VALUE",
        raw_digest.as_str(),
    ];
    let report = json!({"command":"record_application","report_id":"00000000-0000-4001-8000-000000000001","context":{"run_id":"00000000-0000-4000-8000-000000000001"},"scope":{"origin":origin,"producer":"batch-fixture"},"parent_report_id":null,"schema":"example.result.v1","producer_completion":{"unix_ms":42,"clock":{"clock_id":"producer","source":"fixture","uncertainty_ms":null}},"artifact_json":raw,"timestamp_ns":123});
    let generic = json!({"command":"record","report_id":"00000000-0000-4001-8000-000000000002","context":{"run_id":"00000000-0000-4000-8000-000000000001"},"data":{"kind":"agent_run","agent":"fixture","run_id":"00000000-0000-4000-8000-000000000001","duration_ns":3,"status":"ok"},"timestamp_ns":123});
    let stdout_path = root.path().join("adapter.stdout");
    let stderr_path = root.path().join("adapter.stderr");
    let mut adapter = Owned(
        Command::new(&adapter_bin)
            .env_clear()
            .arg(&socket)
            .args(["batch-fixture", "--batch-outbox"])
            .arg(&outbox)
            .arg("--protected-policy")
            .arg(&policy)
            .arg(&origin)
            .stdin(Stdio::piped())
            .stdout(File::create(&stdout_path).unwrap())
            .stderr(File::create(&stderr_path).unwrap())
            .spawn()
            .unwrap(),
    );
    {
        let mut stdin = adapter.0.stdin.take().unwrap();
        writeln!(stdin, "{report}").unwrap();
        writeln!(stdin, "{generic}").unwrap();
    }
    assert!(
        bounded_wait(&mut adapter.0).success(),
        "adapter exited unsuccessfully"
    );
    let output = fs::read(&stdout_path).unwrap();
    clean(&output, &secrets);
    let replies: Vec<Value> = std::str::from_utf8(&output)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(replies.len() >= 2);
    let accepted = &replies[0];
    assert_eq!(accepted["delivery_state"], "custody_confirmed");
    assert_eq!(
        accepted["capture"]["captured_digest"]["hex"],
        capture_digest
    );
    assert_eq!(accepted["original_artifact_digest"]["hex"], capture_digest);
    assert_eq!(accepted["capture"]["policy_digest"]["hex"], policy_digest);
    assert_eq!(
        accepted["capture"]["omissions"],
        json!(["policy_excluded", "redacted"])
    );
    assert_eq!(replies[1]["code"], "invalid");
    assert!(
        replies[1]["error"]
            .as_str()
            .unwrap()
            .contains("protected outbox requires application capture")
    );
    let rows = spindle::transport::read_raw_for_origin(
        &socket,
        &origin,
        0,
        Instant::now() + Duration::from_secs(3),
    )
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, accepted["receipt"]["id"].as_u64().unwrap());
    assert!(
        spindle::transport::read_raw_for_origin(
            &socket,
            &origin,
            rows[0].0,
            Instant::now() + Duration::from_secs(3)
        )
        .unwrap()
        .is_empty()
    );
    clean(&rows[0].1, &secrets);
    let frame = observation::decode_versioned(&rows[0].1).unwrap();
    assert_eq!(
        serde_json::to_value(frame.identity()).unwrap(),
        accepted["receipt"]["identity"]
    );
    let Data::JsonLog { fields } = frame.data() else {
        panic!("expected protected carrier")
    };
    let protected = &fields["fabrico11y.application_result.protected.v2"];
    assert_eq!(protected["capture"], accepted["capture"]);
    assert_eq!(
        protected["result"]["payload"],
        serde_json::from_slice::<Value>(captured).unwrap()
    );
    assert_eq!(
        protected["result"]["original_artifact_digest"]["hex"],
        capture_digest
    );
    assert!(matches!(
        request(&socket, &Request::Stop).unwrap(),
        Reply::Stopped
    ));
    assert!(bounded_wait(&mut spindle.0).success());
    let mut restarted = start_spindle(&spindle_bin, &config, &root.path().join("spindle-2.log"));
    assert_eq!(ready(&socket, &mut restarted.0), origin);
    let reopened = spindle::transport::read_raw_for_origin(
        &socket,
        &origin,
        0,
        Instant::now() + Duration::from_secs(3),
    )
    .unwrap();
    assert_eq!(
        reopened, rows,
        "restart must retain exact receipt row and frame"
    );
    assert!(matches!(
        request(&socket, &Request::Stop).unwrap(),
        Reply::Stopped
    ));
    assert!(bounded_wait(&mut restarted.0).success());
    scan_tree(root.path(), &secrets);
}
