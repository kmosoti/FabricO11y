use super::*;
use fabric::{
    canonical::{self, AcceptPlan, ForwardRecord, PlanDecision, PlanProposal, PlanScope},
    observation::{Data, Identity, ObservationV3},
};
use std::{
    collections::BTreeMap,
    fs,
    net::{TcpListener, TcpStream},
    os::unix::fs::{MetadataExt, PermissionsExt},
    sync::{Arc, Barrier, mpsc},
    thread,
    time::{Duration, Instant},
};

const READER: &str = "reader-secret-for-test";
const NODE: &str = "node-secret-for-test";
const WRITER: &str = "writer-secret-for-test";
const OTHER: &str = "other-writer-secret-for-test";

fn config(root: &Path) -> Config {
    let credential = |name: &str, text: &str| {
        let path = root.join(name);
        fs::write(&path, text).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        path
    };
    Config {
        listen: "127.0.0.1:0".into(),
        storage: root.join("ledger"),
        projection: root.join("projection"),
        quota_bytes: 16 << 20,
        projection_quota_bytes: 4 << 20,
        reader_credential_file: credential("reader", READER),
        nodes: vec![NodeGrant {
            origin: "origin".into(),
            credential_file: credential("node", NODE),
        }],
        decision_writers: vec![
            DecisionWriterGrant {
                writer: "owner".into(),
                scope: "plan".into(),
                origin: "origin".into(),
                producer: "worker".into(),
                credential_file: credential("writer", WRITER),
            },
            DecisionWriterGrant {
                writer: "other".into(),
                scope: "other".into(),
                origin: "origin".into(),
                producer: "worker".into(),
                credential_file: credential("other", OTHER),
            },
        ],
        node_quota_bytes: BTreeMap::new(),
        engine_endpoint: None,
        engine_auth_token_file: None,
        allow_unauthenticated_loopback_engine: false,
        max_connections: 8,
    }
}
struct ObservedServer {
    address: String,
    stop: Arc<AtomicBool>,
    task: thread::JoinHandle<()>,
    reads: Arc<ReadState>,
    ledger: Arc<Mutex<Ledger>>,
}
fn start_observed(config: &Config) -> ObservedServer {
    let server = Server::open(config.clone()).unwrap();
    let address = server.address();
    let stop = server.stop_handle();
    let reads = server.reads.clone();
    let ledger = server.ledger.clone();
    let task = thread::spawn(move || server.serve().unwrap());
    ObservedServer {
        address,
        stop,
        task,
        reads,
        ledger,
    }
}
fn start(config: &Config) -> (String, Arc<AtomicBool>, thread::JoinHandle<()>) {
    let running = start_observed(config);
    (running.address, running.stop, running.task)
}
fn exchange(address: &str, credential: &str, request: &Request) -> Response {
    canonical::exchange(
        address,
        credential,
        request,
        Instant::now() + Duration::from_secs(10),
    )
    .unwrap()
}
fn proposal(sequence: u64, digit: char) -> String {
    let carrier = PlanProposal {
        version: 1,
        scope: PlanScope("plan".into()),
        proposal_id: digit.to_string().repeat(64),
    };
    let mut fields = serde_json::Map::new();
    fields.insert(
        canonical::PROPOSAL_MARKER.into(),
        serde_json::to_string(&carrier).unwrap().into(),
    );
    serde_json::to_string(&ObservationV3 {
        version: observation::VERSION_V3,
        registry: observation::REGISTRY_V3.into(),
        context: fabric::run::RunContext {
            run_id: "aaaa0000-0000-0000-0000-000000000001".into(),
        },
        identity: Identity {
            producer: "worker".into(),
            generation: "generation".into(),
            sequence,
        },
        timestamp_ns: 7,
        resource: "local".into(),
        data: Data::JsonLog { fields },
    })
    .unwrap()
}
fn command(authority: &str, id: &str, head: Option<i64>, source_id: u64, raw: &str) -> String {
    serde_json::to_string(&AcceptPlan {
        version: 1,
        authority: authority.into(),
        command_id: id.into(),
        scope: PlanScope("plan".into()),
        expected_head: head,
        origin: "origin".into(),
        source_id,
        proposal_raw: raw.into(),
    })
    .unwrap()
}
fn accept(address: &str, credential: &str, body: &str) -> Response {
    exchange(
        address,
        credential,
        &Request::AcceptPlan { body: body.into() },
    )
}
fn wrong_mac_writer(address: &str, request: &Request) -> Response {
    let mut stream = TcpStream::connect(address).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let nonce = canonical::random_nonce_hex().unwrap();
    let hello = canonical::ClientHello {
        version: canonical::AUTH_HANDSHAKE_VERSION,
        client_nonce: nonce.clone(),
    };
    canonical::write_frame(&mut stream, &serde_json::to_vec(&hello).unwrap(), deadline).unwrap();
    let challenge: canonical::ServerChallenge =
        serde_json::from_slice(&canonical::read_frame(&mut stream, deadline).unwrap()).unwrap();
    canonical::verify_server_challenge(WRITER, &nonce, &challenge).unwrap();
    let proof =
        canonical::build_client_proof(WRITER, &nonce, &challenge.server_nonce, b"other frame");
    canonical::write_frame(&mut stream, &serde_json::to_vec(&proof).unwrap(), deadline).unwrap();
    canonical::write_frame(&mut stream, &serde_json::to_vec(request).unwrap(), deadline).unwrap();
    serde_json::from_slice(&canonical::read_frame(&mut stream, deadline).unwrap()).unwrap()
}

fn result(response: Response) -> String {
    match response {
        Response::PlanAccepted { decision } => decision,
        other => panic!("expected accepted: {other:?}"),
    }
}
fn head(result: &str) -> i64 {
    serde_json::from_str::<PlanDecision>(result).unwrap().head
}

#[test]
fn reassigned_writer_cannot_replay_historical_scope_after_restart() {
    let scratch = std::env::var_os("TMPDIR").map(PathBuf::from).unwrap();
    let root = tempfile::tempdir_in(scratch).unwrap();
    let mut config = config(root.path());
    let (address, stop, server) = start(&config);
    let authority = match exchange(&address, READER, &Request::Progress) {
        Response::Progress { authority, .. } => authority,
        other => panic!("unexpected progress: {other:?}"),
    };
    let old = proposal(1, 'a');
    let new = proposal(2, 'b').replace("\\\"plan\\\"", "\\\"next\\\"");
    assert_ne!(new, proposal(2, 'b'));
    let ingest = Request::Ingest {
        origin: "origin".into(),
        records: vec![
            ForwardRecord {
                source_id: 1,
                raw: old.clone(),
            },
            ForwardRecord {
                source_id: 2,
                raw: new.clone(),
            },
        ],
    };
    assert!(matches!(
        exchange(&address, NODE, &ingest),
        Response::Committed { through: 2, .. }
    ));
    let old_body = command(&authority, "old", None, 1, &old);
    let _saved = result(accept(&address, WRITER, &old_body));
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();

    config.decision_writers[0].scope = "next".into();
    let (address, stop, server) = start(&config);
    assert!(matches!(
        accept(&address, WRITER, &old_body),
        Response::Error { .. }
    ));
    let mut current: AcceptPlan =
        serde_json::from_str(&command(&authority, "new", None, 2, &new)).unwrap();
    current.scope = PlanScope("next".into());
    let body = serde_json::to_string(&current).unwrap();
    let current_result = result(accept(&address, WRITER, &body));
    assert_eq!(result(accept(&address, WRITER, &body)), current_result);
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
}

#[test]
fn rotated_credentials_reauthenticate_existing_policy_after_restart() {
    let scratch = std::env::var_os("TMPDIR").map(PathBuf::from).unwrap();
    let root = tempfile::tempdir_in(scratch).unwrap();
    let config = config(root.path());
    let (address, stop, server) = start(&config);
    let authority = match exchange(&address, READER, &Request::Progress) {
        Response::Progress { authority, .. } => authority,
        other => panic!("unexpected progress: {other:?}"),
    };
    let raw = proposal(1, 'a');
    let ingest = Request::Ingest {
        origin: "origin".into(),
        records: vec![ForwardRecord {
            source_id: 1,
            raw: raw.clone(),
        }],
    };
    assert!(matches!(
        exchange(&address, NODE, &ingest),
        Response::Committed { through: 1, .. }
    ));
    let body = command(&authority, "rotate", None, 1, &raw);
    let saved = result(accept(&address, WRITER, &body));
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();

    const NEW_READER: &str = "replacement-reader-secret";
    const NEW_NODE: &str = "replacement-node-secret";
    const NEW_WRITER: &str = "replacement-writer-secret";
    fs::write(&config.reader_credential_file, NEW_READER).unwrap();
    fs::write(&config.nodes[0].credential_file, NEW_NODE).unwrap();
    fs::write(&config.decision_writers[0].credential_file, NEW_WRITER).unwrap();
    let (address, stop, server) = start(&config);
    for (secret, request) in [
        (READER, Request::Progress),
        (NODE, Request::Progress),
        (WRITER, Request::AcceptPlan { body: body.clone() }),
    ] {
        assert!(
            canonical::exchange(
                &address,
                secret,
                &request,
                Instant::now() + Duration::from_secs(5)
            )
            .is_err()
        );
    }
    assert!(matches!(exchange(&address, NEW_READER, &Request::Progress),
        Response::Progress { authority: actual, .. } if actual == authority));
    assert!(matches!(
        exchange(&address, NEW_NODE, &ingest),
        Response::Committed { through: 1, .. }
    ));
    assert_eq!(result(accept(&address, NEW_WRITER, &body)), saved);
    assert!(matches!(
        accept(&address, NEW_READER, &body),
        Response::Error { .. }
    ));
    assert!(matches!(
        exchange(&address, NEW_WRITER, &Request::Progress),
        Response::Error { .. }
    ));
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
}

#[test]
fn process_interruption_after_decision_insert_preserves_atomic_acceptance() {
    use std::process::{Command, Stdio};
    if let Some(root) = std::env::var_os("FABRIC_TEST_PLAN_CRASH_ROOT") {
        let config = config(Path::new(&root));
        let (address, _stop, _server) = start(&config);
        let body = std::env::var("FABRIC_TEST_PLAN_CRASH_BODY").unwrap();
        // The test-only ledger hook parks this authenticated exchange after
        // the insert. A response here would mean the cutpoint was not reached.
        let response = accept(&address, WRITER, &body);
        panic!("accept returned before interruption: {response:?}");
    }
    let scratch = std::env::var_os("TMPDIR").expect("disk-backed TMPDIR");
    let scratch = PathBuf::from(scratch);
    assert!(!scratch.starts_with("/tmp") && !scratch.starts_with("/dev/shm"));
    let root = tempfile::tempdir_in(&scratch).unwrap();
    let config = config(root.path());
    let (address, stop, server) = start(&config);
    let authority = match exchange(&address, READER, &Request::Progress) {
        Response::Progress { authority, .. } => authority,
        other => panic!("{other:?}"),
    };
    let raw = proposal(1, 'a');
    assert!(matches!(
        exchange(
            &address,
            NODE,
            &Request::Ingest {
                origin: "origin".into(),
                records: vec![ForwardRecord {
                    source_id: 1,
                    raw: raw.clone()
                }],
            }
        ),
        Response::Committed { through: 1, .. }
    ));
    let body = command(&authority, "crash-command", None, 1, &raw);
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();

    let marker = root.path().join("decision-inserted.marker");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "acceptance_tests::process_interruption_after_decision_insert_preserves_atomic_acceptance"])
        .env("TMPDIR", &scratch).env("FABRIC_TEST_PLAN_CRASH_ROOT", root.path())
        .env("FABRIC_TEST_PLAN_CRASH_BODY", &body).env("FABRIC_TEST_PLAN_INSERT_MARKER", &marker)
        .stdin(Stdio::null()).stdout(Stdio::null()).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if fs::read(&marker).is_ok_and(|bytes| bytes == b"decision-inserted-before-head\n") {
            break;
        }
        if let Some(status) = child.try_wait().unwrap() {
            panic!("crash child exited before cutpoint: {status}");
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("crash child cutpoint timed out");
        }
        thread::sleep(Duration::from_millis(20));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(
        fs::read(&marker).unwrap(),
        b"decision-inserted-before-head\n"
    );
    let db = rusqlite::Connection::open(config.storage.join("canonical.sqlite")).unwrap();
    let count: u64 = db
        .query_row("SELECT count(*) FROM plan_decision", [], |r| r.get(0))
        .unwrap();
    let prior_head: Option<i64> = db
        .query_row("SELECT head FROM plan_scope WHERE scope='plan'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(count, 0);
    assert_eq!(prior_head, None);
    drop(db);
    let (address, stop, server) = start(&config);
    let saved = result(accept(&address, WRITER, &body));
    assert_eq!(result(accept(&address, WRITER, &body)), saved);
    let db = rusqlite::Connection::open(config.storage.join("canonical.sqlite")).unwrap();
    let count: u64 = db
        .query_row("SELECT count(*) FROM plan_decision", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1);
    drop(db);
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
}

#[test]
fn competing_acceptance_lost_reply_new_head_and_restart() {
    transaction_fixture();
}

#[test]
#[ignore = "requires a collected unit in fabrico11y.slice"]
fn competing_acceptance_confined_qualification() {
    assert!(
        fs::read_to_string("/proc/self/cgroup")
            .unwrap()
            .contains("/fabrico11y.slice/")
    );
    transaction_fixture();
}

fn transaction_fixture() {
    let scratch = std::env::var_os("TMPDIR").map(PathBuf::from).unwrap();
    let root = tempfile::tempdir_in(scratch).unwrap();
    let config = config(root.path());
    let receiver = Server::open(config.clone()).unwrap();
    let projection = receiver.projection.clone();
    // Hold the existing projection owner before serving, so ingestion cannot
    // race the projector; acceptance still runs through authenticated TCP.
    let paused_projection = projection.lock().unwrap();
    assert_eq!(paused_projection.progress().checkpoint, 0);
    let address = receiver.address();
    let stop = receiver.stop_handle();
    let server = thread::spawn(move || receiver.serve().unwrap());
    let authority = match exchange(&address, READER, &Request::Progress) {
        Response::Progress { authority, .. } => authority,
        other => panic!("unexpected progress: {other:?}"),
    };
    let a = proposal(1, 'a');
    let b = proposal(2, 'b');
    let ingest = Request::Ingest {
        origin: "origin".into(),
        records: vec![
            ForwardRecord {
                source_id: 1,
                raw: a.clone(),
            },
            ForwardRecord {
                source_id: 2,
                raw: b.clone(),
            },
        ],
    };
    assert!(matches!(
        exchange(&address, NODE, &ingest),
        Response::Committed { through: 2, .. }
    ));
    let a_cmd = command(&authority, "race-a", None, 1, &a);
    let b_cmd = command(&authority, "race-b", None, 2, &b);
    // A writer's configured credential grants only AcceptPlan, and its
    // handshake proof cannot authorize a differently MACed request frame.
    for request in [
        Request::Progress,
        Request::Capabilities,
        Request::Ingest {
            origin: "origin".into(),
            records: vec![],
        },
    ] {
        assert!(matches!(
            exchange(&address, WRITER, &request),
            Response::Error { .. }
        ));
    }
    let tampered = Request::AcceptPlan {
        body: a_cmd.clone(),
    };
    assert!(
        matches!(wrong_mac_writer(&address, &tampered), Response::Error { error } if error == "unauthorized")
    );
    for token in [READER, NODE, OTHER] {
        assert!(matches!(
            accept(&address, token, &a_cmd),
            Response::Error { .. }
        ));
    }
    let mut wrong: AcceptPlan = serde_json::from_str(&a_cmd).unwrap();
    wrong.scope = PlanScope("other".into());
    assert!(matches!(
        accept(&address, WRITER, &serde_json::to_string(&wrong).unwrap()),
        Response::Error { .. }
    ));
    let mut changed: AcceptPlan = serde_json::from_str(&a_cmd).unwrap();
    changed.proposal_raw.push(' ');
    assert!(matches!(
        accept(&address, WRITER, &serde_json::to_string(&changed).unwrap()),
        Response::Error { .. }
    ));
    let mut wrong_record: AcceptPlan = serde_json::from_str(&a_cmd).unwrap();
    wrong_record.proposal_raw = b.clone();
    assert!(
        matches!(accept(&address, WRITER, &serde_json::to_string(&wrong_record).unwrap()), Response::Error{error} if error == "canonical proposal mismatch")
    );
    let db = rusqlite::Connection::open(config.storage.join("canonical.sqlite")).unwrap();
    // Exercise rollback with the existing engine-publication flag, then restore
    // it before the race. Parquet projection progress is a separate checkpoint.
    db.execute(
        "UPDATE records SET published=0 WHERE origin='origin' AND source_id=1",
        [],
    )
    .unwrap();
    db.execute_batch("CREATE TRIGGER abort_plan BEFORE UPDATE OF head ON plan_scope BEGIN SELECT RAISE(ABORT, 'injected'); END;").unwrap();
    assert!(matches!(
        accept(&address, WRITER, &a_cmd),
        Response::Error { error } if error.contains("injected")
    ));
    let count: u64 = db
        .query_row("SELECT count(*) FROM plan_decision", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
    let initial_head: Option<i64> = db
        .query_row("SELECT head FROM plan_scope WHERE scope='plan'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(initial_head.is_none());
    db.execute_batch("DROP TRIGGER abort_plan; UPDATE records SET published=1 WHERE origin='origin' AND source_id=1;").unwrap();
    let published = |db: &rusqlite::Connection| -> u64 {
        db.query_row(
            "SELECT count(*) FROM records WHERE origin='origin' AND source_id IN (1,2) AND published=1",
            [], |row| row.get(0),
        ).unwrap()
    };
    assert_eq!(published(&db), 2);
    assert_eq!(paused_projection.progress().checkpoint, 0);
    assert!(
        matches!(exchange(&address, READER, &Request::Progress), Response::Progress { frontiers, .. } if frontiers.get("origin") == Some(&2))
    );
    drop(db);
    let barrier = Arc::new(Barrier::new(3));
    let mut contenders = Vec::new();
    for body in [a_cmd.clone(), b_cmd.clone()] {
        let address = address.clone();
        let barrier = barrier.clone();
        contenders.push(thread::spawn(move || {
            barrier.wait();
            accept(&address, WRITER, &body)
        }));
    }
    barrier.wait();
    let outcomes: Vec<_> = contenders.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(
        outcomes
            .iter()
            .filter(|r| matches!(r, Response::PlanAccepted { .. }))
            .count(),
        1
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|r| matches!(r,Response::Error{error} if error == "stale plan head"))
            .count(),
        1
    );
    let db = rusqlite::Connection::open(config.storage.join("canonical.sqlite")).unwrap();
    assert_eq!(published(&db), 2);
    let accepted_count: u64 = db
        .query_row("SELECT count(*) FROM plan_decision", [], |row| row.get(0))
        .unwrap();
    assert_eq!(accepted_count, 1);
    assert_eq!(paused_projection.progress().checkpoint, 0);
    assert!(
        matches!(exchange(&address, READER, &Request::Progress), Response::Progress { frontiers, .. } if frontiers.get("origin") == Some(&2))
    );
    drop(db);
    drop(paused_projection);
    drop(projection);
    let winning = outcomes
        .into_iter()
        .find(|r| matches!(r, Response::PlanAccepted { .. }))
        .unwrap();
    let first_head = head(&result(winning));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_address = listener.local_addr().unwrap().to_string();
    let target = address.clone();
    let (sent, received) = mpsc::sync_channel(1);
    let proxy = thread::spawn(move || {
        let (mut client, _) = listener.accept().unwrap();
        let mut server = TcpStream::connect(target).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        for forward in [true, false, true, true] {
            let bytes = if forward {
                canonical::read_frame(&mut client, deadline).unwrap()
            } else {
                canonical::read_frame(&mut server, deadline).unwrap()
            };
            if forward {
                canonical::write_frame(&mut server, &bytes, deadline).unwrap();
            } else {
                canonical::write_frame(&mut client, &bytes, deadline).unwrap();
            }
        }
        let response = canonical::read_frame(&mut server, deadline).unwrap();
        sent.send(response).unwrap();
    });
    let lost_cmd = command(&authority, "lost", Some(first_head), 1, &a);
    let lost = canonical::exchange(
        &proxy_address,
        WRITER,
        &Request::AcceptPlan {
            body: lost_cmd.clone(),
        },
        Instant::now() + Duration::from_secs(10),
    );
    assert!(lost.is_err());
    let raw_response = received.recv_timeout(Duration::from_secs(10)).unwrap();
    proxy.join().unwrap();
    let saved = result(serde_json::from_slice(&raw_response).unwrap());
    let saved_head = head(&saved);
    let newer = result(accept(
        &address,
        WRITER,
        &command(&authority, "newer", Some(saved_head), 2, &b),
    ));
    let newest_head = head(&newer);
    assert!(newest_head > saved_head);
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
    let (address, stop, server) = start(&config);
    assert_eq!(result(accept(&address, WRITER, &lost_cmd)), saved);
    // A different SQLite connection commits substitutions after the server
    // opened. Exact retry must recheck the durable fence and full policy.
    let policy_db = rusqlite::Connection::open(config.storage.join("canonical.sqlite")).unwrap();
    policy_db
        .execute(
            "UPDATE meta SET value='substituted' WHERE key='authority'",
            [],
        )
        .unwrap();
    assert!(
        matches!(accept(&address, WRITER, &lost_cmd), Response::Error { error } if error == "canonical authority mismatch")
    );
    policy_db
        .execute(
            "UPDATE meta SET value=?1 WHERE key='authority'",
            [&authority],
        )
        .unwrap();
    for (field, bad, original) in [
        ("owner", "other", "owner"),
        ("origin", "other-origin", "origin"),
        ("producer", "other-producer", "worker"),
    ] {
        let sql = format!("UPDATE plan_scope SET {field}=?1 WHERE scope='plan'");
        policy_db.execute(&sql, [bad]).unwrap();
        assert!(
            matches!(accept(&address, WRITER, &lost_cmd), Response::Error { .. }),
            "{field}"
        );
        policy_db.execute(&sql, [original]).unwrap();
        assert_eq!(
            result(accept(&address, WRITER, &lost_cmd)),
            saved,
            "{field}"
        );
    }
    // A second connection holds SQLite's write reservation with an uncommitted
    // policy change. The acceptance transaction cannot return a saved result.
    policy_db
        .execute_batch(
            "BEGIN IMMEDIATE; UPDATE plan_scope SET producer='other-producer' WHERE scope='plan';",
        )
        .unwrap();
    assert!(
        matches!(accept(&address, WRITER, &lost_cmd), Response::Error { error } if error.contains("database is locked"))
    );
    policy_db.execute_batch("COMMIT;").unwrap();
    assert!(matches!(
        accept(&address, WRITER, &lost_cmd),
        Response::Error { .. }
    ));
    policy_db
        .execute(
            "UPDATE plan_scope SET producer='worker' WHERE scope='plan'",
            [],
        )
        .unwrap();
    assert_eq!(result(accept(&address, WRITER, &lost_cmd)), saved);
    drop(policy_db);
    let mut altered: AcceptPlan = serde_json::from_str(&lost_cmd).unwrap();
    altered.proposal_raw = b.clone();
    altered.source_id = 2;
    assert!(
        matches!(accept(&address,WRITER,&serde_json::to_string(&altered).unwrap()),Response::Error{error} if error == "plan command conflict")
    );
    for (raw, id) in [(&a, 1_u64), (&b, 2)] {
        let observation = observation::decode_versioned(raw.as_bytes()).unwrap();
        assert!(
            matches!(exchange(&address,NODE,&Request::Lookup{origin:"origin".into(),identity:observation.identity().clone()}),Response::Found{row:Some(row)} if row.source_id==id)
        );
    }
    let db = rusqlite::Connection::open(config.storage.join("canonical.sqlite")).unwrap();
    let count: u64 = db
        .query_row("SELECT count(*) FROM plan_decision", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 3);
    let head: i64 = db
        .query_row("SELECT head FROM plan_scope WHERE scope='plan'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(head, newest_head);
    db.execute_batch("WITH RECURSIVE n(i) AS (VALUES(4) UNION ALL SELECT i+1 FROM n WHERE i<4096) INSERT INTO plan_decision(id,scope,writer,command_id,request_hash,previous_head,proposal_id,result) SELECT i,'plan','owner',printf('filler-%d',i),'hash',NULL,'proposal','{}' FROM n;").unwrap();
    drop(db);
    assert!(
        matches!(accept(&address, WRITER, &command(&authority, "full", Some(newest_head), 1, &a)), Response::Error { error } if error == "plan decision capacity exhausted")
    );
    assert_eq!(result(accept(&address, WRITER, &lost_cmd)), saved);
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
}

#[test]
fn segment_tickets_bind_real_reader_and_verified_resume() {
    use std::os::unix::fs::MetadataExt;
    let scratch = std::env::var_os("TMPDIR").unwrap();
    let root = tempfile::tempdir_in(scratch).unwrap();
    let config = config(root.path());
    let server = Server::open(config.clone()).unwrap();
    let raw = proposal(1, 'a');
    server
        .ledger
        .lock()
        .unwrap()
        .ingest(
            "origin",
            &[ForwardRecord {
                source_id: 1,
                raw: raw.clone(),
            }],
        )
        .unwrap();
    server
        .projection
        .lock()
        .unwrap()
        .apply(&[canonical::CanonicalRow {
            canonical_id: 1,
            origin: "origin".into(),
            source_id: 1,
            raw,
        }])
        .unwrap();
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(config.projection.join("manifest.json")).unwrap())
            .unwrap();
    let segment = &manifest["manifest"]["segments"][0];
    let digest = segment["digest"].as_str().unwrap().to_owned();
    let segment_path = config.projection.join(segment["file"].as_str().unwrap());
    let bytes = fs::read(&segment_path).unwrap();
    let initial = fs::metadata(&segment_path).unwrap();
    let unchanged = || {
        let current = fs::metadata(&segment_path).unwrap();
        assert_eq!(
            (current.dev(), current.ino()),
            (initial.dev(), initial.ino())
        );
        assert_eq!(fs::read(&segment_path).unwrap(), bytes);
    };
    let address = server.address();
    let stop = server.stop_handle();
    let task = thread::spawn(move || server.serve().unwrap());
    let authority = match exchange(&address, READER, &Request::Progress) {
        Response::Progress { authority, .. } => authority,
        other => panic!("{other:?}"),
    };
    let issue = |origin: &str| Request::IssueSegmentTicket {
        version: 1,
        authority: authority.clone(),
        origin: origin.into(),
        digest: digest.clone(),
        start: 0,
        end: bytes.len() as u64,
    };
    assert!(matches!(
        exchange(&address, NODE, &issue("origin")),
        Response::Error { .. }
    ));
    assert!(matches!(
        exchange(&address, READER, &issue("unknown")),
        Response::Error { .. }
    ));
    let ticket = match exchange(&address, READER, &issue("origin")) {
        Response::SegmentTicket { ticket } => ticket,
        other => panic!("{other:?}"),
    };
    let split = bytes.len().min(100);
    let read =
        |ticket: canonical::SegmentTicket, offset: u64, length: u32| Request::ReadSegmentChunk {
            ticket,
            offset,
            length,
        };
    let first = exchange(&address, READER, &read(ticket.clone(), 0, split as u32));
    assert!(matches!(first, Response::SegmentChunk { offset: 0, bytes: b } if b == bytes[..split]));
    if split < bytes.len() {
        let len = (bytes.len() - split).min(100);
        let resumed = exchange(
            &address,
            READER,
            &read(ticket.clone(), split as u64, len as u32),
        );
        assert!(
            matches!(resumed, Response::SegmentChunk { offset, bytes: b } if offset == split as u64 && b == bytes[split..split + len])
        );
    }
    unchanged();
    let mut tampered = ticket.clone();
    tampered.digest = "b".repeat(64);
    assert!(matches!(
        exchange(&address, READER, &read(tampered, 0, 1)),
        Response::Error { .. }
    ));
    assert!(matches!(
        exchange(
            &address,
            READER,
            &read(ticket.clone(), bytes.len() as u64, 1)
        ),
        Response::Error { .. }
    ));
    assert!(matches!(
        exchange(&address, NODE, &read(ticket.clone(), 0, 1)),
        Response::Error { .. }
    ));
    stop.store(true, Ordering::SeqCst);
    task.join().unwrap();
    let (address, stop, task) = start(&config);
    assert!(matches!(
        exchange(&address, READER, &read(ticket, 0, 1)),
        Response::Error { .. }
    ));
    unchanged();
    let fresh_ticket = match exchange(&address, READER, &issue("origin")) {
        Response::SegmentTicket { ticket } => ticket,
        other => panic!("{other:?}"),
    };
    fs::remove_file(&segment_path).unwrap();
    assert!(matches!(
        exchange(&address, READER, &read(fresh_ticket, 0, 1)),
        Response::Error { error } if error == "projection segment unavailable"
    ));
    stop.store(true, Ordering::SeqCst);
    task.join().unwrap();
}

#[test]
fn cursor_routes_fence_configured_and_durable_policy_after_restart() {
    use canonical::PlanPageRequest;
    let scratch = std::env::var_os("TMPDIR").map(PathBuf::from).unwrap();
    let root = tempfile::tempdir_in(scratch).unwrap();
    let mut config = config(root.path());
    let (address, stop, server) = start(&config);
    let authority = match exchange(&address, READER, &Request::Progress) {
        Response::Progress { authority, .. } => authority,
        other => panic!("{other:?}"),
    };
    let raw = proposal(1, 'a');
    assert!(matches!(
        exchange(
            &address,
            NODE,
            &Request::Ingest {
                origin: "origin".into(),
                records: vec![ForwardRecord {
                    source_id: 1,
                    raw: raw.clone()
                }]
            }
        ),
        Response::Committed { .. }
    ));
    let saved = result(accept(
        &address,
        WRITER,
        &command(&authority, "one", None, 1, &raw),
    ));
    let second = result(accept(
        &address,
        WRITER,
        &command(&authority, "two", Some(head(&saved)), 1, &raw),
    ));
    let scope = PlanScope("plan".into());
    let make_page = |scope: PlanScope, cursor: Option<String>| Request::PlanPage {
        request: PlanPageRequest {
            scope,
            cursor,
            limit: 1,
            ttl_secs: 900,
        },
    };
    let token = match exchange(&address, WRITER, &make_page(scope.clone(), None)) {
        Response::PlanPage { page } => page.next_cursor.unwrap(),
        other => panic!("{other:?}"),
    };
    let subscription = match exchange(
        &address,
        WRITER,
        &Request::SubscribePlan {
            scope: scope.clone(),
        },
    ) {
        Response::PlanSubscribed { subscription, .. } => subscription,
        other => panic!("{other:?}"),
    };
    let routes = || {
        [
            make_page(scope.clone(), Some(token.clone())),
            Request::SubscribePlan {
                scope: scope.clone(),
            },
            Request::PollPlanHint {
                scope: scope.clone(),
                subscription: subscription.clone(),
            },
            Request::RevokePlanCursors {
                scope: scope.clone(),
            },
        ]
    };
    let db = rusqlite::Connection::open(config.storage.join("canonical.sqlite")).unwrap();
    for (field, bad, original) in [
        ("owner", "other", "owner"),
        ("origin", "changed", "origin"),
        ("producer", "changed", "worker"),
    ] {
        let sql = format!("UPDATE plan_scope SET {field}=?1 WHERE scope='plan'");
        db.execute(&sql, [bad]).unwrap();
        for request in routes() {
            assert!(
                matches!(exchange(&address, WRITER, &request), Response::Error { .. }),
                "{field}: {request:?}"
            );
        }
        db.execute(&sql, [original]).unwrap();
    }
    db.execute("UPDATE meta SET value='changed' WHERE key='authority'", [])
        .unwrap();
    for request in routes() {
        assert!(
            matches!(exchange(&address, WRITER, &request), Response::Error { .. }),
            "authority: {request:?}"
        );
    }
    db.execute(
        "UPDATE meta SET value=?1 WHERE key='authority'",
        [&authority],
    )
    .unwrap();
    assert!(matches!(
        exchange(
            &address,
            WRITER,
            &make_page(scope.clone(), Some(token.clone()))
        ),
        Response::PlanPage { .. }
    ));
    assert_eq!(
        result(accept(
            &address,
            WRITER,
            &command(&authority, "two", Some(head(&saved)), 1, &raw)
        )),
        second
    );
    drop(db);
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
    config.decision_writers[0].scope = "next".into();
    let (address, stop, server) = start(&config);
    for request in routes() {
        assert!(
            matches!(exchange(&address, WRITER, &request), Response::Error { .. }),
            "reassigned: {request:?}"
        );
    }
    assert!(matches!(
        exchange(&address, WRITER, &make_page(PlanScope("next".into()), None)),
        Response::PlanPage { .. }
    ));
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
}

#[test]
fn first_cursor_page_detects_missing_chain_and_allows_sparse_scopes() {
    use canonical::{PlanCursorFailure, PlanPageRequest};
    let scratch = std::env::var_os("TMPDIR").map(PathBuf::from).unwrap();
    let root = tempfile::tempdir_in(scratch).unwrap();
    let config = config(root.path());
    let (address, stop, server) = start(&config);
    let authority = match exchange(&address, READER, &Request::Progress) {
        Response::Progress { authority, .. } => authority,
        other => panic!("{other:?}"),
    };
    let page = |scope: &str| Request::PlanPage {
        request: PlanPageRequest {
            scope: PlanScope(scope.into()),
            cursor: None,
            limit: 64,
            ttl_secs: 900,
        },
    };
    assert!(
        matches!(exchange(&address, OTHER, &page("other")), Response::PlanPage { page } if page.decisions.is_empty())
    );
    let raw = proposal(1, 'a');
    let other_raw = proposal(2, 'b').replace("\\\"plan\\\"", "\\\"other\\\"");
    assert_ne!(other_raw, proposal(2, 'b'));
    assert!(matches!(
        exchange(
            &address,
            NODE,
            &Request::Ingest {
                origin: "origin".into(),
                records: vec![
                    ForwardRecord {
                        source_id: 1,
                        raw: raw.clone()
                    },
                    ForwardRecord {
                        source_id: 2,
                        raw: other_raw.clone()
                    }
                ]
            }
        ),
        Response::Committed { through: 2, .. }
    ));
    let one = result(accept(
        &address,
        WRITER,
        &command(&authority, "chain-one", None, 1, &raw),
    ));
    let mut other: AcceptPlan =
        serde_json::from_str(&command(&authority, "other-one", None, 2, &other_raw)).unwrap();
    other.scope = PlanScope("other".into());
    let _other = result(accept(
        &address,
        OTHER,
        &serde_json::to_string(&other).unwrap(),
    ));
    let two = result(accept(
        &address,
        WRITER,
        &command(&authority, "chain-two", Some(head(&one)), 1, &raw),
    ));
    let three = result(accept(
        &address,
        WRITER,
        &command(&authority, "chain-three", Some(head(&two)), 1, &raw),
    ));
    let ids = [head(&one), head(&two), head(&three)];
    assert!(ids[1] > ids[0] + 1);
    assert!(
        matches!(exchange(&address, WRITER, &page("plan")), Response::PlanPage { page } if page.decisions.len() == 3)
    );
    assert!(
        matches!(exchange(&address, OTHER, &page("other")), Response::PlanPage { page } if page.decisions.len() == 1)
    );
    let db = rusqlite::Connection::open(config.storage.join("canonical.sqlite")).unwrap();
    db.execute_batch("CREATE TEMP TABLE saved_decisions AS SELECT * FROM plan_decision;")
        .unwrap();
    for id in ids {
        db.execute("DELETE FROM plan_decision WHERE id=?1", [id])
            .unwrap();
        assert!(
            matches!(
                exchange(&address, WRITER, &page("plan")),
                Response::PlanCursorFailure {
                    reason: PlanCursorFailure::Gap
                }
            ),
            "missing {id}"
        );
        assert!(
            matches!(exchange(&address, OTHER, &page("other")), Response::PlanPage { page } if page.decisions.len() == 1)
        );
        db.execute(
            "INSERT INTO plan_decision SELECT * FROM saved_decisions WHERE id=?1",
            [id],
        )
        .unwrap();
    }
    assert!(
        matches!(exchange(&address, WRITER, &page("plan")), Response::PlanPage { page } if page.decisions.len() == 3)
    );
    drop(db);
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
}

#[test]
fn scoped_cursor_survives_restart_and_hints_coalesce() {
    use canonical::{PlanCursorFailure as Failure, PlanPageRequest};
    let scratch = std::env::var_os("TMPDIR").map(PathBuf::from).unwrap();
    let root = tempfile::tempdir_in(scratch).unwrap();
    let config = config(root.path());
    let ObservedServer {
        address,
        stop,
        task: server,
        reads,
        ledger,
    } = start_observed(&config);
    let authority = match exchange(&address, READER, &Request::Progress) {
        Response::Progress { authority, .. } => authority,
        other => panic!("{other:?}"),
    };
    let a = proposal(1, 'a');
    assert!(matches!(
        exchange(
            &address,
            NODE,
            &Request::Ingest {
                origin: "origin".into(),
                records: vec![ForwardRecord {
                    source_id: 1,
                    raw: a.clone()
                }]
            }
        ),
        Response::Committed { .. }
    ));
    let scope = PlanScope("plan".into());
    let subscribe = Request::SubscribePlan {
        scope: scope.clone(),
    };
    for credential in [READER, NODE, OTHER] {
        assert!(matches!(
            exchange(&address, credential, &subscribe),
            Response::Error { .. }
        ));
    }
    // Block registration at the hint mutex after it has captured the frontier.
    // The following real acceptance must wait for that registration, so its
    // signal cannot pass between frontier capture and subscription insertion.
    let hints = reads.plan_hints.lock().unwrap();
    let sub_addr = address.clone();
    let sub_scope = scope.clone();
    let subscribing = thread::spawn(move || {
        exchange(
            &sub_addr,
            WRITER,
            &Request::SubscribePlan { scope: sub_scope },
        )
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if ledger.try_lock().is_err() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "subscription did not acquire ledger"
        );
        thread::sleep(Duration::from_millis(2));
    }
    let accept_addr = address.clone();
    let accept_cmd = command(&authority, "cursor-race", None, 1, &a);
    let (done_tx, done_rx) = mpsc::channel();
    let accepting = thread::spawn(move || {
        let response = accept(&accept_addr, WRITER, &accept_cmd);
        done_tx.send(response).unwrap();
    });
    assert!(
        done_rx.recv_timeout(Duration::from_millis(100)).is_err(),
        "commit crossed registration"
    );
    drop(hints);
    let subscription = match subscribing.join().unwrap() {
        Response::PlanSubscribed {
            subscription,
            frontier,
        } => {
            assert_eq!(frontier, 0);
            subscription
        }
        other => panic!("{other:?}"),
    };
    let race = result(done_rx.recv_timeout(Duration::from_secs(5)).unwrap());
    accepting.join().unwrap();
    let mut head_id = Some(head(&race));
    for id in 0..2 {
        let accepted = result(accept(
            &address,
            WRITER,
            &command(&authority, &format!("cursor-{id}"), head_id, 1, &a),
        ));
        head_id = Some(head(&accepted));
    }
    let poll = || Request::PollPlanHint {
        scope: scope.clone(),
        subscription: subscription.clone(),
    };
    assert!(matches!(
        exchange(&address, WRITER, &poll()),
        Response::PlanHint { pending: true }
    ));
    assert!(matches!(
        exchange(&address, WRITER, &poll()),
        Response::PlanHint { pending: false }
    ));
    let page = |cursor| Request::PlanPage {
        request: PlanPageRequest {
            scope: scope.clone(),
            cursor,
            limit: 1,
            ttl_secs: 900,
        },
    };
    let (first, token, frontier) = match exchange(&address, WRITER, &page(None)) {
        Response::PlanPage { page } => {
            assert_eq!(page.decisions.len(), 1);
            (
                page.decisions[0].head,
                page.next_cursor.unwrap(),
                page.frontier,
            )
        }
        other => panic!("{other:?}"),
    };
    assert!(matches!(
        exchange(&address, OTHER, &page(Some(token.clone()))),
        Response::Error { .. }
    ));
    let changed = result(accept(
        &address,
        WRITER,
        &command(&authority, "after-frontier", head_id, 1, &a),
    ));
    assert!(head(&changed) > frontier);
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
    drop(ledger);
    drop(reads);
    let (address, stop, server) = start(&config);
    assert!(matches!(
        exchange(&address, WRITER, &poll()),
        Response::PlanCursorFailure {
            reason: Failure::Revoked
        }
    ));
    let second = match exchange(&address, WRITER, &page(Some(token.clone()))) {
        Response::PlanPage { page } => {
            assert_eq!(page.frontier, frontier);
            assert!(page.decisions[0].head > first);
            page.next_cursor.unwrap()
        }
        other => panic!("{other:?}"),
    };
    assert!(
        matches!(exchange(&address,WRITER,&page(Some(second))),Response::PlanPage{page} if page.decisions.len()==1 && page.next_cursor.is_none() && page.decisions[0].head==frontier)
    );
    let db = rusqlite::Connection::open(config.storage.join("canonical.sqlite")).unwrap();
    let key: String = db
        .query_row(
            "SELECT value FROM meta WHERE key='plan_cursor_key'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let expired = crate::plan_cursor::encode(
        &crate::plan_cursor::Cursor {
            epoch: 0,
            frontier,
            count: 3,
            last: first,
            expires: 0,
        },
        &key,
        &authority,
        "owner",
        "plan",
    )
    .unwrap();
    assert!(matches!(
        exchange(&address, WRITER, &page(Some(expired))),
        Response::PlanCursorFailure {
            reason: Failure::Expired
        }
    ));
    let mut tampered = token.clone();
    tampered.push('0');
    assert!(matches!(
        exchange(&address, WRITER, &page(Some(tampered))),
        Response::PlanCursorFailure {
            reason: Failure::Invalid
        }
    ));
    for _ in 0..32 {
        assert!(matches!(
            exchange(&address, WRITER, &subscribe),
            Response::PlanSubscribed { .. }
        ));
    }
    assert!(matches!(
        exchange(&address, WRITER, &subscribe),
        Response::PlanCursorFailure {
            reason: Failure::Capacity
        }
    ));
    db.execute("DELETE FROM plan_decision WHERE id=?1", [frontier])
        .unwrap();
    assert!(matches!(
        exchange(&address, WRITER, &page(Some(token.clone()))),
        Response::PlanCursorFailure {
            reason: Failure::Gap
        }
    ));
    assert!(matches!(
        exchange(
            &address,
            WRITER,
            &Request::RevokePlanCursors {
                scope: scope.clone()
            }
        ),
        Response::PlanCursorsRevoked
    ));
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
    drop(db);
    let (address, stop, server) = start(&config);
    assert!(matches!(
        exchange(&address, WRITER, &page(Some(token))),
        Response::PlanCursorFailure {
            reason: Failure::Revoked
        }
    ));
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
}

fn issuer_snapshot_definition() -> fabric_evidence::durable_snapshot::Definition {
    use fabric_evidence::evidence_manifest::{
        DigestAlgorithm, DigestClaim, DigestRepresentation, ImmutableReference,
    };
    let reference = |id: &str, digit: &str| ImmutableReference {
        id: id.into(),
        digest: DigestClaim {
            algorithm: DigestAlgorithm::Sha256,
            representation: DigestRepresentation::ExactBytes,
            hex: digit.repeat(64),
        },
    };
    fabric_evidence::durable_snapshot::Definition {
        evaluator: reference("snapshot-evaluator-v1", "a"),
        configuration: reference("snapshot-configuration-v1", "b"),
        unit: "count".into(),
        aggregation: fabric_evidence::snapshot::Aggregation::Count,
    }
}

#[test]
fn canonical_admission_overload_refuses_without_advancing_custody() {
    let root = tempfile::tempdir().unwrap();
    let running = start_observed(&config(root.path()));
    let first = proposal(1, 'a');
    let second = proposal(2, 'b');
    let ingest = |source_id, raw: &str| Request::Ingest {
        origin: "origin".into(),
        records: vec![ForwardRecord {
            source_id,
            raw: raw.into(),
        }],
    };
    let read = |through| Request::Read {
        origin: "origin".into(),
        after: 0,
        through,
        limit: 2,
    };
    assert!(matches!(
        exchange(&running.address, NODE, &ingest(1, &first)),
        Response::Committed { through: 1, .. }
    ));

    // An explicit held storage permit makes overload deterministic. Both
    // callers use ordinary authenticated routes and the product deadline.
    let held = running.reads.admission.lock();
    for request in [&read(1), &ingest(2, &second)] {
        assert!(matches!(
            exchange(&running.address, NODE, request),
            Response::Error { error } if error == "canonical storage admission deadline"
        ));
    }
    drop(held);

    assert!(matches!(
        exchange(&running.address, NODE, &read(2)),
        Response::Error { error } if error == "requested canonical read fence unavailable"
    ));
    let Response::Rows { rows } = exchange(&running.address, NODE, &read(1)) else {
        panic!("committed prefix unavailable after releasing admission");
    };
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].source_id, rows[0].raw.as_str()),
        (1, first.as_str())
    );
    assert!(matches!(
        exchange(&running.address, NODE, &ingest(2, &second)),
        Response::Committed { through: 2, .. }
    ));
    let Response::Rows { rows } = exchange(&running.address, NODE, &read(2)) else {
        panic!("recovered records unavailable");
    };
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (rows[0].source_id, rows[0].raw.as_str()),
        (1, first.as_str())
    );
    assert_eq!(
        (rows[1].source_id, rows[1].raw.as_str()),
        (2, second.as_str())
    );
    running.stop.store(true, Ordering::Release);
    running.task.join().unwrap();
}

#[test]
fn alert_inbox_native_cursor_is_scoped_and_freezes_frontier() {
    use crate::alert_inbox::{AlertInboxConfig, AlertReaderGrant};
    use crate::alert_journal::{AlertJournal, Provision};
    use fabric_alert::{Direction, Evaluation, Rule, Sample};
    let root = tempfile::tempdir_in(std::env::var_os("TMPDIR").expect("disk TMPDIR")).unwrap();
    let mut config = config(root.path());
    let cli = std::env::var_os("FABRIC_ALERT_INBOX_CLI_TEST_BIN");
    let initial = Server::open(config.clone()).unwrap();
    let authority = initial.reads.authority.clone();
    drop(initial);
    let provision = Provision {
        version: 1,
        authority: authority.clone(),
        scope: "alerts".into(),
        capacity: 8,
        rule: Rule {
            rule_id: [1; 16],
            instance_id: [2; 16],
            revision: 1,
            profile: [3; 32],
            source: [4; 32],
            direction: Direction::Above,
            trigger: 10,
            recovery: 5,
            firing_hold: 2,
            recovery_hold: 2,
        },
    };
    let path = root.path().join("alert-journal");
    let journal = Arc::new(Mutex::new(
        AlertJournal::open(&path, provision.clone()).unwrap(),
    ));
    let input = |n| Evaluation {
        profile: [3; 32],
        source: [4; 32],
        frontier: n,
        time: n,
        sample: Sample::Covered {
            value: 11,
            evidence: [5; 32],
            coverage_start: 0,
            coverage_end: n,
        },
    };
    for n in 0..2 {
        journal
            .lock()
            .unwrap()
            .apply(&authority, "alerts", &format!("event-{n}"), n, input(n + 1))
            .unwrap();
    }
    let grant = |principal: &str, credential: &str| {
        let file = root.path().join(principal);
        fs::write(&file, credential).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        AlertReaderGrant {
            principal: principal.into(),
            provision_id: "journal-1".into(),
            credential_file: file,
        }
    };
    let grants = vec![
        grant("alice", "alice-alert-secret-for-test"),
        grant("bob", "bob-alert-secret-for-test"),
    ];
    assert!(matches!(
        Server::open_with_alert_inbox(
            config.clone(),
            AlertInboxConfig {
                provision_id: "different-journal".into(),
                journal: journal.clone(),
                grants: grants.clone(),
            },
        ),
        Err(error) if error == "invalid alert inbox grant"
    ));
    let server = Server::open_with_alert_inbox(
        config.clone(),
        AlertInboxConfig {
            provision_id: "journal-1".into(),
            journal: journal.clone(),
            grants: grants.clone(),
        },
    )
    .unwrap();
    let address = server.address();
    if cli.is_some() {
        // Keep the address unchanged across SQLite owner restart.
        config.listen = address.clone();
    }
    let stop = server.stop_handle();
    let task = thread::spawn(move || server.serve().unwrap());
    let checkpoint_dir = root.path().join("cli-checkpoint");
    fs::create_dir(&checkpoint_dir).unwrap();
    fs::set_permissions(&checkpoint_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let checkpoint_path = checkpoint_dir.join("position");
    let cli_command = |endpoint: &str, credential: &str, expected: &str, format: &str| {
        let binary = cli.as_ref().expect("guard supplied exact CLI executable");
        assert!(Path::new(binary).is_absolute());
        let mut command = std::process::Command::new(binary);
        command
            .arg(format)
            .args(["alert-inbox", "--endpoint", endpoint, "--credential-file"])
            .arg(root.path().join(credential))
            .args([
                "--expected-authority",
                &authority,
                "--expected-provision",
                expected,
            ])
            .arg("--checkpoint")
            .arg(&checkpoint_path)
            .args(["--limit", "1"]);
        command
    };
    let run_page = |endpoint: &str, ordinal: u64| {
        let output = cli_command(endpoint, "alice", "journal-1", "--json")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let entries = parsed["entries"].as_array().unwrap();
        assert_eq!(entries.len(), usize::from(ordinal != 0));
        if ordinal != 0 {
            assert_eq!(entries[0]["ordinal"], ordinal);
        }
        parsed
    };
    if cli.is_some() {
        for (credential, provision, format) in [
            ("reader", "journal-1", "--json"),
            ("alice", "different-journal", "--json"),
            ("alice", "journal-1", "--table"),
        ] {
            let output = cli_command(&address, credential, provision, format)
                .output()
                .unwrap();
            assert!(!output.status.success() && output.stdout.is_empty());
            assert!(!checkpoint_path.exists());
        }
        assert_eq!(run_page(&address, 1)["more"], true);
        let retained = fs::read(&checkpoint_path).unwrap();
        let changed_principal = cli_command(&address, "bob", "journal-1", "--json")
            .output()
            .unwrap();
        assert!(!changed_principal.status.success() && changed_principal.stdout.is_empty());
        assert!(String::from_utf8_lossy(&changed_principal.stderr).contains("identity mismatch"));
        assert_eq!(fs::read(&checkpoint_path).unwrap(), retained);
        let full = fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .unwrap();
        let cannot_write = cli_command(&address, "alice", "journal-1", "--json")
            .stdout(full)
            .output()
            .unwrap();
        assert!(!cannot_write.status.success());
        assert!(String::from_utf8_lossy(&cannot_write.stderr).contains("output failed"));
        assert_eq!(fs::read(&checkpoint_path).unwrap(), retained);
    }
    assert!(
        matches!(exchange(&address, "alice-alert-secret-for-test", &Request::AlertInboxPageBound { limit: 1 }),
        Response::AlertInboxPageBound { version: 1, authority: ref found_authority, ref principal, provision: ref found_provision, through: 2, ref entries, .. }
        if found_authority == &authority && principal == "alice" && found_provision == "journal-1" && entries.len() == 1)
    );
    for credential in [READER, NODE, WRITER] {
        assert!(matches!(
            exchange(
                &address,
                credential,
                &Request::AlertInboxPageBound { limit: 1 }
            ),
            Response::Error { .. }
        ));
    }
    let request = |cursor| Request::AlertInboxPage {
        version: 1,
        limit: 1,
        cursor,
    };
    let (first_id, cursor) = match exchange(&address, "alice-alert-secret-for-test", &request(None))
    {
        Response::AlertInboxPage {
            through: 2,
            entries,
            next_cursor: Some(cursor),
            ..
        } => {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].ordinal, 1);
            assert_eq!(entries[0].source_frontier, 1);
            assert_eq!(entries[0].evidence_reference, Some([5; 32]));
            (entries[0].event_id.clone(), cursor)
        }
        other => panic!("unexpected {other:?}"),
    };
    journal
        .lock()
        .unwrap()
        .apply(&authority, "alerts", "event-2", 2, input(3))
        .unwrap();
    for credential in [READER, NODE, WRITER, "bob-alert-secret-for-test"] {
        assert!(matches!(
            exchange(&address, credential, &request(Some(cursor.clone()))),
            Response::Error { .. }
        ));
    }
    let mut tampered = cursor.clone();
    tampered.push('0');
    assert!(matches!(
        exchange(
            &address,
            "alice-alert-secret-for-test",
            &request(Some(tampered))
        ),
        Response::Error { .. }
    ));
    assert!(matches!(
        exchange(&address, "alice-alert-secret-for-test", &Request::Progress),
        Response::Error { .. }
    ));
    let (second_id, checkpoint) = match exchange(
        &address,
        "alice-alert-secret-for-test",
        &request(Some(cursor.clone())),
    ) {
        Response::AlertInboxPage {
            through: 2,
            entries,
            next_cursor: None,
            ..
        } => {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].ordinal, 2);
            (
                entries[0].event_id.clone(),
                canonical::AlertInboxCheckpoint {
                    ordinal: entries[0].ordinal,
                    event_id: entries[0].event_id.clone(),
                    receipt_sha256: entries[0].receipt_sha256,
                },
            )
        }
        other => panic!("unexpected {other:?}"),
    };
    assert_ne!(first_id, second_id);
    stop.store(true, Ordering::SeqCst);
    task.join().unwrap();
    drop(journal);
    let journal = Arc::new(Mutex::new(AlertJournal::open(&path, provision).unwrap()));
    let local = journal
        .lock()
        .unwrap()
        .read_inbox_page(&authority, "alerts", None, 4)
        .unwrap();
    assert_eq!(local.through, 3);
    assert_eq!(local.entries[0].event.receipt.event_id, first_id);
    assert_eq!(local.entries[1].event.receipt.event_id, second_id);
    // A checkpoint from another provision, even under the same server authority,
    // must not be accepted as an anchor for this journal.
    let mut foreign_provision = journal.lock().unwrap().provision().clone();
    foreign_provision.scope = "foreign-alerts".into();
    let mut foreign =
        AlertJournal::open(&root.path().join("foreign-journal"), foreign_provision).unwrap();
    for n in 0..2 {
        foreign
            .apply(
                &authority,
                "foreign-alerts",
                &format!("foreign-{n}"),
                n,
                input(n + 1),
            )
            .unwrap();
    }
    let foreign_page = foreign
        .read_page(&authority, "foreign-alerts", None, 2)
        .unwrap();
    let foreign_entry = &foreign_page.entries[1];
    let foreign_checkpoint = canonical::AlertInboxCheckpoint {
        ordinal: foreign_entry.receipt.version,
        event_id: foreign_entry.receipt.event_id.clone(),
        receipt_sha256: foreign_entry.receipt_sha256,
    };
    drop(foreign);
    let server = Server::open_with_alert_inbox(
        config,
        AlertInboxConfig {
            provision_id: "journal-1".into(),
            journal,
            grants,
        },
    )
    .unwrap();
    let address = server.address();
    let stop = server.stop_handle();
    let task = thread::spawn(move || server.serve().unwrap());
    assert!(matches!(
        exchange(
            &address,
            "alice-alert-secret-for-test",
            &request(Some(cursor))
        ),
        Response::Error { .. }
    ));
    let resume = |checkpoint| Request::AlertInboxResume {
        version: 1,
        limit: 1,
        checkpoint,
    };
    let mut bad_digest = checkpoint.clone();
    bad_digest.receipt_sha256[0] ^= 1;
    let mut bad_event = checkpoint.clone();
    bad_event.event_id.push('x');
    let mut absent = checkpoint.clone();
    absent.ordinal = 4;
    for bad in [bad_digest, bad_event, absent, foreign_checkpoint] {
        assert!(matches!(
            exchange(&address, "alice-alert-secret-for-test", &resume(bad)),
            Response::AlertInboxResumeGap
        ));
    }
    for credential in [READER, NODE, WRITER] {
        assert!(matches!(
            exchange(&address, credential, &resume(checkpoint.clone())),
            Response::Error { .. }
        ));
    }
    assert!(
        matches!(exchange(&address, "alice-alert-secret-for-test", &Request::AlertInboxResumeBound { limit: 1, checkpoint: checkpoint.clone() }),
        Response::AlertInboxPageBound { version: 1, authority: ref found_authority, ref principal, provision: ref found_provision, through: 3, ref entries, .. }
        if found_authority == &authority && principal == "alice" && found_provision == "journal-1" && entries.len() == 1 && entries[0].ordinal == 3)
    );
    let latest = match exchange(&address, "alice-alert-secret-for-test", &resume(checkpoint)) {
        Response::AlertInboxPage {
            through: 3,
            entries,
            next_cursor: None,
            ..
        } => {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].ordinal, 3);
            assert_eq!(entries[0].event_id, local.entries[2].event.receipt.event_id);
            canonical::AlertInboxCheckpoint {
                ordinal: entries[0].ordinal,
                event_id: entries[0].event_id.clone(),
                receipt_sha256: entries[0].receipt_sha256,
            }
        }
        other => panic!("unexpected {other:?}"),
    };
    assert!(
        matches!(exchange(&address, "alice-alert-secret-for-test", &resume(latest)),
        Response::AlertInboxPage { through: 3, entries, next_cursor: None, .. } if entries.is_empty())
    );
    if cli.is_some() {
        let second = run_page(&address, 2);
        let third = run_page(&address, 3);
        assert_eq!(second["entries"][0]["event_id"], second_id);
        assert_eq!(
            third["entries"][0]["event_id"],
            local.entries[2].event.receipt.event_id
        );
        let retained = fs::read(&checkpoint_path).unwrap();
        assert_eq!(run_page(&address, 0)["more"], false);
        assert_eq!(fs::read(&checkpoint_path).unwrap(), retained);
        let retained_text = std::str::from_utf8(&retained).unwrap();
        let unavailable = retained_text.replacen("\"ordinal\":3", "\"ordinal\":9", 1);
        assert_ne!(unavailable, retained_text);
        fs::write(&checkpoint_path, unavailable.as_bytes()).unwrap();
        let output = cli_command(&address, "alice", "journal-1", "--json")
            .output()
            .unwrap();
        assert!(!output.status.success() && output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("resume gap"));
        assert_eq!(fs::read(&checkpoint_path).unwrap(), unavailable.as_bytes());
        println!("bound CLI checkpoint verified across local refusal and SQLite owner restart");
    }
    stop.store(true, Ordering::SeqCst);
    task.join().unwrap();
}

/// Guard supplies exact reviewed binaries; default workspace tests remain offline.
#[test]
#[ignore = "requires selected exact CLI and server executables in a collected unit"]
fn alert_inbox_real_serve_config_and_cli_process() {
    use crate::alert_journal::{AlertJournal, Provision};
    use fabric_alert::{Direction, Evaluation, Rule, Sample};
    use std::{
        io::Read as _,
        process::{Child, Command, Stdio},
    };
    let server_bin = std::env::var_os("FABRIC_ALERT_INBOX_SERVER_TEST_BIN");
    let cli_bin = std::env::var_os("FABRIC_ALERT_INBOX_CLI_TEST_BIN");
    let server_bin = PathBuf::from(server_bin.expect("both exact test binaries required"));
    let cli_bin = PathBuf::from(cli_bin.expect("both exact test binaries required"));
    for path in [&server_bin, &cli_bin] {
        assert!(
            path.is_absolute()
                && path.is_file()
                && fs::canonicalize(path).is_ok_and(|actual| actual == *path),
            "exact canonical executable path required"
        );
    }
    struct Guard(Child);
    impl Drop for Guard {
        fn drop(&mut self) {
            if matches!(self.0.try_wait(), Ok(None)) {
                let _ = self.0.kill();
            }
            let _ = self.0.wait();
        }
    }
    fn wait_exit(child: &mut Child, duration: Duration) -> std::process::ExitStatus {
        let until = Instant::now() + duration;
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < until, "fixture process deadline");
            thread::sleep(Duration::from_millis(20));
        }
    }
    fn quote(path: &Path) -> String {
        serde_json::to_string(path.to_str().unwrap()).unwrap()
    }
    fn bytes(n: u8, count: usize) -> String {
        vec![n.to_string(); count].join(",")
    }
    assert!(
        !std::env::var_os(fabric::self_telemetry::SOCKET_ENV).is_some_and(|v| !v.is_empty()),
        "fixture requires telemetry disabled"
    );
    let root = tempfile::tempdir_in(std::env::var_os("TMPDIR").expect("disk TMPDIR")).unwrap();
    let mut config = config(root.path());
    let reservation = TcpListener::bind("127.0.0.1:0").unwrap();
    config.listen = reservation.local_addr().unwrap().to_string();
    drop(reservation);
    let existing = Server::open(config.clone()).unwrap();
    let authority = existing.reads.authority.clone();
    drop(existing);
    let provision = Provision {
        version: 1,
        authority: authority.clone(),
        scope: "alerts".into(),
        capacity: 8,
        rule: Rule {
            rule_id: [1; 16],
            instance_id: [2; 16],
            revision: 1,
            profile: [3; 32],
            source: [4; 32],
            direction: Direction::Above,
            trigger: 10,
            recovery: 5,
            firing_hold: 2,
            recovery_hold: 2,
        },
    };
    let journal_path = root.path().join("journal");
    let mut journal = AlertJournal::open(&journal_path, provision).unwrap();
    let mut event_ids = Vec::new();
    for n in 1..=2 {
        let input = Evaluation {
            profile: [3; 32],
            source: [4; 32],
            frontier: n,
            time: n,
            sample: Sample::Covered {
                value: 11,
                evidence: [5; 32],
                coverage_start: 0,
                coverage_end: n,
            },
        };
        event_ids.push(
            journal
                .apply(&authority, "alerts", &format!("event-{n}"), n - 1, input)
                .unwrap()
                .event_id,
        );
    }
    drop(journal);
    let alert_credential = root.path().join("alert-reader");
    const ALERT_SECRET: &str = "separate-process-alert-reader-secret";
    fs::write(&alert_credential, ALERT_SECRET).unwrap();
    fs::set_permissions(&alert_credential, fs::Permissions::from_mode(0o600)).unwrap();
    let checkpoint_dir = root.path().join("checkpoint");
    fs::create_dir(&checkpoint_dir).unwrap();
    fs::set_permissions(&checkpoint_dir, fs::Permissions::from_mode(0o700)).unwrap();
    let checkpoint = checkpoint_dir.join("state");
    let mut common = format!(
        "version = 1\nlisten = {}\nstorage = {}\nprojection = {}\nquota_bytes = {}\nprojection_quota_bytes = {}\nreader_credential_file = {}\nmax_connections = {}\n",
        serde_json::to_string(&config.listen).unwrap(),
        quote(&config.storage),
        quote(&config.projection),
        config.quota_bytes,
        config.projection_quota_bytes,
        quote(&config.reader_credential_file),
        config.max_connections
    );
    for node in &config.nodes {
        common.push_str(&format!(
            "[[nodes]]\norigin = {}\ncredential_file = {}\n",
            serde_json::to_string(&node.origin).unwrap(),
            quote(&node.credential_file)
        ));
    }
    for writer in &config.decision_writers {
        common.push_str(&format!("[[decision_writers]]\nwriter = {}\nscope = {}\norigin = {}\nproducer = {}\ncredential_file = {}\n", serde_json::to_string(&writer.writer).unwrap(), serde_json::to_string(&writer.scope).unwrap(), serde_json::to_string(&writer.origin).unwrap(), serde_json::to_string(&writer.producer).unwrap(), quote(&writer.credential_file)));
    }
    let inbox = |path: &Path, principal: &str, credential: &Path| {
        format!(
            "[alert_inbox]\njournal_path = {}\nprovision_id = \"journal-1\"\n[alert_inbox.provision]\nversion = 1\nauthority = {}\nscope = \"alerts\"\ncapacity = 8\n[alert_inbox.provision.rule]\nrule_id = [{}]\ninstance_id = [{}]\nrevision = 1\nprofile = [{}]\nsource = [{}]\ndirection = \"Above\"\ntrigger = 10\nrecovery = 5\nfiring_hold = 2\nrecovery_hold = 2\n[[alert_inbox.readers]]\nprincipal = {}\ncredential_file = {}\n",
            quote(path),
            serde_json::to_string(&authority).unwrap(),
            bytes(1, 16),
            bytes(2, 16),
            bytes(3, 32),
            bytes(4, 32),
            serde_json::to_string(principal).unwrap(),
            quote(credential)
        )
    };
    let config_path = root.path().join("server.toml");
    let launch = |config_path: &Path, stderr| -> Guard {
        Guard(
            Command::new(&server_bin)
                .env_clear()
                .env("TMPDIR", root.path())
                .arg("serve")
                .arg(config_path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(stderr)
                .spawn()
                .unwrap(),
        )
    };
    let wait_ready = |child: &mut Guard, credential: &str, request: &Request| {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(
                child.0.try_wait().unwrap().is_none(),
                "server exited before readiness"
            );
            if let Ok(reply) = canonical::exchange(
                &config.listen,
                credential,
                request,
                Instant::now() + Duration::from_millis(300),
            ) {
                return reply;
            }
            assert!(Instant::now() < until, "server readiness deadline");
            thread::sleep(Duration::from_millis(25));
        }
    };
    // The omitted profile retains the ordinary listener and grants no alert credential.
    fs::write(&config_path, &common).unwrap();
    let mut normal = launch(&config_path, Stdio::null());
    assert!(matches!(
        wait_ready(&mut normal, READER, &Request::Progress),
        Response::Progress { .. }
    ));
    assert!(
        canonical::exchange(
            &config.listen,
            ALERT_SECRET,
            &Request::AlertInboxPageBound { limit: 1 },
            Instant::now() + Duration::from_secs(1)
        )
        .is_err()
    );
    drop(normal);
    fs::write(
        &config_path,
        format!(
            "{common}{}",
            inbox(&journal_path, "alice", &alert_credential)
        ),
    )
    .unwrap();
    let mut serving = launch(&config_path, Stdio::null());
    assert!(
        matches!(wait_ready(&mut serving, ALERT_SECRET, &Request::AlertInboxPageBound { limit: 1 }),
        Response::AlertInboxPageBound { authority: ref found_authority, ref provision, ref entries, .. } if found_authority == &authority && provision == "journal-1" && entries.len() == 1)
    );
    let run_cli = |index: usize| {
        let output_path = root.path().join(format!("cli-{index}.json"));
        let output = fs::File::create(&output_path).unwrap();
        let mut child = Guard(
            Command::new(&cli_bin)
                .env_clear()
                .env("TMPDIR", root.path())
                .arg("--json")
                .arg("alert-inbox")
                .args(["--endpoint", &config.listen, "--credential-file"])
                .arg(&alert_credential)
                .args([
                    "--expected-authority",
                    &authority,
                    "--expected-provision",
                    "journal-1",
                    "--checkpoint",
                ])
                .arg(&checkpoint)
                .args(["--limit", "1"])
                .stdin(Stdio::null())
                .stdout(Stdio::from(output))
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        assert!(wait_exit(&mut child.0, Duration::from_secs(10)).success());
        let value: serde_json::Value =
            serde_json::from_slice(&fs::read(output_path).unwrap()).unwrap();
        assert_eq!(
            value["entries"][0]["event_id"].as_str(),
            Some(event_ids[index].as_str())
        );
        assert_eq!(
            value["entries"][0]["ordinal"].as_u64(),
            Some(index as u64 + 1)
        );
    };
    run_cli(0);
    run_cli(1);
    if let Some(mcp_bin) = std::env::var_os("FABRIC_ALERT_INBOX_MCP_TEST_BIN") {
        use std::io::{BufRead, BufReader, Write as _};
        let mcp_bin = PathBuf::from(mcp_bin);
        assert!(
            mcp_bin.is_absolute()
                && mcp_bin.is_file()
                && fs::canonicalize(&mcp_bin).is_ok_and(|actual| actual == mcp_bin),
            "exact canonical MCP executable required"
        );
        let mut mcp = Guard(
            Command::new(mcp_bin)
                .env_clear()
                .env("TMPDIR", root.path())
                .env("FABRIC_MCP_MODE", "alert-reader")
                .env("FABRIC_ALERT_ENDPOINT", &config.listen)
                .env("FABRIC_ALERT_CREDENTIAL_FILE", &alert_credential)
                .env("FABRIC_ALERT_EXPECTED_AUTHORITY", &authority)
                .env("FABRIC_ALERT_EXPECTED_PROVISION", "journal-1")
                .env("FABRIC_ALERT_EXPECTED_PRINCIPAL", "alice")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let mut input = mcp.0.stdin.take().unwrap();
        let output = mcp.0.stdout.take().unwrap();
        let (sender, receiver) = mpsc::sync_channel::<serde_json::Value>(8);
        let reader = thread::spawn(move || {
            let mut output = BufReader::new(output);
            loop {
                let mut line = Vec::new();
                let Ok(count) = output
                    .by_ref()
                    .take(1024 * 1024 + 1)
                    .read_until(b'\n', &mut line)
                else {
                    break;
                };
                if count == 0 || count > 1024 * 1024 || line.last() != Some(&b'\n') {
                    break;
                }
                let Ok(value) = serde_json::from_slice(&line) else {
                    break;
                };
                if sender.send(value).is_err() {
                    break;
                }
            }
        });
        let receive = || {
            let value = receiver
                .recv_timeout(Duration::from_secs(10))
                .expect("bounded MCP response");
            assert!(
                !serde_json::to_string(&value)
                    .unwrap()
                    .contains(ALERT_SECRET)
            );
            value
        };
        writeln!(input, "{}", serde_json::json!({"jsonrpc":"2.0", "id":1, "method":"initialize", "params":{"protocolVersion":"2025-03-26", "capabilities":{}, "clientInfo":{"name":"alert-fixture", "version":"1"}}})).unwrap();
        input.flush().unwrap();
        let initialized = receive();
        assert_eq!(initialized["id"], 1);
        assert!(initialized["result"]["capabilities"]["tools"].is_object());
        writeln!(
            input,
            "{}",
            serde_json::json!({"jsonrpc":"2.0", "method":"notifications/initialized"})
        )
        .unwrap();
        writeln!(
            input,
            "{}",
            serde_json::json!({"jsonrpc":"2.0", "id":2, "method":"tools/list", "params":{}})
        )
        .unwrap();
        input.flush().unwrap();
        let listed = receive();
        assert_eq!(listed["id"], 2);
        let mut names: Vec<&str> = listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        names.sort_unstable();
        assert_eq!(names, ["alert_inbox_page", "alert_inbox_resume"]);
        writeln!(input, "{}", serde_json::json!({"jsonrpc":"2.0", "id":3, "method":"tools/call", "params":{"name":"alert_inbox_page", "arguments":{"limit":1}}})).unwrap();
        input.flush().unwrap();
        let first = receive();
        assert_eq!(first["id"], 3);
        assert_ne!(first["result"]["isError"], true);
        let first_body: serde_json::Value =
            serde_json::from_str(first["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        let first_page = &first_body["telemetry_payload"];
        assert_eq!(first_page["authority"], authority);
        assert_eq!(first_page["provision"], "journal-1");
        assert_eq!(first_page["principal"], "alice");
        assert_eq!(first_page["entries"][0]["event_id"], event_ids[0]);
        assert_eq!(first_page["entries"][0]["ordinal"], 1);
        assert!(first_page.get("next_cursor").is_none());
        let anchor = serde_json::json!({"ordinal":"1", "event_id": first_page["entries"][0]["event_id"], "receipt_sha256": first_page["entries"][0]["receipt_sha256"], "limit":1});
        writeln!(input, "{}", serde_json::json!({"jsonrpc":"2.0", "id":4, "method":"tools/call", "params":{"name":"alert_inbox_resume", "arguments":anchor}})).unwrap();
        input.flush().unwrap();
        let second = receive();
        assert_eq!(second["id"], 4);
        assert_ne!(second["result"]["isError"], true);
        let second_body: serde_json::Value =
            serde_json::from_str(second["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(
            second_body["telemetry_payload"]["entries"][0]["event_id"],
            event_ids[1]
        );
        assert_eq!(second_body["telemetry_payload"]["entries"][0]["ordinal"], 2);
        let mut bad = anchor.clone();
        let digest = bad["receipt_sha256"].as_array_mut().unwrap();
        digest[0] = (digest[0].as_u64().unwrap() ^ 1).into();
        writeln!(input, "{}", serde_json::json!({"jsonrpc":"2.0", "id":5, "method":"tools/call", "params":{"name":"alert_inbox_resume", "arguments":bad}})).unwrap();
        input.flush().unwrap();
        let gap = receive();
        assert_eq!(gap["id"], 5);
        assert_eq!(gap["result"]["isError"], true);
        assert!(
            gap["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("resume gap")
        );
        drop(input);
        drop(mcp);
        drop(receiver);
        reader.join().unwrap();
    }
    drop(serving);

    let replacement = root.path().join("replacement-alert-reader");
    const REPLACEMENT_SECRET: &str = "replacement-process-alert-reader-secret";
    fs::write(&replacement, REPLACEMENT_SECRET).unwrap();
    fs::set_permissions(&replacement, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(
        &config_path,
        format!("{common}{}", inbox(&journal_path, "bob", &replacement)),
    )
    .unwrap();
    let mut renewed = launch(&config_path, Stdio::null());
    let request = Request::AlertInboxPageBound { limit: 1 };
    assert!(matches!(
        wait_ready(&mut renewed, REPLACEMENT_SECRET, &request),
        Response::AlertInboxPageBound { principal, entries, .. }
            if principal == "bob" && entries.len() == 1 && entries[0].event_id == event_ids[0]
    ));
    assert!(
        canonical::exchange(
            &config.listen,
            ALERT_SECRET,
            &request,
            Instant::now() + Duration::from_secs(1),
        )
        .is_err(),
        "revoked alert credential was accepted after restart"
    );
    drop(renewed);

    // A pre-existing empty regular file is not a provisioned journal.
    let empty = root.path().join("empty-journal");
    fs::create_dir(&empty).unwrap();
    fs::set_permissions(&empty, fs::Permissions::from_mode(0o700)).unwrap();
    let empty_db = empty.join("alert.sqlite");
    fs::write(&empty_db, []).unwrap();
    fs::set_permissions(&empty_db, fs::Permissions::from_mode(0o600)).unwrap();
    // A pre-cutover receipt-only profile must also be checked before migration.
    let legacy_db = journal_path.join("alert.sqlite");
    let db = rusqlite::Connection::open(&legacy_db).unwrap();
    db.execute_batch(
        "DROP TABLE alert_intent_work; DROP TABLE alert_work_meta; PRAGMA user_version=0;",
    )
    .unwrap();
    assert_eq!(
        db.execute(
            "UPDATE alert_events SET receipt=?1 WHERE expected=0",
            [b"incomplete".as_slice()]
        )
        .unwrap(),
        1
    );
    drop(db);
    for path in [&empty, &journal_path] {
        let before = fs::read(path.join("alert.sqlite")).unwrap();
        let vacant = TcpListener::bind("127.0.0.1:0").unwrap();
        let refused_address = vacant.local_addr().unwrap().to_string();
        drop(vacant);
        let refused_common = common.replace(
            &format!(
                "listen = {}",
                serde_json::to_string(&config.listen).unwrap()
            ),
            &format!(
                "listen = {}",
                serde_json::to_string(&refused_address).unwrap()
            ),
        );
        fs::write(
            &config_path,
            format!(
                "{refused_common}{}",
                inbox(path, "alice", &alert_credential)
            ),
        )
        .unwrap();
        let mut refused = launch(&config_path, Stdio::piped());
        assert!(!wait_exit(&mut refused.0, Duration::from_secs(10)).success());
        let mut stderr = String::new();
        refused
            .0
            .stderr
            .take()
            .unwrap()
            .take(512)
            .read_to_string(&mut stderr)
            .unwrap();
        assert_eq!(stderr.trim(), "alert journal unavailable");
        assert_eq!(fs::read(path.join("alert.sqlite")).unwrap(), before);
        assert!(
            TcpListener::bind(&refused_address).is_ok(),
            "invalid profile must not leave listener"
        );
    }
}

#[test]
fn issuer_proof_limit_refuses_before_opening_the_ledger() {
    use crate::issuer_config::{IssuerPrincipal, IssuerProvision, IssuerScope};

    let root = tempfile::tempdir_in(std::env::var_os("TMPDIR").expect("disk scratch")).unwrap();
    let config = config(root.path());
    let maximum =
        canonical::MAX_SERVER_PROOFS - 1 - config.nodes.len() - config.decision_writers.len();
    let mut profile = IssuerProvision {
        restore_epoch: 1,
        policy_sha256: [0x02; 32],
        physical_reserve_bytes: 1 << 20,
        aggregate_bytes: 4096,
        rosters: Vec::new(),
        scopes: ["proof-limit-a", "proof-limit-b"]
            .map(|name| IssuerScope {
                name: name.into(),
                allowed_origin: "origin".into(),
                max_bytes: 2048,
                max_rows: 1,
                principals: Vec::new(),
            })
            .into(),
    };
    let token = |i| format!("issuer-proof-fixture-secret-{i}");
    for i in 0..=maximum {
        let name = format!("issuer-{i}");
        let path = root.path().join(&name);
        fs::write(&path, token(i)).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        profile.scopes[i % 2].principals.push(IssuerPrincipal {
            name,
            credential_generation: 1,
            credential_file: path,
            can_submit_corpus: false,
            can_freeze_snapshot: false,
            can_seal_review: false,
            can_accept_review: false,
            review_author: None,
            disclose_receipts: true,
        });
    }
    assert!(matches!(
        Server::open_with_issuer(config.clone(), profile.clone()),
        Err(error) if error == "server credential proof limit exceeded"
    ));
    assert!(!config.storage.exists());
    assert!(!config.projection.exists());

    profile.scopes[maximum % 2].principals.pop().unwrap();
    let server = Server::open_with_issuer(config, profile).unwrap();
    let address = server.address();
    let stop = server.stop_handle();
    let task = thread::spawn(move || server.serve().unwrap());
    assert!(matches!(
        exchange(&address, READER, &Request::Progress),
        Response::Progress { .. }
    ));
    assert!(matches!(
        exchange(&address, &token(maximum - 1), &Request::Progress),
        Response::Error { error } if error == "issuer credential cannot perform this operation"
    ));
    stop.store(true, Ordering::SeqCst);
    task.join().unwrap();
}

#[test]
fn corpus_issuer_authenticates_retained_source_and_recovers_a_committed_receipt() {
    use crate::issuer_config::{IssuerPrincipal, IssuerProvision, IssuerScope};
    use fabric_corpus::{Attestation, Kind, Predicate, Relation, RevisionBody, SourceClaim};
    use fabric_evidence::issuer::{ReadRecord, RecordKind, Request as Issue, RetainedSource};
    use std::collections::BTreeSet;

    const ISSUER: &str = "separate-corpus-issuer-test-key";
    const ROTATED: &str = "rotated-corpus-issuer-test-key";
    const ROSTER_READER: &str = "separate-roster-reader-test-key";
    const ROTATED_ROSTER_READER: &str = "rotated-roster-reader-test-key";
    let scratch = std::env::var_os("TMPDIR").map(PathBuf::from).unwrap();
    let root = tempfile::tempdir_in(scratch).unwrap();
    let config = config(root.path());
    let credential = root.path().join("issuer");
    fs::write(&credential, ISSUER).unwrap();
    fs::set_permissions(&credential, fs::Permissions::from_mode(0o600)).unwrap();
    let roster_credential = root.path().join("roster-reader");
    fs::write(&roster_credential, ROSTER_READER).unwrap();
    fs::set_permissions(&roster_credential, fs::Permissions::from_mode(0o600)).unwrap();
    let mut profile = IssuerProvision {
        restore_epoch: 1,
        policy_sha256: [0x38; 32],
        physical_reserve_bytes: 1 << 20,
        aggregate_bytes: 1 << 18,
        rosters: vec![crate::issuer_config::IssuerRoster {
            scope: "owner-roster".into(),
            origin: "origin".into(),
            producer: "producer".into(),
            cluster_id: "cluster".into(),
            version: 1,
            cases: vec!["a".into(), "b".into()],
            definition: issuer_snapshot_definition(),
        }],
        scopes: vec![
            IssuerScope {
                name: "research".into(),
                allowed_origin: "origin".into(),
                max_bytes: 1 << 16,
                max_rows: 6,
                principals: vec![IssuerPrincipal {
                    name: "reviewer".into(),
                    credential_generation: 1,
                    credential_file: credential.clone(),
                    can_submit_corpus: true,
                    can_freeze_snapshot: false,
                    can_seal_review: false,
                    can_accept_review: false,
                    review_author: None,
                    disclose_receipts: true,
                }],
            },
            IssuerScope {
                name: "owner-roster".into(),
                allowed_origin: "origin".into(),
                max_bytes: 1 << 16,
                max_rows: 2,
                principals: vec![IssuerPrincipal {
                    name: "roster-reader".into(),
                    credential_generation: 1,
                    credential_file: roster_credential.clone(),
                    can_submit_corpus: false,
                    can_freeze_snapshot: false,
                    can_seal_review: false,
                    can_accept_review: false,
                    review_author: None,
                    disclose_receipts: true,
                }],
            },
        ],
    };
    let mut malformed = profile.clone();
    malformed.rosters[0].cases.reverse();
    assert!(Server::open_with_issuer(config.clone(), malformed).is_err());
    let mut duplicate = profile.clone();
    duplicate.rosters.push(duplicate.rosters[0].clone());
    assert!(Server::open_with_issuer(config.clone(), duplicate).is_err());
    let mut aliased = profile.clone();
    aliased.scopes[0].principals[0].credential_file = config.reader_credential_file.clone();
    assert!(Server::open_with_issuer(config.clone(), aliased).is_err());

    let start_issuer = |profile: &IssuerProvision| {
        let server = Server::open_with_issuer(config.clone(), profile.clone()).unwrap();
        let address = server.address();
        let stop = server.stop_handle();
        let ledger = server.ledger.clone();
        let task = thread::spawn(move || server.serve().unwrap());
        (address, stop, ledger, task)
    };
    let (address, stop, ledger, task) = start_issuer(&profile);
    let first_roster = ledger
        .lock()
        .unwrap()
        .test_read_issuer_roster(1, "owner-roster", "cluster", 1)
        .unwrap()
        .unwrap();
    assert_eq!(first_roster.0, profile.rosters[0]);
    assert_eq!(first_roster.1.ordinal, 1);
    assert_eq!(first_roster.1.policy_sha256, profile.policy_sha256);
    let authority = match exchange(&address, READER, &Request::Progress) {
        Response::Progress { authority, .. } => authority,
        other => panic!("unexpected progress: {other:?}"),
    };
    let source = proposal(1, 'f');
    let identity = observation::decode_versioned(source.as_bytes())
        .unwrap()
        .identity()
        .clone();
    let source_sha256: [u8; 32] = Sha256::digest(source.as_bytes()).into();
    let ingest = Request::Ingest {
        origin: "origin".into(),
        records: vec![ForwardRecord {
            source_id: 1,
            raw: source,
        }],
    };
    assert!(matches!(
        exchange(&address, NODE, &ingest),
        Response::Committed { through: 1, .. }
    ));

    let revision = |text: &str, parents: BTreeSet<[u8; 32]>| RevisionBody {
        object_id: "investigation".into(),
        kind: Kind::Observation,
        text: text.into(),
        parents,
        sources: vec![SourceClaim::Captured {
            capture_id: "origin:1".into(),
            artifact_sha256: source_sha256,
            locator: "fabric:origin/1".into(),
            parser: "canonical-json-v3".into(),
        }],
        extensions: BTreeMap::new(),
    };
    let command = |id: &str, frontier, body: &RevisionBody| Issue {
        kind: RecordKind::Revision,
        receiver: authority.clone(),
        scope: "research".into(),
        restore_epoch: 1,
        command_id: id.into(),
        expected_frontier: frontier,
        canonical_record: body.canonical_bytes().unwrap(),
        source: RetainedSource {
            origin: "origin".into(),
            source_id: 1,
            sha256: source_sha256,
        },
    };
    let submit = |addr: &str, token, request| {
        exchange(addr, token, &Request::IssueEvidenceRecord { request })
    };
    let body = revision("initial", BTreeSet::new());
    let first = command("initial", 0, &body);
    for credential in [READER, NODE, WRITER] {
        assert!(matches!(
            submit(&address, credential, first.clone()),
            Response::Error { .. }
        ));
    }
    assert!(matches!(
        exchange(&address, ISSUER, &Request::Progress),
        Response::Error { .. }
    ));
    let mut forged = first.clone();
    forged.source.sha256[0] ^= 1;
    assert!(matches!(
        submit(&address, ISSUER, forged),
        Response::Error { .. }
    ));
    let mut absent = first.clone();
    absent.source.source_id += 9;
    assert!(matches!(
        submit(&address, ISSUER, absent),
        Response::Error { .. }
    ));
    let mut other_scope = first.clone();
    other_scope.scope = "elsewhere".into();
    assert!(matches!(
        submit(&address, ISSUER, other_scope),
        Response::Error { .. }
    ));
    let wrong_parent = command(
        "parent",
        0,
        &revision("wrong parent", BTreeSet::from([[0x09; 32]])),
    );
    assert!(matches!(
        submit(&address, ISSUER, wrong_parent),
        Response::Error { .. }
    ));
    let saved = match submit(&address, ISSUER, first.clone()) {
        Response::EvidenceRecordIssued { receipt } => receipt,
        other => panic!("expected original receipt: {other:?}"),
    };
    assert_eq!(saved.ordinal, 1);
    assert_eq!(saved.record_sha256, body.digest().unwrap());
    assert_eq!(saved.source.sha256, source_sha256);
    assert_eq!(saved.policy_sha256, profile.policy_sha256);

    let barrier = Arc::new(Barrier::new(3));
    let mut candidates = Vec::new();
    for id in ["left", "right"] {
        let barrier = barrier.clone();
        let candidate = command(id, 1, &revision(id, BTreeSet::from([saved.record_sha256])));
        let address = address.clone();
        candidates.push(thread::spawn(move || {
            barrier.wait();
            submit(&address, ISSUER, candidate)
        }));
    }
    barrier.wait();
    let mut accepted = 0;
    let mut refused = 0;
    for candidate in candidates {
        match candidate.join().unwrap() {
            Response::EvidenceRecordIssued { receipt } if receipt.ordinal == 2 => accepted += 1,
            Response::Error { error } if error == "stale issuer frontier" => refused += 1,
            other => panic!("unexpected concurrent result: {other:?}"),
        }
    }
    assert_eq!((accepted, refused), (1, 1));

    let obstacle = config.storage.join("quota-fixture");
    let file = fs::File::create(&obstacle).unwrap();
    file.set_len(config.quota_bytes - 512 * 1024).unwrap();
    let third = command(
        "third",
        2,
        &revision("third", BTreeSet::from([saved.record_sha256])),
    );
    assert!(
        matches!(submit(&address, ISSUER, third.clone()), Response::Error { error }
        if error == "issuer refused to consume canonical storage reserve")
    );
    fs::remove_file(&obstacle).unwrap();
    assert!(
        matches!(submit(&address, ISSUER, third), Response::EvidenceRecordIssued { receipt } if receipt.ordinal == 3)
    );

    let read_revision = Request::ReadIssuedEvidenceRecord {
        request: ReadRecord {
            kind: RecordKind::Revision,
            ordinal: saved.ordinal,
            receiver: authority.clone(),
            scope: "research".into(),
            restore_epoch: 1,
            record_sha256: saved.record_sha256,
        },
    };
    assert!(matches!(
        exchange(&address, READER, &read_revision),
        Response::Error { .. }
    ));
    // Refuse SQLite's rollback after staging a command that exceeds the
    // logical storage budget. Subsequent operations must not use that owner.
    let staged = command(
        "rollback-refused",
        3,
        &revision(
            "staged before rollback",
            BTreeSet::from([saved.record_sha256]),
        ),
    );
    let file = fs::File::create(&obstacle).unwrap();
    file.set_len(config.quota_bytes - 512 * 1024).unwrap();
    let independent_reader = ledger.lock().unwrap().reader().unwrap();
    let denied_rollback = ledger.lock().unwrap().refuse_issuer_rollback();
    assert!(
        matches!(submit(&address, ISSUER, staged.clone()), Response::Error { error }
        if error == "issuer transaction rollback failed; canonical storage requires restart: not authorized")
    );
    assert_eq!(denied_rollback.load(Ordering::SeqCst), 1);
    fs::remove_file(obstacle).unwrap();
    for blocked in [&read_revision, &ingest] {
        let token = if matches!(blocked, Request::Ingest { .. }) {
            NODE
        } else {
            ISSUER
        };
        assert!(
            matches!(exchange(&address, token, blocked), Response::Error { error }
            if error == "canonical storage requires restart after issuer transaction failure")
        );
    }
    {
        let durable = ledger.lock().unwrap();
        assert!(durable.replay(0, 2, 8192).is_err());
        assert!(durable.frontiers().is_err());
        assert!(durable.count().is_err());
        assert!(durable.read("origin", 0, 1, 1).is_err());
        assert!(durable.lookup("origin", &identity).is_err());
        assert!(durable.evidence(1).is_err());
    }
    assert!(matches!(
        exchange(&address, NODE, &Request::Read {
            origin: "origin".into(), after: 0, through: 1, limit: 1,
        }),
        Response::Error { error }
        if error == "canonical storage requires restart after issuer transaction failure"
    ));
    let committed = independent_reader.read("origin", 0, 1, 1).unwrap();
    assert_eq!(committed.len(), 1);
    assert_eq!(committed[0].source_id, 1);
    assert_eq!(
        <[u8; 32]>::from(Sha256::digest(committed[0].raw.as_bytes())),
        source_sha256
    );
    drop(independent_reader);
    stop.store(true, Ordering::SeqCst);
    task.join().unwrap();
    drop(ledger);

    let (address, stop, ledger, task) = start_issuer(&profile);
    assert!(
        matches!(submit(&address, ISSUER, first.clone()), Response::EvidenceRecordIssued { receipt }
        if receipt == saved)
    );
    let attempted = Request::ReadIssuedEvidenceRecord {
        request: ReadRecord {
            kind: RecordKind::Revision,
            ordinal: 4,
            receiver: authority.clone(),
            scope: "research".into(),
            restore_epoch: 1,
            record_sha256: Sha256::digest(&staged.canonical_record).into(),
        },
    };
    assert!(
        matches!(exchange(&address, ISSUER, &attempted), Response::Error { error }
        if error == "issuer record unavailable")
    );
    let mut revoked = profile.clone();
    revoked.scopes[0].principals.clear();
    ledger
        .lock()
        .unwrap()
        .provision_issuer(&revoked, &[])
        .unwrap();
    let mut changed = first.clone();
    changed.canonical_record.push(0);
    let mut missing = first.clone();
    missing.command_id = "never-issued".into();
    for probe in [first.clone(), changed, missing] {
        assert!(
            matches!(submit(&address, ISSUER, probe), Response::Error { error } if error == "issuer request denied")
        );
    }
    assert!(
        matches!(exchange(&address, ISSUER, &read_revision), Response::Error { error } if error == "issuer request denied")
    );
    stop.store(true, Ordering::SeqCst);
    task.join().unwrap();
    drop(ledger);

    let old = Server::open_with_issuer(config.clone(), profile.clone());
    assert!(
        old.is_err(),
        "revoked credential generation must stay revoked after restart"
    );
    profile.scopes[0].principals[0].credential_generation = 2;
    fs::write(&credential, ROTATED).unwrap();
    profile.scopes[1].principals[0].credential_generation = 2;
    fs::write(&roster_credential, ROTATED_ROSTER_READER).unwrap();
    let mut changed_roster = profile.clone();
    changed_roster.rosters[0].cases.push("c".into());
    assert!(Server::open_with_issuer(config.clone(), changed_roster).is_err());
    let mut next = profile.rosters[0].clone();
    next.version = 2;
    next.cases.push("c".into());
    profile.rosters.push(next.clone());
    let (address, stop, ledger, task) = start_issuer(&profile);
    {
        let mut durable = ledger.lock().unwrap();
        assert_eq!(
            durable
                .test_read_issuer_roster(1, "owner-roster", "cluster", 1)
                .unwrap(),
            Some(first_roster)
        );
        let (roster, receipt) = durable
            .test_read_issuer_roster(1, "owner-roster", "cluster", 2)
            .unwrap()
            .unwrap();
        assert_eq!(roster, next);
        assert_eq!(receipt.ordinal, 2);
        assert_eq!(receipt.receiver, authority);
        assert_eq!(receipt.policy_sha256, profile.policy_sha256);
        assert_eq!(receipt.scope, "owner-roster");
        assert!(
            durable
                .test_read_issuer_roster(1, "research", "cluster", 2)
                .unwrap()
                .is_none()
        );
    }
    assert!(
        matches!(submit(&address, ROTATED, first.clone()), Response::EvidenceRecordIssued { receipt } if receipt == saved)
    );
    assert!(
        matches!(exchange(&address, ROTATED, &read_revision), Response::IssuedEvidenceRecord { readback }
        if readback.receipt == saved && readback.canonical_record == body.canonical_bytes().unwrap())
    );
    let mut altered = saved.clone();
    for field in 0..3 {
        match field {
            0 => altered.ordinal += 1,
            1 => altered.principal = "impostor".into(),
            _ => altered.command_id = "different-command".into(),
        }
        ledger
            .lock()
            .unwrap()
            .replace_issuer_receipt(saved.ordinal, &altered);
        assert!(
            matches!(exchange(&address, ROTATED, &read_revision), Response::Error { error }
            if error == "issuer record unavailable")
        );
        altered = saved.clone();
    }
    ledger
        .lock()
        .unwrap()
        .replace_issuer_receipt(saved.ordinal, &saved);
    ledger
        .lock()
        .unwrap()
        .replace_issuer_record_bytes(&saved, b"damaged");
    assert!(
        matches!(submit(&address, ROTATED, first.clone()), Response::Error { error }
        if error == "issuer receipt mismatch")
    );
    assert!(
        matches!(exchange(&address, ROTATED, &read_revision), Response::Error { error }
        if error == "issuer record unavailable")
    );
    ledger
        .lock()
        .unwrap()
        .replace_issuer_record_bytes(&saved, &first.canonical_record);
    assert!(
        matches!(submit(&address, ROTATED, first.clone()), Response::EvidenceRecordIssued { receipt }
        if receipt == saved)
    );

    let mut relation = Relation {
        subject: saved.record_sha256,
        predicate: Predicate::Refines,
        object: saved.record_sha256,
        attributed_to: "impostor".into(),
        extensions: BTreeMap::new(),
    };
    let corpus_command = |kind, id: &str, frontier, record: Vec<u8>| Issue {
        kind,
        canonical_record: record,
        ..command(id, frontier, &body)
    };
    let forged_relation = corpus_command(
        RecordKind::Relation,
        "relation",
        3,
        relation.canonical_bytes().unwrap(),
    );
    assert!(
        matches!(submit(&address, ROTATED, forged_relation), Response::Error { error } if error == "issuer attribution denied")
    );
    relation.attributed_to = "reviewer".into();
    let accepted_relation = corpus_command(
        RecordKind::Relation,
        "relation",
        3,
        relation.canonical_bytes().unwrap(),
    );
    assert!(
        matches!(submit(&address, ROTATED, accepted_relation), Response::EvidenceRecordIssued { receipt }
        if receipt.ordinal == 4 && receipt.kind == RecordKind::Relation && receipt.record_sha256 == relation.digest().unwrap())
    );

    let mut attestation = Attestation {
        revision: [0x88; 32],
        attributed_to: "reviewer".into(),
        statement: "Synthetic review".into(),
    };
    let unavailable = corpus_command(
        RecordKind::Attestation,
        "attestation",
        4,
        attestation.canonical_bytes().unwrap(),
    );
    assert!(
        matches!(submit(&address, ROTATED, unavailable), Response::Error { error } if error == "issuer reference denied")
    );
    attestation.revision = saved.record_sha256;
    let statement = attestation.canonical_bytes().unwrap();
    let statement_sha256: [u8; 32] = Sha256::digest(&statement).into();
    for (id, frontier) in [("attestation", 4), ("another-attestation", 5)] {
        let accepted = corpus_command(RecordKind::Attestation, id, frontier, statement.clone());
        assert!(
            matches!(submit(&address, ROTATED, accepted), Response::EvidenceRecordIssued { receipt }
            if receipt.ordinal == frontier + 1 && receipt.kind == RecordKind::Attestation && receipt.record_sha256 == statement_sha256)
        );
        let read = Request::ReadIssuedEvidenceRecord {
            request: ReadRecord {
                kind: RecordKind::Attestation,
                ordinal: frontier + 1,
                receiver: authority.clone(),
                scope: "research".into(),
                restore_epoch: 1,
                record_sha256: statement_sha256,
            },
        };
        assert!(
            matches!(exchange(&address, ROTATED, &read), Response::IssuedEvidenceRecord { readback }
            if readback.receipt.command_id == id && readback.canonical_record == statement)
        );
    }
    let reserve_path = config.storage.join("issuer-raw.reserve");
    fs::remove_file(&reserve_path).unwrap();
    assert!(matches!(
        submit(&address, ROTATED, first.clone()),
        Response::EvidenceRecordIssued { receipt } if receipt == saved
    ));
    assert!(matches!(
        exchange(&address, ROTATED, &read_revision),
        Response::IssuedEvidenceRecord { readback } if readback.receipt == saved
    ));
    let full = command("full", 6, &revision("full", BTreeSet::new()));
    assert!(
        matches!(submit(&address, ROTATED, full), Response::Error { error } if error == "issuer raw reserve unavailable; new commits refused")
    );
    stop.store(true, Ordering::SeqCst);
    task.join().unwrap();
    drop(ledger);

    let (address, stop, ledger, task) = start_issuer(&profile);
    assert!(
        !reserve_path.exists(),
        "reopen must leave missing reserve absent"
    );
    assert!(matches!(
        submit(&address, ROTATED, first.clone()),
        Response::EvidenceRecordIssued { receipt } if receipt == saved
    ));
    assert!(matches!(
        exchange(&address, ROTATED, &read_revision),
        Response::IssuedEvidenceRecord { readback } if readback.receipt == saved
    ));
    let post_restart_missing = command(
        "post-restart-missing-reserve-refusal",
        6,
        &revision("post-restart-missing", BTreeSet::new()),
    );
    assert!(matches!(
        submit(&address, ROTATED, post_restart_missing),
        Response::Error { error } if error == "issuer raw reserve unavailable; new commits refused"
    ));
    stop.store(true, Ordering::SeqCst);
    task.join().unwrap();
    drop(ledger);

    fs::write(&reserve_path, b"replacement reserve").unwrap();
    let replacement_inode = fs::symlink_metadata(&reserve_path).unwrap().ino();
    let (address, stop, ledger, task) = start_issuer(&profile);
    assert_eq!(
        fs::symlink_metadata(&reserve_path).unwrap().ino(),
        replacement_inode,
        "ordinary reopen must not replace or recreate reserve"
    );
    assert_eq!(fs::read(&reserve_path).unwrap(), b"replacement reserve");
    assert!(matches!(
        submit(&address, ROTATED, first),
        Response::EvidenceRecordIssued { receipt } if receipt == saved
    ));
    assert!(matches!(
        exchange(&address, ROTATED, &read_revision),
        Response::IssuedEvidenceRecord { readback } if readback.receipt == saved
    ));
    let post_restart_commit = command(
        "post-restart-replacement-refusal",
        6,
        &revision("post-restart-replacement", BTreeSet::new()),
    );
    assert!(matches!(
        submit(&address, ROTATED, post_restart_commit),
        Response::Error { error } if error == "issuer raw reserve unavailable; new commits refused"
    ));
    stop.store(true, Ordering::SeqCst);
    task.join().unwrap();
    drop(ledger);
}

#[test]
fn ordinary_raw_ledger_opens_without_issuer_reserve() {
    let scratch = std::env::var_os("TMPDIR").map(PathBuf::from).unwrap();
    let root = tempfile::tempdir_in(scratch).unwrap();
    let config = config(root.path());
    let reserve_path = config.storage.join("issuer-raw.reserve");
    let (address, stop, task) = start(&config);
    let raw = proposal(1, 'c');
    assert!(matches!(
        exchange(
            &address,
            NODE,
            &Request::Ingest {
                origin: "origin".into(),
                records: vec![ForwardRecord {
                    source_id: 1,
                    raw: raw.clone(),
                }],
            },
        ),
        Response::Committed { through: 1, .. }
    ));
    stop.store(true, Ordering::SeqCst);
    task.join().unwrap();
    let (address, stop, task) = start(&config);
    assert!(matches!(
        exchange(&address, READER, &Request::Evidence { canonical_id: 1 }),
        Response::Found { row: Some(row) } if row.source_id == 1 && row.raw == raw
    ));
    assert!(!reserve_path.exists());
    stop.store(true, Ordering::SeqCst);
    task.join().unwrap();
}

#[test]
fn issued_frozen_snapshot_preserves_eight_case_cutoffs_after_reopen() {
    use crate::issuer_config::{
        IssuerPrincipal, IssuerProvision, IssuerReviewAuthor, IssuerRoster, IssuerScope,
    };
    use fabric_colloquium::{
        ActorId, Contribution, ContributionId, Kind, PrincipalId, TeamId,
        portable::{decode_contribution, encode_contribution},
    };
    use fabric_evidence::{
        ApplicationResult, ReportScope,
        durable_snapshot::{
            ApplicationReference, CASE_MEASUREMENT_SCHEMA, Case, CaseEvidence, Cutoff,
            DurableSnapshot, Payload, ReportId,
        },
        evidence_manifest::{
            ClockProvenance, DigestAlgorithm, DigestClaim, DigestRepresentation,
            ImmutableReference, ProvenancedTime,
        },
        issuer::{
            FrozenSnapshotBinding, KnownSource, ReadRecord, RecordKind, Request as Issue,
            RetainedSource, SnapshotParent,
        },
        issuer_review::{
            self, IssuedRef, ProposalAcceptance, ReviewContribution, ReviewHandoff, ReviewSeal,
        },
        snapshot::UnknownReason,
    };
    use sha2::{Digest, Sha256};
    use std::{collections::BTreeSet, num::NonZeroU64};

    const FREEZE: &str = "separate-snapshot-freeze-test-key";
    const CORPUS: &str = "separate-snapshot-corpus-test-key";
    const ALPHA_REVIEW: &str = "separate-team-alpha-review-test-key";
    const BETA_REVIEW: &str = "separate-team-beta-review-test-key";
    let scratch = std::env::var_os("TMPDIR").map(PathBuf::from).unwrap();
    let root = tempfile::tempdir_in(scratch).unwrap();
    let config = config(root.path());
    let grant = |name: &str,
                 token: &str,
                 corpus: bool,
                 freeze: bool,
                 review_author: Option<IssuerReviewAuthor>| {
        let path = root.path().join(name);
        fs::write(&path, token).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        IssuerPrincipal {
            name: name.into(),
            credential_generation: 1,
            credential_file: path,
            can_submit_corpus: corpus,
            can_freeze_snapshot: freeze,
            can_seal_review: freeze,
            can_accept_review: review_author.is_some(),
            review_author,
            disclose_receipts: true,
        }
    };
    let roster = IssuerRoster {
        scope: "investigation".into(),
        origin: "origin".into(),
        producer: "snapshot-writer".into(),
        cluster_id: "eight-cases".into(),
        version: 1,
        cases: (1..=8).map(|n| format!("case-{n:02}")).collect(),
        definition: issuer_snapshot_definition(),
    };
    let policy_digest = match std::env::var_os("FABRIC_TEST_ISSUER_POLICY_SHA256_FILE") {
        Some(path) => private_handoff_digest(Path::new(&path)),
        None => [0x3a; 32],
    };
    let profile = IssuerProvision {
        restore_epoch: 1,
        policy_sha256: policy_digest,
        physical_reserve_bytes: 1 << 20,
        aggregate_bytes: 1 << 18,
        rosters: vec![roster.clone()],
        scopes: vec![IssuerScope {
            name: roster.scope.clone(),
            allowed_origin: roster.origin.clone(),
            max_bytes: 1 << 17,
            max_rows: 16,
            principals: vec![
                grant("freezer", FREEZE, false, true, None),
                grant("submitter", CORPUS, true, false, None),
                grant(
                    "alpha-review",
                    ALPHA_REVIEW,
                    false,
                    false,
                    Some(IssuerReviewAuthor {
                        actor: [21; 32],
                        team: [41; 32],
                    }),
                ),
                grant(
                    "beta-review",
                    BETA_REVIEW,
                    false,
                    false,
                    Some(IssuerReviewAuthor {
                        actor: [22; 32],
                        team: [42; 32],
                    }),
                ),
            ],
        }],
    };
    let start = || {
        let server = Server::open_with_issuer(config.clone(), profile.clone()).unwrap();
        let address = server.address();
        let stop = server.stop_handle();
        let ledger = server.ledger.clone();
        let worker = thread::spawn(move || server.serve().unwrap());
        (address, stop, worker, ledger)
    };
    let (address, stop, worker, ledger) = start();
    let authority = match exchange(&address, READER, &Request::Progress) {
        Response::Progress { authority, .. } => authority,
        other => panic!("unexpected progress: {other:?}"),
    };
    let (_, roster_receipt) = ledger
        .lock()
        .unwrap()
        .test_read_issuer_roster(1, &roster.scope, &roster.cluster_id, 1)
        .unwrap()
        .unwrap();
    assert_eq!(roster_receipt.ordinal, 1);
    assert_eq!(roster_receipt.policy_sha256, policy_digest);
    let scope = ReportScope::new(roster.origin.clone(), roster.producer.clone()).unwrap();
    let report = |n: u64| format!("00000000-0000-4000-8000-{n:012x}");
    let time = |id: u64| ProvenancedTime {
        unix_ms: id as i64,
        clock: ClockProvenance {
            clock_id: "observation-timestamp".into(),
            source: roster.producer.clone(),
            uncertainty_ms: None,
        },
    };
    let canonical_source = format!(
        "fabric-canonical-source-frontier-v1\0{}\0{}",
        authority, roster.origin
    );
    let cutoff_source = ImmutableReference {
        id: "canonical-source-frontier-v1".into(),
        digest: DigestClaim {
            algorithm: DigestAlgorithm::Sha256,
            representation: DigestRepresentation::ExactBytes,
            hex: format!("{:x}", Sha256::digest(canonical_source.as_bytes())),
        },
    };
    let publish_fields = |id: u64, fields| {
        let raw = serde_json::to_string(&ObservationV3 {
            version: observation::VERSION_V3,
            registry: observation::REGISTRY_V3.into(),
            context: fabric::run::RunContext {
                run_id: report(100),
            },
            identity: Identity {
                producer: roster.producer.clone(),
                generation: "snapshot-fixture".into(),
                sequence: id,
            },
            timestamp_ns: id * 1_000_000,
            resource: "frozen-snapshot-fixture".into(),
            data: Data::JsonLog { fields },
        })
        .unwrap();
        let sha256 = Sha256::digest(raw.as_bytes()).into();
        let request = Request::Ingest {
            origin: roster.origin.clone(),
            records: vec![ForwardRecord { source_id: id, raw }],
        };
        assert!(
            matches!(exchange(&address, NODE, &request), Response::Committed { through, .. } if through == id)
        );
        RetainedSource {
            origin: roster.origin.clone(),
            source_id: id,
            sha256,
        }
    };
    let publish = |id: u64, result: &ApplicationResult| {
        let fields = serde_json::Map::from_iter([(
            "fabrico11y.application_result.v1".into(),
            serde_json::from_slice(&result.encode_bounded().unwrap()).unwrap(),
        )]);
        publish_fields(id, fields)
    };
    let mut observed = BTreeMap::new();
    let publish_case = |case: usize, source_id: u64| {
        let case_id = roster.cases[case - 1].clone();
        let exact = !matches!(case, 4 | 7);
        let artifact = serde_json::json!({
            "schema": CASE_MEASUREMENT_SCHEMA, "case_id": case_id, "definition": roster.definition,
            "value": case, "exact": exact,
        });
        let result = ApplicationResult::new(
            scope.clone(),
            report(source_id),
            None,
            CASE_MEASUREMENT_SCHEMA.into(),
            time(source_id),
            &serde_json::to_vec(&artifact).unwrap(),
        )
        .unwrap();
        (case_id, (publish(source_id, &result), result))
    };
    for case in 1..=4 {
        let (name, item) = publish_case(case, case as u64);
        observed.insert(name, item);
    }
    let freeze = |source_id: u64,
                  cutoff: u64,
                  records: &BTreeMap<String, (RetainedSource, ApplicationResult)>,
                  parent: Option<(&DurableSnapshot, SnapshotParent)>| {
        let known_sources = roster
            .cases
            .iter()
            .filter_map(|id| {
                records.get(id).map(|(raw, _)| KnownSource {
                    case_id: id.clone(),
                    raw_sha256: raw.sha256,
                })
            })
            .collect();
        let cases = roster
            .cases
            .iter()
            .map(|id| Case {
                id: id.clone(),
                evidence: records
                    .get(id)
                    .map(|(raw, result)| CaseEvidence::Known {
                        reference: ApplicationReference {
                            report_id: ReportId::new(result.report_id().into()).unwrap(),
                            payload_digest: result.application_payload_digest().clone(),
                            expected_source_id: NonZeroU64::new(raw.source_id),
                        },
                    })
                    .unwrap_or(CaseEvidence::Unknown {
                        reason: UnknownReason::Unavailable,
                    }),
            })
            .collect();
        let payload = Payload::new(
            Cutoff {
                source: cutoff_source.clone(),
                ordinal: cutoff,
                time: time(cutoff),
            },
            roster.definition.clone(),
            cases,
            parent
                .as_ref()
                .map(|(prior, _)| prior.result().application_payload_digest().clone()),
        )
        .unwrap();
        let view = DurableSnapshot::create(
            scope.clone(),
            report(source_id),
            parent
                .as_ref()
                .map(|(prior, _)| prior.result().report_id().to_owned()),
            time(source_id),
            payload,
        )
        .unwrap();
        let body = FrozenSnapshotBinding {
            roster_cluster: roster.cluster_id.clone(),
            roster_version: 1,
            roster_record_sha256: roster_receipt.roster_sha256,
            parent: parent.map(|(_, parent)| parent),
            known_sources,
            snapshot_result: view.result().encode_bounded().unwrap(),
        };
        let source = publish(source_id, view.result());
        (view, source, body)
    };
    let command = |body: &FrozenSnapshotBinding, source: RetainedSource, frontier: u64| Issue {
        kind: RecordKind::FrozenSnapshot,
        receiver: authority.clone(),
        scope: roster.scope.clone(),
        restore_epoch: 1,
        command_id: format!("freeze-{}", source.source_id),
        expected_frontier: frontier,
        canonical_record: body.encode().unwrap(),
        source,
    };
    let submit = |address: &str, token: &str, request: &Issue| {
        exchange(
            address,
            token,
            &Request::IssueEvidenceRecord {
                request: request.clone(),
            },
        )
    };
    let (initial, initial_raw, initial_binding) = freeze(5, 4, &observed, None);
    let first = command(&initial_binding, initial_raw.clone(), 1);
    assert!(
        matches!(submit(&address, CORPUS, &first), Response::Error { error } if error == "issuer request denied")
    );
    let mut wrong = initial_binding.clone();
    wrong.known_sources[0].raw_sha256 = [99; 32];
    assert!(
        matches!(submit(&address, FREEZE, &command(&wrong, initial_raw.clone(), 1)),
        Response::Error { error } if error == "frozen case source digest mismatch")
    );
    wrong = initial_binding.clone();
    wrong.roster_version = 2;
    assert!(
        matches!(submit(&address, FREEZE, &command(&wrong, initial_raw, 1)),
        Response::Error { error } if error == "issued roster unavailable")
    );
    let Response::EvidenceRecordIssued { receipt: original } = submit(&address, FREEZE, &first)
    else {
        panic!("failed to issue initial view");
    };
    assert_eq!(original.ordinal, 2);
    for case in 5..=7 {
        let (name, item) = publish_case(case, (case + 1) as u64);
        observed.insert(name, item);
    }
    let parent = SnapshotParent {
        ordinal: original.ordinal,
        record_sha256: original.record_sha256,
    };
    let (supplement, supplement_raw, supplement_binding) =
        freeze(9, 8, &observed, Some((&initial, parent)));
    let mut wrong = supplement_binding.clone();
    wrong.parent.as_mut().unwrap().record_sha256 = [99; 32];
    assert!(matches!(
        submit(
            &address,
            FREEZE,
            &command(&wrong, supplement_raw.clone(), 2)
        ),
        Response::Error { .. }
    ));
    let next = command(&supplement_binding, supplement_raw, 2);
    let Response::EvidenceRecordIssued { receipt: updated } = submit(&address, FREEZE, &next)
    else {
        panic!("failed to issue separate supplement");
    };
    assert_eq!(updated.ordinal, 3);
    assert_eq!(initial.payload().cases.len(), 8);
    assert_eq!(supplement.payload().cases.len(), 8);
    assert_eq!(initial_binding.known_sources.len(), 4);
    assert_eq!(supplement_binding.known_sources.len(), 7);
    let snapshot = IssuedRef::from(&updated);
    let review_record =
        |id: u64, kind: RecordKind, marker: &str, canonical_record: Vec<u8>, frontier: u64| {
            let source = publish_fields(
                id,
                serde_json::Map::from_iter([(
                    marker.into(),
                    String::from_utf8(canonical_record.clone()).unwrap().into(),
                )]),
            );
            Issue {
                kind,
                receiver: authority.clone(),
                scope: roster.scope.clone(),
                restore_epoch: 1,
                command_id: format!("review-{id}"),
                expected_frontier: frontier,
                canonical_record,
                source,
            }
        };
    let review_command = |id: u64,
                          name: &str,
                          actor: u8,
                          team: u8,
                          kind: Kind,
                          parents: BTreeSet<ContributionId>,
                          frontier: u64| {
        let principal = format!(
            "fabric-review-principal-v1\0{}\0{}\0{name}",
            authority, roster.scope
        );
        let contribution = Contribution {
            id: ContributionId([id as u8; 32]),
            actor: ActorId([actor; 32]),
            principal: PrincipalId(Sha256::digest(principal.as_bytes()).into()),
            team: Some(TeamId([team; 32])),
            kind,
            parents,
        };
        review_record(
            id,
            RecordKind::ReviewContribution,
            "fabrico11y.review_contribution.v2",
            issuer_review::encode(&ReviewContribution {
                snapshot: snapshot.clone(),
                contribution: encode_contribution(&contribution).unwrap(),
            })
            .unwrap(),
            frontier,
        )
    };
    let a = review_command(
        10,
        "alpha-review",
        21,
        41,
        Kind::Proposal,
        BTreeSet::new(),
        3,
    );
    let b = review_command(
        11,
        "beta-review",
        22,
        42,
        Kind::Proposal,
        BTreeSet::new(),
        3,
    );
    assert!(
        matches!(submit(&address, CORPUS, &a), Response::Error { error } if error == "issuer request denied")
    );
    assert!(
        matches!(submit(&address, ALPHA_REVIEW, &b), Response::Error { error }
        if error == "review contribution attribution mismatch")
    );
    let start_race = Barrier::new(3);
    let (winner, alpha_won) = thread::scope(|scope| {
        let first = scope.spawn(|| {
            start_race.wait();
            submit(&address, ALPHA_REVIEW, &a)
        });
        let second = scope.spawn(|| {
            start_race.wait();
            submit(&address, BETA_REVIEW, &b)
        });
        start_race.wait();
        match (first.join().unwrap(), second.join().unwrap()) {
            (Response::EvidenceRecordIssued { receipt }, Response::Error { error })
                if error == "stale issuer frontier" =>
            {
                (receipt, true)
            }
            (Response::Error { error }, Response::EvidenceRecordIssued { receipt })
                if error == "stale issuer frontier" =>
            {
                (receipt, false)
            }
            other => panic!("unexpected review admission outcome: {other:?}"),
        }
    });
    assert_eq!(winner.ordinal, 4);
    let (mut retry, retry_token) = if alpha_won {
        (b, BETA_REVIEW)
    } else {
        (a, ALPHA_REVIEW)
    };
    retry.expected_frontier = 4;
    let Response::EvidenceRecordIssued { receipt: alternate } =
        submit(&address, retry_token, &retry)
    else {
        panic!("stale contributor could not retry at the new frontier");
    };
    assert_eq!(alternate.ordinal, 5);

    let dissent_kind = Kind::Custom {
        namespace: "fabric.review.v1".into(),
        name: "objection".into(),
    };
    let dissent = review_command(
        12,
        "beta-review",
        22,
        42,
        dissent_kind.clone(),
        BTreeSet::from([ContributionId([10; 32]), ContributionId([11; 32])]),
        5,
    );
    let Response::EvidenceRecordIssued {
        receipt: dissent_receipt,
    } = submit(&address, BETA_REVIEW, &dissent)
    else {
        panic!("failed to retain attributed objection");
    };
    assert_eq!(dissent_receipt.ordinal, 6);
    let dissent_ref = IssuedRef::from(&dissent_receipt);
    let primary_ref = IssuedRef::from(&winner);
    let alternate_ref = IssuedRef::from(&alternate);
    let mut seal = ReviewSeal {
        snapshot: snapshot.clone(),
        previous: None,
        sequence: 0,
        inputs: vec![
            primary_ref.clone(),
            alternate_ref.clone(),
            dissent_ref.clone(),
        ],
        objections: vec![],
    };
    let seal_command = |id, seal: &ReviewSeal, frontier| {
        review_record(
            id,
            RecordKind::ReviewSeal,
            "fabrico11y.review_seal.v1",
            issuer_review::encode(seal).unwrap(),
            frontier,
        )
    };
    let missing_objection = seal_command(13, &seal, 6);
    assert!(
        matches!(submit(&address, FREEZE, &missing_objection), Response::Error { error }
        if error == "review seal does not retain the issued inputs and objections")
    );
    seal.objections.push(dissent_ref.clone());
    let first_seal = seal_command(14, &seal, 6);
    assert!(
        matches!(submit(&address, ALPHA_REVIEW, &first_seal), Response::Error { error }
        if error == "issuer request denied")
    );
    let Response::EvidenceRecordIssued {
        receipt: first_seal_receipt,
    } = submit(&address, FREEZE, &first_seal)
    else {
        panic!("failed to seal the opposing proposals and objection");
    };
    assert_eq!(first_seal_receipt.ordinal, 7);
    let first_seal_ref = IssuedRef::from(&first_seal_receipt);
    let acceptance_command = |id, decision: &ProposalAcceptance, frontier| {
        review_record(
            id,
            RecordKind::ProposalAcceptance,
            "fabrico11y.proposal_acceptance.v1",
            issuer_review::encode(decision).unwrap(),
            frontier,
        )
    };
    let mut decision = ProposalAcceptance {
        snapshot: snapshot.clone(),
        previous: None,
        seal: first_seal_ref.clone(),
        proposal: dissent_ref,
    };
    let not_a_proposal = acceptance_command(15, &decision, 7);
    assert!(
        matches!(submit(&address, ALPHA_REVIEW, &not_a_proposal), Response::Error { error }
        if error == "acceptance does not select a sealed proposal head")
    );
    let (alpha_proposal, beta_proposal) = if alpha_won {
        (primary_ref, alternate_ref)
    } else {
        (alternate_ref, primary_ref)
    };
    decision.proposal = alpha_proposal;
    let accept_alpha = acceptance_command(16, &decision, 7);
    decision.proposal = beta_proposal;
    let accept_beta = acceptance_command(17, &decision, 7);
    assert!(
        matches!(submit(&address, FREEZE, &accept_alpha), Response::Error { error }
        if error == "issuer request denied")
    );
    let race = Barrier::new(3);
    let (original_decision_receipt, original_command, original_token) = thread::scope(|scope| {
        let alpha = scope.spawn(|| {
            race.wait();
            drop_reply(
                &address,
                ALPHA_REVIEW,
                &Request::IssueEvidenceRecord {
                    request: accept_alpha.clone(),
                },
            )
        });
        let beta = scope.spawn(|| {
            race.wait();
            drop_reply(
                &address,
                BETA_REVIEW,
                &Request::IssueEvidenceRecord {
                    request: accept_beta.clone(),
                },
            )
        });
        race.wait();
        match (alpha.join().unwrap(), beta.join().unwrap()) {
            (Response::EvidenceRecordIssued { receipt }, Response::Error { error })
                if error == "stale issuer frontier" =>
            {
                (receipt, &accept_alpha, ALPHA_REVIEW)
            }
            (Response::Error { error }, Response::EvidenceRecordIssued { receipt })
                if error == "stale issuer frontier" =>
            {
                (receipt, &accept_beta, BETA_REVIEW)
            }
            result => panic!("unexpected accepted-decision race: {result:?}"),
        }
    });
    assert_eq!(original_decision_receipt.ordinal, 8);
    let addition = review_command(
        18,
        "alpha-review",
        21,
        41,
        Kind::Proposal,
        BTreeSet::from([ContributionId([10; 32]), ContributionId([11; 32])]),
        8,
    );
    let Response::EvidenceRecordIssued {
        receipt: new_proposal,
    } = submit(&address, ALPHA_REVIEW, &addition)
    else {
        panic!("failed to issue the next proposal after the lost reply");
    };
    assert_eq!(new_proposal.ordinal, 9);
    seal.previous = Some(first_seal_ref);
    seal.sequence = 1;
    seal.inputs.push(IssuedRef::from(&new_proposal));
    let reopened = seal_command(19, &seal, 9);
    let Response::EvidenceRecordIssued {
        receipt: reopened_receipt,
    } = submit(&address, FREEZE, &reopened)
    else {
        panic!("failed to reopen review with the retained objection");
    };
    assert_eq!(reopened_receipt.ordinal, 10);
    decision.previous = Some(IssuedRef::from(&original_decision_receipt));
    decision.seal = IssuedRef::from(&reopened_receipt);
    decision.proposal = IssuedRef::from(&new_proposal);
    let accepted_later = acceptance_command(20, &decision, 10);
    let Response::EvidenceRecordIssued { receipt: latest } =
        submit(&address, ALPHA_REVIEW, &accepted_later)
    else {
        panic!("failed to accept at the reopened boundary");
    };
    assert_eq!(latest.ordinal, 11);
    let read_dissent = Request::ReadIssuedEvidenceRecord {
        request: ReadRecord {
            kind: RecordKind::ReviewContribution,
            ordinal: dissent_receipt.ordinal,
            receiver: authority.clone(),
            scope: roster.scope.clone(),
            restore_epoch: 1,
            record_sha256: dissent_receipt.record_sha256,
        },
    };
    let read = Request::ReadIssuedEvidenceRecord {
        request: ReadRecord {
            kind: RecordKind::FrozenSnapshot,
            ordinal: original.ordinal,
            receiver: authority.clone(),
            scope: roster.scope.clone(),
            restore_epoch: 1,
            record_sha256: original.record_sha256,
        },
    };
    stop.store(true, Ordering::Release);
    worker.join().unwrap();
    drop(ledger);
    let (address, stop, worker, _) = start();
    assert!(
        matches!(submit(&address, FREEZE, &first), Response::EvidenceRecordIssued { receipt } if receipt == original)
    );
    let Response::IssuedEvidenceRecord { readback } = exchange(&address, FREEZE, &read) else {
        panic!("failed to read initial view after restart");
    };
    assert_eq!(readback.receipt, original);
    assert_eq!(readback.canonical_record, first.canonical_record);
    assert_eq!(
        FrozenSnapshotBinding::decode(&readback.canonical_record).unwrap(),
        initial_binding
    );
    assert!(matches!(
        exchange(&address, NODE, &read),
        Response::Error { .. }
    ));
    let Response::IssuedEvidenceRecord { readback } =
        exchange(&address, ALPHA_REVIEW, &read_dissent)
    else {
        panic!("authorized peer could not read the objection after reopen");
    };
    assert_eq!(readback.receipt, dissent_receipt);
    assert_eq!(readback.canonical_record, dissent.canonical_record);
    let binding: ReviewContribution = issuer_review::decode(&readback.canonical_record).unwrap();
    assert_eq!(binding.snapshot, snapshot);
    let restored = decode_contribution(&binding.contribution).unwrap();
    assert_eq!(restored.kind, dissent_kind);
    assert_eq!(restored.team, Some(TeamId([42; 32])));
    assert_eq!(
        restored.parents,
        BTreeSet::from([ContributionId([10; 32]), ContributionId([11; 32])])
    );
    assert!(matches!(submit(&address, original_token, original_command),
        Response::EvidenceRecordIssued { receipt } if receipt == original_decision_receipt));
    let read_review =
        |receipt: &fabric_evidence::issuer::Receipt| Request::ReadIssuedEvidenceRecord {
            request: ReadRecord {
                kind: receipt.kind,
                ordinal: receipt.ordinal,
                receiver: authority.clone(),
                scope: roster.scope.clone(),
                restore_epoch: 1,
                record_sha256: receipt.record_sha256,
            },
        };
    for (receipt, expected) in [
        (&first_seal_receipt, &first_seal),
        (&reopened_receipt, &reopened),
        (&original_decision_receipt, original_command),
        (&latest, &accepted_later),
    ] {
        let Response::IssuedEvidenceRecord { readback } =
            exchange(&address, BETA_REVIEW, &read_review(receipt))
        else {
            panic!("authorized peer could not recover an issued review record");
        };
        assert_eq!(&readback.receipt, receipt);
        assert_eq!(readback.canonical_record, expected.canonical_record);
    }
    // Construct an inert portable graph from exact receiver readbacks, then
    // independently reauthorize every receipt through the live TCP endpoint.
    let handoff_receipts = [
        &original,
        &updated,
        &winner,
        &alternate,
        &dissent_receipt,
        &first_seal_receipt,
        &original_decision_receipt,
        &new_proposal,
        &reopened_receipt,
        &latest,
    ];
    let mut readbacks = Vec::new();
    for receipt in handoff_receipts {
        let Response::IssuedEvidenceRecord { readback } =
            exchange(&address, BETA_REVIEW, &read_review(receipt))
        else {
            panic!("authorized handoff reader could not fetch exact receipt");
        };
        assert_eq!(readback.receipt.policy_sha256, policy_digest);
        readbacks.push(readback);
    }
    let handoff = ReviewHandoff {
        version: 1,
        receiver: authority.clone(),
        scope: roster.scope.clone(),
        restore_epoch: 1,
        initial: IssuedRef::from(&original),
        supplement: IssuedRef::from(&updated),
        decision: IssuedRef::from(&latest),
        records: readbacks,
    };
    let portable = issuer_review::export_handoff(&handoff).unwrap();
    let portable_digest: [u8; 32] = Sha256::digest(&portable).into();
    run_fresh_handoff_child(
        root.path(),
        &address,
        &portable,
        portable_digest,
        policy_digest,
    );
    let verified = issuer_review::verify_handoff(&portable, portable_digest, |request| {
        match exchange(
            &address,
            BETA_REVIEW,
            &Request::ReadIssuedEvidenceRecord { request },
        ) {
            Response::IssuedEvidenceRecord { readback } => Ok(readback),
            _ => Err(fabric_evidence::issuer::Error::Denied),
        }
    })
    .unwrap();
    assert_eq!(
        verified.initial().snapshot_result,
        initial_binding.snapshot_result
    );
    assert_eq!(
        verified.supplement().snapshot_result,
        supplement_binding.snapshot_result
    );
    let decoded_initial = DurableSnapshot::from_result(
        ApplicationResult::decode_bounded(&verified.initial().snapshot_result).unwrap(),
    )
    .unwrap();
    let decoded_supplement = DurableSnapshot::from_result(
        ApplicationResult::decode_bounded(&verified.supplement().snapshot_result).unwrap(),
    )
    .unwrap();
    assert_eq!(decoded_initial.payload().cutoff, initial.payload().cutoff);
    assert_eq!(
        decoded_supplement.payload().cutoff,
        supplement.payload().cutoff
    );
    assert_eq!(decoded_initial.payload().cases.len(), 8);
    assert_eq!(decoded_supplement.payload().cases.len(), 8);
    assert_eq!(verified.seals().len(), 2);
    assert!(
        verified
            .seals()
            .iter()
            .all(|seal| seal.objections == vec![IssuedRef::from(&dissent_receipt)])
    );
    assert_eq!(verified.as_of_issuer_ordinal(), latest.ordinal);
    assert_eq!(
        verified.selected_decision().seal,
        IssuedRef::from(&reopened_receipt)
    );
    let mut historical = handoff.clone();
    historical.decision = IssuedRef::from(&original_decision_receipt);
    historical
        .records
        .retain(|record| record.receipt.ordinal <= historical.decision.ordinal);
    let earlier = issuer_review::export_handoff(&historical).unwrap();
    let historical =
        issuer_review::verify_handoff(&earlier, Sha256::digest(&earlier).into(), |request| {
            match exchange(
                &address,
                BETA_REVIEW,
                &Request::ReadIssuedEvidenceRecord { request },
            ) {
                Response::IssuedEvidenceRecord { readback } => Ok(readback),
                _ => Err(fabric_evidence::issuer::Error::Denied),
            }
        })
        .unwrap();
    assert_eq!(
        historical.as_of_issuer_ordinal(),
        original_decision_receipt.ordinal
    );
    assert_eq!(
        historical.selected_decision().seal,
        IssuedRef::from(&first_seal_receipt)
    );
    assert_eq!(
        historical.seals()[0].objections,
        vec![IssuedRef::from(&dissent_receipt)]
    );
    let dissent_verified = verified
        .handoff()
        .records
        .iter()
        .find(|r| r.receipt == dissent_receipt)
        .unwrap();
    let dissent_binding: ReviewContribution =
        issuer_review::decode(&dissent_verified.canonical_record).unwrap();
    let dissent_content = decode_contribution(&dissent_binding.contribution).unwrap();
    assert_eq!(dissent_content.team, Some(TeamId([42; 32])));
    assert_eq!(dissent_content.kind, dissent_kind);
    if let Some(path) = std::env::var_os("FABRIC_TEST_REVIEW_HANDOFF_PATH") {
        use std::fs::OpenOptions;
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .unwrap();
        output.write_all(&portable).unwrap();
        output.sync_all().unwrap();
    }
    let mut tampered = portable.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 1;
    assert!(
        issuer_review::verify_handoff(&tampered, portable_digest, |_| {
            panic!("tampered portable bytes must fail before authority lookup")
        })
        .is_err()
    );
    let mut omitted = handoff.clone();
    omitted
        .records
        .retain(|record| record.receipt != dissent_receipt);
    let omitted_bytes = issuer_review::export_handoff(&omitted).unwrap();
    assert!(
        issuer_review::verify_handoff(
            &omitted_bytes,
            Sha256::digest(&omitted_bytes).into(),
            |_| { panic!("an incomplete sealed review graph must fail before authority lookup") }
        )
        .is_err()
    );
    assert!(
        issuer_review::verify_handoff(&portable, portable_digest, |request| {
            match exchange(
                &address,
                NODE,
                &Request::ReadIssuedEvidenceRecord { request },
            ) {
                Response::IssuedEvidenceRecord { readback } => Ok(readback),
                _ => Err(fabric_evidence::issuer::Error::Denied),
            }
        })
        .is_err()
    );
    let mut aliased = handoff.clone();
    aliased.records[4].receipt.principal = "other-principal".into();
    let aliased_bytes = issuer_review::export_handoff(&aliased).unwrap();
    assert!(
        issuer_review::verify_handoff(
            &aliased_bytes,
            Sha256::digest(&aliased_bytes).into(),
            |request| {
                match exchange(
                    &address,
                    BETA_REVIEW,
                    &Request::ReadIssuedEvidenceRecord { request },
                ) {
                    Response::IssuedEvidenceRecord { readback } => Ok(readback),
                    _ => Err(fabric_evidence::issuer::Error::Denied),
                }
            }
        )
        .is_err()
    );
    let mut wrong_epoch = handoff.clone();
    wrong_epoch.restore_epoch = 2;
    wrong_epoch
        .records
        .iter_mut()
        .for_each(|r| r.receipt.restore_epoch = 2);
    let wrong_epoch_bytes = issuer_review::export_handoff(&wrong_epoch).unwrap();
    assert!(
        issuer_review::verify_handoff(
            &wrong_epoch_bytes,
            Sha256::digest(&wrong_epoch_bytes).into(),
            |request| {
                match exchange(
                    &address,
                    BETA_REVIEW,
                    &Request::ReadIssuedEvidenceRecord { request },
                ) {
                    Response::IssuedEvidenceRecord { readback } => Ok(readback),
                    _ => Err(fabric_evidence::issuer::Error::Denied),
                }
            }
        )
        .is_err()
    );
    stop.store(true, Ordering::Release);
    worker.join().unwrap();
}

fn drop_reply(address: &str, credential: &str, request: &Request) -> Response {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_address = listener.local_addr().unwrap().to_string();
    let deadline = Instant::now() + Duration::from_secs(10);
    thread::scope(|scope| {
        let proxy = scope.spawn(move || {
            let (mut client, _) = listener.accept().unwrap();
            let mut server = TcpStream::connect(address).unwrap();
            for forward in [true, false, true, true] {
                let bytes = canonical::read_frame(
                    if forward { &mut client } else { &mut server },
                    deadline,
                )
                .unwrap();
                canonical::write_frame(
                    if forward { &mut server } else { &mut client },
                    &bytes,
                    deadline,
                )
                .unwrap();
            }
            let response = canonical::read_frame(&mut server, deadline).unwrap();
            serde_json::from_slice(&response).unwrap()
        });
        assert!(canonical::exchange(&proxy_address, credential, request, deadline).is_err());
        proxy.join().unwrap()
    })
}

/// Run only inside the explicitly created, private bounded FUSE fixture.
#[test]
#[ignore = "requires guarded private bounded filesystem mount"]
fn issuer_bounded_filesystem_full_preserves_receipt() {
    use crate::issuer_config::{IssuerPrincipal, IssuerProvision, IssuerScope};
    use fabric_corpus::{Kind, RevisionBody, SourceClaim};
    use fabric_evidence::issuer::{ReadRecord, RecordKind, Request as Issue, RetainedSource};
    use std::{collections::BTreeSet, io::Write, os::unix::fs::MetadataExt};
    const ISSUER: &str = "bounded-fixture-issuer-secret";
    let mount = PathBuf::from(
        std::env::var_os("FABRIC_ISSUER_BOUNDED_MOUNT").expect("explicit private mount required"),
    );
    let resolved = mount.canonicalize().expect("mount must exist");
    assert_eq!(mount, resolved, "mount must be canonical and not a symlink");
    let parent = mount.parent().expect("mount parent");
    let parent_name = parent
        .file_name()
        .and_then(|s| s.to_str())
        .expect("fixture name");
    assert_eq!(parent.parent(), Some(Path::new("/data/tmp")));
    assert!(
        parent_name.starts_with("issuer-fs-preflight.")
            && parent_name.len() > "issuer-fs-preflight.".len()
    );
    assert_eq!(mount.file_name().unwrap(), "mount");
    let uid = rustix::process::getuid().as_raw();
    let meta = fs::symlink_metadata(parent).unwrap();
    assert!(
        meta.is_dir()
            && !meta.file_type().is_symlink()
            && meta.uid() == uid
            && meta.mode() & 0o077 == 0
    );
    assert_eq!(fs::symlink_metadata(&mount).unwrap().uid(), uid);
    let image = parent.join("fs.img");
    let meta = fs::symlink_metadata(&image).unwrap();
    assert!(meta.is_file() && !meta.file_type().is_symlink() && meta.uid() == uid);
    assert_eq!(meta.len(), 64 * 1024 * 1024);
    assert!(meta.blocks() * 512 >= meta.len());
    let mount_str = mount.to_str().unwrap();
    let image_str = image.to_str().unwrap();
    assert!(
        !mount_str.chars().any(|c| c.is_whitespace() || c == '\\')
            && !image_str.chars().any(|c| c.is_whitespace() || c == '\\')
    );
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").unwrap();
    let matching = mountinfo
        .lines()
        .filter(|line| {
            let Some((left, right)) = line.split_once(" - ") else {
                return false;
            };
            let path = left.split_whitespace().nth(4);
            let mut fields = right.split_whitespace();
            path == Some(mount_str)
                && fields.next() == Some("fuse.ext4")
                && fields.next() == Some(image_str)
        })
        .count();
    assert_eq!(matching, 1, "must be exact private FUSE image mount");
    let initial_fs = rustix::fs::statvfs(&mount).unwrap();
    let block = initial_fs.f_frsize.max(initial_fs.f_bsize);
    assert!(initial_fs.f_blocks.saturating_mul(block) <= 64 * 1024 * 1024);
    assert!(initial_fs.f_bavail.saturating_mul(block) >= 8 * 1024 * 1024);
    let root = tempfile::Builder::new()
        .prefix("issuer-native-")
        .tempdir_in(&mount)
        .unwrap()
        .keep();
    println!(
        "fixture_path={} initial_free={}",
        root.display(),
        initial_fs.f_bavail * block
    );
    let mut config = config(&root);
    config.quota_bytes = 512 * 1024 * 1024;
    let credential = root.join("issuer");
    fs::write(&credential, ISSUER).unwrap();
    fs::set_permissions(&credential, fs::Permissions::from_mode(0o600)).unwrap();
    let profile = IssuerProvision {
        restore_epoch: 1,
        policy_sha256: [0x38; 32],
        physical_reserve_bytes: 1 << 20,
        aggregate_bytes: 1 << 20,
        rosters: vec![],
        scopes: vec![IssuerScope {
            name: "research".into(),
            allowed_origin: "origin".into(),
            max_bytes: 1 << 19,
            max_rows: 8,
            principals: vec![IssuerPrincipal {
                name: "reviewer".into(),
                credential_generation: 1,
                credential_file: credential,
                can_submit_corpus: true,
                can_freeze_snapshot: false,
                can_seal_review: false,
                can_accept_review: false,
                review_author: None,
                disclose_receipts: true,
            }],
        }],
    };
    let start = || {
        let server =
            Server::open_with_issuer(config.clone(), profile.clone()).expect("issuer server open");
        let address = server.address();
        let stop = server.stop_handle();
        let ledger = server.ledger.clone();
        let task = thread::spawn(move || server.serve());
        (address, stop, ledger, task)
    };
    let (address, stop, ledger, task) = start();
    let authority = match exchange(&address, READER, &Request::Progress) {
        Response::Progress { authority, .. } => authority,
        _ => panic!("progress refused"),
    };
    let source = proposal(1, 'f');
    let source_sha256: [u8; 32] = Sha256::digest(source.as_bytes()).into();
    assert!(matches!(
        exchange(
            &address,
            NODE,
            &Request::Ingest {
                origin: "origin".into(),
                records: vec![ForwardRecord {
                    source_id: 1,
                    raw: source
                }]
            }
        ),
        Response::Committed { through: 1, .. }
    ));
    let body = |text: &str, parents| RevisionBody {
        object_id: "investigation".into(),
        kind: Kind::Observation,
        text: text.into(),
        parents,
        sources: vec![SourceClaim::Captured {
            capture_id: "origin:1".into(),
            artifact_sha256: source_sha256,
            locator: "fabric:origin/1".into(),
            parser: "canonical-json-v3".into(),
        }],
        extensions: BTreeMap::new(),
    };
    let command = |id: &str, frontier, body: &RevisionBody| Issue {
        kind: RecordKind::Revision,
        receiver: authority.clone(),
        scope: "research".into(),
        restore_epoch: 1,
        command_id: id.into(),
        expected_frontier: frontier,
        canonical_record: body.canonical_bytes().unwrap(),
        source: RetainedSource {
            origin: "origin".into(),
            source_id: 1,
            sha256: source_sha256,
        },
    };
    let first_body = body("initial", BTreeSet::new());
    let first = command("initial", 0, &first_body);
    let submit = |address: &str, request: Issue| {
        exchange(address, ISSUER, &Request::IssueEvidenceRecord { request })
    };
    let saved = match submit(&address, first.clone()) {
        Response::EvidenceRecordIssued { receipt } => receipt,
        _ => panic!("initial issuance refused"),
    };
    assert_eq!(saved.ordinal, 1);
    let next = command(
        "after-full",
        1,
        &body(
            &"x".repeat(32 * 1024),
            BTreeSet::from([saved.record_sha256]),
        ),
    );
    assert!(next.canonical_record.len() < fabric_evidence::issuer::MAX_RECORD_BYTES);
    let stats = ledger.lock().unwrap().test_issuer_storage_stats();
    println!(
        "sqlite_pre_full page_count={} max_page_count={} freelist={} page_size={} frontier={} used={}",
        stats.0, stats.1, stats.2, stats.3, stats.4, stats.5
    );
    assert_eq!(stats.4, 1);
    assert!(stats.1 > stats.0 + 128 && stats.2 * stats.3 < next.canonical_record.len() as u64);
    assert!(stats.5 + next.canonical_record.len() as u64 + 4096 < profile.scopes[0].max_bytes);
    let filler = root.join("filler.bin");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&filler)
        .unwrap();
    let chunk = [0xa5u8; 65536];
    let mut written = 0u64;
    let enospc = loop {
        assert!(
            written <= 64 * 1024 * 1024,
            "no physical ENOSPC within bound"
        );
        match file.write(&chunk) {
            Ok(0) => panic!("zero-length filler write"),
            Ok(n) => written += n as u64,
            Err(e) if e.raw_os_error() == Some(28) => break e,
            Err(e) => panic!("unexpected filler error: {e}"),
        }
    };
    let sync_result = file.sync_all();
    let filler_metadata = file.metadata().unwrap();
    println!(
        "filler_enospc={} written={} allocated={} sync={:?}",
        enospc.raw_os_error().unwrap(),
        written,
        filler_metadata.blocks() * 512,
        sync_result.as_ref().err().and_then(|e| e.raw_os_error())
    );
    drop(file);
    let full_fs = rustix::fs::statvfs(&mount).unwrap();
    let available = full_fs.f_bavail.saturating_mul(block);
    println!("filesystem_full_available={available}");
    assert!(
        available < next.canonical_record.len() as u64,
        "remaining blocks must be smaller than the next record"
    );
    assert!(filler_metadata.blocks() * 512 > 0);
    let before = ledger::issuer_sqlite_full_count();
    let failure = submit(&address, next.clone());
    let after = ledger::issuer_sqlite_full_count();
    println!("issuer_sqlite_full_counter_before={before} after={after}");
    assert!(
        matches!(failure, Response::Error { .. }) && after == before + 1,
        "issuer did not report SQLite FULL at its write boundary"
    );
    let read = Request::ReadIssuedEvidenceRecord {
        request: ReadRecord {
            kind: RecordKind::Revision,
            ordinal: saved.ordinal,
            receiver: authority.clone(),
            scope: "research".into(),
            restore_epoch: 1,
            record_sha256: saved.record_sha256,
        },
    };
    assert!(
        matches!(exchange(&address, ISSUER, &read), Response::IssuedEvidenceRecord { readback } if readback.receipt == saved)
    );
    assert!(
        matches!(submit(&address, first.clone()), Response::EvidenceRecordIssued { receipt } if receipt == saved)
    );
    let after_full = ledger.lock().unwrap().test_issuer_storage_stats();
    assert_eq!((after_full.4, after_full.5), (1, stats.5));
    assert_eq!(ledger.lock().unwrap().test_issuer_failed_command_count(), 0);
    stop.store(true, Ordering::SeqCst);
    task.join().unwrap().unwrap();
    drop(ledger);
    println!("reopen_with_filler_retained=starting");
    let (address, stop, ledger, task) = start();
    assert!(
        matches!(exchange(&address, ISSUER, &read), Response::IssuedEvidenceRecord { readback } if readback.receipt == saved)
    );
    assert!(
        matches!(submit(&address, first), Response::EvidenceRecordIssued { receipt } if receipt == saved)
    );
    assert_eq!(ledger.lock().unwrap().test_issuer_storage_stats().4, 1);
    assert_eq!(ledger.lock().unwrap().test_issuer_failed_command_count(), 0);
    fs::remove_file(&filler).unwrap();
    let released = rustix::fs::statvfs(&mount).unwrap();
    println!(
        "after_filler_removal_available={}",
        released.f_bavail * block
    );
    assert!(released.f_bavail > 0);
    assert!(
        matches!(submit(&address, next), Response::EvidenceRecordIssued { receipt } if receipt.ordinal == 2)
    );
    stop.store(true, Ordering::SeqCst);
    task.join().unwrap().unwrap();
    drop(ledger);
    fs::remove_dir_all(&root).unwrap();
    println!("issuer_full_receipt_reopen_retry=passed");
}

// Inputs are deliberately private, bounded and opened without following symlinks.
fn private_handoff_bytes(path: &Path, limit: usize) -> Vec<u8> {
    use std::io::Read;
    assert!(path.is_absolute());
    let fd = rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::NONBLOCK
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .expect("private handoff input unavailable");
    let mut file = fs::File::from(fd);
    let meta = file.metadata().unwrap();
    assert!(
        meta.is_file()
            && meta.uid() == rustix::process::getuid().as_raw()
            && meta.mode() & 0o077 == 0
            && meta.len() <= limit as u64
    );
    let mut bytes = Vec::new();
    (&mut file)
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .unwrap();
    assert!(bytes.len() <= limit);
    bytes
}
fn private_handoff_digest(path: &Path) -> [u8; 32] {
    let bytes = private_handoff_bytes(path, 64);
    assert_eq!(
        bytes.len(),
        64,
        "digest must be 64 lowercase hexadecimal bytes"
    );
    assert!(
        bytes
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
    );
    let mut digest = [0; 32];
    for (index, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
        digest[index] = u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap();
    }
    digest
}
fn write_private_handoff(path: &Path, bytes: &[u8]) {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    file.write_all(bytes).unwrap();
    file.sync_all().unwrap();
}
fn run_fresh_handoff_child(
    root: &Path,
    address: &str,
    portable: &[u8],
    digest: [u8; 32],
    policy: [u8; 32],
) {
    use std::process::{Child, Command, Stdio};
    struct Reap(Child);
    impl Drop for Reap {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let handoff_path = root.join("fresh-review-handoff.json");
    let digest_path = root.join("fresh-review-handoff.sha256");
    let policy_path = root.join("fresh-review-policy.sha256");
    let hex = |bytes: &[u8; 32]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    write_private_handoff(&handoff_path, portable);
    write_private_handoff(&digest_path, hex(&digest).as_bytes());
    write_private_handoff(&policy_path, hex(&policy).as_bytes());
    let mut child = Reap(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "acceptance_tests::fresh_issuer_review_handoff_child",
                "--ignored",
            ])
            .env_clear()
            .env("FABRIC_HANDOFF_CHILD_ADDRESS", address)
            .env("FABRIC_HANDOFF_CHILD_DATA", &handoff_path)
            .env("FABRIC_HANDOFF_CHILD_DIGEST", &digest_path)
            .env("FABRIC_HANDOFF_CHILD_POLICY", &policy_path)
            .env("FABRIC_HANDOFF_CHILD_CREDENTIAL", root.join("beta-review"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(status.success(), "fresh handoff child failed: {status}");
            break;
        }
        assert!(Instant::now() < deadline, "fresh handoff child timed out");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
#[ignore = "launched only by the bounded parent handoff fixture"]
fn fresh_issuer_review_handoff_child() {
    use fabric_colloquium::{
        ActorId, ContributionId, Kind, PrincipalId, TeamId, portable::decode_contribution,
    };
    use fabric_evidence::{
        issuer::RecordKind,
        issuer_review::{self, IssuedRef, ReviewContribution},
    };
    use sha2::{Digest, Sha256};
    use std::collections::BTreeSet;
    let path = |name| PathBuf::from(std::env::var_os(name).expect("explicit private child input"));
    let data = private_handoff_bytes(
        &path("FABRIC_HANDOFF_CHILD_DATA"),
        issuer_review::MAX_HANDOFF_BYTES,
    );
    let digest = private_handoff_digest(&path("FABRIC_HANDOFF_CHILD_DIGEST"));
    let policy = private_handoff_digest(&path("FABRIC_HANDOFF_CHILD_POLICY"));
    let credential = fabric::query::read_credential_file(&path("FABRIC_HANDOFF_CHILD_CREDENTIAL"))
        .expect("private child credential");
    let address = std::env::var("FABRIC_HANDOFF_CHILD_ADDRESS").unwrap();
    let socket: std::net::SocketAddr = address.parse().unwrap();
    assert!(socket.ip().is_loopback() && socket.port() != 0);
    let mut checked = 0usize;
    let verified = issuer_review::verify_handoff(&data, digest, |request| {
        let response = canonical::exchange(
            &address,
            &credential,
            &Request::ReadIssuedEvidenceRecord { request },
            Instant::now() + Duration::from_secs(10),
        )
        .map_err(|_| fabric_evidence::issuer::Error::Denied)?;
        match response {
            Response::IssuedEvidenceRecord { readback }
                if readback.receipt.policy_sha256 == policy =>
            {
                checked += 1;
                Ok(readback)
            }
            _ => Err(fabric_evidence::issuer::Error::Denied),
        }
    })
    .expect("fresh child could not reauthorize handoff");
    assert_eq!(checked, verified.handoff().records.len());
    assert_eq!(verified.handoff().scope, "investigation");
    assert_eq!(verified.as_of_issuer_ordinal(), 11);
    assert_eq!(verified.selected_decision().seal.ordinal, 10);
    assert_eq!(verified.selected_decision().proposal.ordinal, 9);
    assert_eq!(verified.seals().len(), 2);
    let dissent = verified
        .handoff()
        .records
        .iter()
        .find(|r| r.receipt.ordinal == 6)
        .expect("missing dissent");
    assert_eq!(dissent.receipt.kind, RecordKind::ReviewContribution);
    assert_eq!(dissent.receipt.principal, "beta-review");
    let reference = IssuedRef::from(&dissent.receipt);
    assert!(
        verified
            .seals()
            .iter()
            .all(|seal| seal.objections == vec![reference.clone()])
    );
    let binding: ReviewContribution = issuer_review::decode(&dissent.canonical_record).unwrap();
    let content = decode_contribution(&binding.contribution).unwrap();
    assert_eq!(content.actor, ActorId([22; 32]));
    assert_eq!(content.team, Some(TeamId([42; 32])));
    assert_eq!(
        content.kind,
        Kind::Custom {
            namespace: "fabric.review.v1".into(),
            name: "objection".into()
        }
    );
    assert_eq!(
        content.parents,
        BTreeSet::from([ContributionId([10; 32]), ContributionId([11; 32])])
    );
    let principal = format!(
        "fabric-review-principal-v1\0{}\0{}\0beta-review",
        verified.handoff().receiver,
        verified.handoff().scope
    );
    assert_eq!(
        content.principal,
        PrincipalId(Sha256::digest(principal.as_bytes()).into())
    );
}
