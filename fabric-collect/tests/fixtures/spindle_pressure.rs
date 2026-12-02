use super::*;
use admission_kernel::telemetry::elastic_spendable;
use fabric_core::{DoctorReport, StorageLayout};
use std::collections::BTreeSet;

const MIB: u64 = 1024 * 1024;
const NORMAL_HIGH: u64 = 256 * MIB;
const BEFORE: &str = "pressure.before";
const DURING: &str = "pressure.during";
const AFTER: &str = "pressure.after";

struct ChildLimit {
    unit: String,
    cgroup: PathBuf,
}

impl ChildLimit {
    fn owned() -> Self {
        let unit = std::env::var("FABRIC_TEST_PRESSURE_UNIT").expect("explicit private service");
        let sequence = unit
            .strip_prefix("fabric-234-controlled-")
            .and_then(|value| value.strip_suffix(".service"))
            .expect("reserved fixture unit name");
        assert!(!sequence.is_empty() && sequence.bytes().all(|b| b.is_ascii_digit()));
        let membership = fs::read_to_string("/proc/self/cgroup").unwrap();
        let relative = Path::new(
            membership
                .lines()
                .find_map(|line| line.strip_prefix("0::/"))
                .expect("cgroup v2 membership"),
        );
        assert!(
            relative
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
        );
        assert_eq!(relative.file_name(), Some(OsStr::new(&unit)));
        assert_eq!(
            relative.parent().and_then(Path::file_name),
            Some(OsStr::new("fabrico11y.slice"))
        );
        let cgroup = Path::new("/sys/fs/cgroup").join(relative);
        assert_eq!(number(&cgroup, "memory.high"), Some(NORMAL_HIGH));
        assert_eq!(number(&cgroup, "memory.max"), Some(512 * MIB));
        assert_eq!(number(&cgroup, "memory.swap.max"), Some(0));
        Self { unit, cgroup }
    }

    fn set_high(&self, bytes: u64) {
        assert!(bytes > 0 && bytes <= NORMAL_HIGH);
        let output = Command::new("systemctl")
            .args([
                "--user",
                "--runtime",
                "set-property",
                &self.unit,
                &format!("MemoryHigh={bytes}"),
            ])
            .output()
            .expect("set limit on owned transient child");
        assert!(output.status.success(), "{output:?}");
        assert_eq!(number(&self.cgroup, "memory.high"), Some(bytes));
        assert_eq!(number(&self.cgroup, "memory.max"), Some(512 * MIB));
    }

    fn sample(&self, phase: &str, expected_pressure: bool) {
        assert_eq!(number(&self.cgroup, "memory.swap.current"), Some(0));
        let child_high = number(&self.cgroup, "memory.high").unwrap();
        let child_working = working_set(&self.cgroup);
        let child_threshold = elastic_spendable(child_high);
        assert_eq!(
            child_working >= child_threshold,
            expected_pressure,
            "{phase} working set {child_working}, child limit {child_high}",
        );
        for ancestor in self
            .cgroup
            .ancestors()
            .skip(1)
            .take_while(|path| *path != Path::new("/sys/fs/cgroup"))
        {
            if let Some(limit) = ["memory.high", "memory.max"]
                .into_iter()
                .filter_map(|name| number(ancestor, name))
                .min()
            {
                let working = working_set(ancestor);
                let threshold = elastic_spendable(limit);
                println!("{phase} ancestor={ancestor:?} working={working} threshold={threshold}");
                assert!(working < threshold, "ancestor pressure invalidates control");
            }
        }
        println!(
            "{phase} child_high={child_high} child_working={child_working} child_threshold={child_threshold} pressure={expected_pressure}"
        );
    }
}

fn number(cgroup: &Path, name: &str) -> Option<u64> {
    fs::read_to_string(cgroup.join(name))
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn working_set(cgroup: &Path) -> u64 {
    let charge = number(cgroup, "memory.current").expect("current cgroup charge");
    let inactive: u64 = fs::read_to_string(cgroup.join("memory.stat"))
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix("inactive_file "))
        .expect("inactive file charge")
        .parse()
        .unwrap();
    charge.saturating_sub(inactive)
}

fn until<T>(label: &str, mut observe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(value) = observe() {
            return value;
        }
        assert!(Instant::now() < deadline, "{label} deadline");
        thread::sleep(Duration::from_millis(25));
    }
}

fn doctor(socket: &Path) -> Option<DoctorReport> {
    let DaemonResponse::Doctor(report) = query_daemon_socket(socket, &DaemonRequest::Doctor)?
    else {
        return None;
    };
    assert!(report.daemon_running && report.fabrico11y_slice_confined);
    assert!(report.checks.iter().all(|check| check.passed), "{report:?}");
    assert_eq!(report.dropped_events_total, 0);
    Some(report)
}

fn hot_metrics(socket: &Path) -> Option<Vec<fabric_core::MetricPoint>> {
    match query_daemon_socket(socket, &DaemonRequest::HotMetrics { since_ms: 0 })? {
        DaemonResponse::HotMetrics { points } => Some(points),
        other => panic!("unexpected hot-ring result: {other:?}"),
    }
}

fn parquet_files(partition: &Path) -> BTreeSet<PathBuf> {
    fs::read_dir(partition)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| {
            entry.path().extension() == Some(OsStr::new("parquet"))
                && entry.file_type().unwrap().is_file()
        })
        .map(|entry| entry.path())
        .collect()
}

fn assert_durable(
    runtime: &tokio::runtime::Runtime,
    layout: &StorageLayout,
    origin: &str,
    record: &(u64, Vec<u8>),
    name: &str,
) {
    let observation = decode_versioned(&record.1).unwrap();
    let identity = observation.identity();
    let key = SpindleProvenance {
        origin: origin.to_owned(),
        record_id: record.0,
        producer: identity.producer.clone(),
        generation: identity.generation.clone(),
        sequence: identity.sequence,
    };
    let timestamp = (observation.timestamp_ns() / 1_000_000) as i64;
    assert!(
        runtime
            .block_on(probe_spindle_projection(
                layout,
                QueryDomain::Metrics,
                timestamp,
                &key
            ))
            .expect("exact projection probe"),
        "pressure durability oracle: missing exact retained metric {name}, record {}",
        key.record_id,
    );
}

#[test]
#[ignore = "requires an owned collected cgroup and disk fixture"]
fn hot_eviction_preserves_spindle_and_durable_projection() {
    let limit = ChildLimit::owned();
    let root = non_tmp_test_root();
    let socket_dir = root.path().join("sock");
    create_private_dir(&socket_dir);
    let spindle_sock = socket_dir.join("spindle.sock");
    let spool = root.path().join("sp");
    let collector_data = root.path().join("cd");
    let collector_tmp = root.path().join("ct");
    create_private_dir(&collector_tmp);
    let origin = spindle::custody::Store::open(&spool, 16 * MIB)
        .unwrap()
        .origin()
        .to_owned();
    let mut spindle = spindle::Daemon::open(spindle::Config {
        socket: spindle_sock.clone(),
        storage: spool,
        quota_bytes: 16 * MIB,
        forwarding: None,
        max_connections: 8,
        client_timeout_ms: 1000,
        files: Vec::new(),
        journal: None,
        host: None,
    })
    .unwrap();
    let stack = StackGuard {
        spindle_sock: spindle_sock.clone(),
        server_stop: Arc::new(AtomicBool::new(false)),
        spindle_thread: Some(thread::spawn(move || spindle.run())),
        server_thread: None,
    };
    until("Spindle startup", || {
        transport::request(
            &spindle_sock,
            &Request::Status,
            Instant::now() + Duration::from_millis(250),
        )
        .ok()
    });
    let mut sdk = SdkConfig::local(spindle_sock.clone(), "pressure-fixture".into()).unwrap();
    sdk.delivery_timeout = Duration::from_secs(2);
    let client = Client::new(sdk).unwrap();
    let now = chrono::Utc::now();
    let timestamp = u64::try_from(now.timestamp_nanos_opt().unwrap()).unwrap();
    let submit = |name: &str, id: u64| {
        assert!(matches!(
            client.try_record(
                Data::Metric {
                    name: name.into(),
                    unit: "count".into(),
                    value: id as f64,
                    metric_type: MetricType::Gauge,
                    reset: false,
                },
                timestamp,
            ),
            Admission::Accepted { sequence } if sequence == id
        ));
        assert_eq!(
            client
                .flush(Instant::now() + Duration::from_secs(5))
                .unwrap()
                .unwrap()
                .id,
            id
        );
    };
    let raw = || {
        transport::read_raw_for_origin_batch(
            &spindle_sock,
            &origin,
            0,
            4,
            Instant::now() + Duration::from_secs(2),
        )
        .expect("read immediate original-byte page from the same Spindle origin")
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let layout = validated_storage_layout(&collector_data).unwrap();
    let socket = layout.state_dir().join("daemon.sock");
    let partition = layout
        .olap_domain_dir("metrics")
        .join(format!("dt={}", now.format("%Y-%m-%d")));
    submit(BEFORE, 1);
    let first_raw = raw();
    assert_eq!(first_raw.len(), 1);
    let collector = runtime.spawn(run_spindle_only_daemon(DaemonConfig {
        data_dir: collector_data,
        tmp_dir: collector_tmp,
        interval_ms: 250,
        max_ticks: Some(60),
        ring_budget_bytes: (2 * MIB) as usize,
        max_disk_bytes: 64 * MIB,
        spindle_socket: Some(spindle_sock.clone()),
        runtime_dir: None,
    }));
    let frontier = || {
        let value = CatalogStore::read_spindle_projection_frontier(
            &layout,
            Instant::now() + Duration::from_millis(500),
        )
        .expect("read bound collector frontier");
        assert_eq!(value.origin.as_deref(), Some(origin.as_str()));
        value.record_id
    };
    until("healthy hot metric and published frontier", || {
        let health = doctor(&socket)?;
        let hot = hot_metrics(&socket)?;
        (health.healthy && hot.iter().any(|point| point.name == BEFORE) && frontier() == 1)
            .then_some(())
    });
    limit.sample("healthy", false);
    let before_files = parquet_files(&partition);
    let working = working_set(&limit.cgroup);
    let reduced_high = (working * 6 / 5).div_ceil(4096) * 4096;
    assert!(working < reduced_high && reduced_high <= 128 * MIB);
    assert!(elastic_spendable(reduced_high) < working);
    limit.set_high(reduced_high);
    until("typed pressure and optional history eviction", || {
        let health = doctor(&socket)?;
        let hot = hot_metrics(&socket)?;
        (health.self_shedding_active && !health.healthy && hot.is_empty()).then_some(())
    });
    limit.sample("shed", true);

    submit(DURING, 2);
    let during_raw = raw();
    assert_eq!(during_raw.len(), 2);
    assert_eq!(during_raw[0], first_raw[0]);
    assert_eq!(during_raw[1].0, 2);
    until("automatic pressure flush", || {
        let health = doctor(&socket)?;
        assert!(health.self_shedding_active && !health.healthy);
        assert!(
            hot_metrics(&socket)?.is_empty(),
            "pressure record entered hot history"
        );
        (frontier() == 2).then_some(())
    });
    limit.sample("published_under_pressure", true);
    let after_files = parquet_files(&partition);
    let mut additions = after_files.difference(&before_files);
    let pressure_file = additions
        .next()
        .expect("new metric file from pressure flush");
    assert!(
        additions.next().is_none(),
        "expected exactly one pressure file"
    );
    println!("pressure_frontier=2 retained_spindle_ids=1,2 new_metric_file={pressure_file:?}");

    limit.set_high(NORMAL_HIGH);
    until("healthy after releasing child fault", || {
        doctor(&socket).filter(|report| report.healthy)
    });
    limit.sample("restored", false);
    submit(AFTER, 3);
    until("hot cache accepts after recovery", || {
        hot_metrics(&socket)?
            .iter()
            .any(|point| point.name == AFTER)
            .then_some(())
    });
    runtime.block_on(collector).unwrap().unwrap();
    assert!(
        !socket.exists(),
        "collector socket remained after clean exit"
    );
    assert_eq!(frontier(), 3);
    let final_raw = raw();
    assert_eq!(final_raw.len(), 3);
    assert_eq!(final_raw[..2], during_raw);
    assert_eq!(final_raw[2].0, 3);
    stack.shutdown_and_assert();

    assert_durable(&runtime, &layout, &origin, &final_raw[0], BEFORE);
    assert_durable(&runtime, &layout, &origin, &final_raw[2], AFTER);
    if std::env::var("FABRIC_TEST_WITHHOLD_PRESSURE_FILE").as_deref() == Ok("1") {
        // Move only the unique generated pressure file after the collector stops.
        let withheld = root.path().join("withheld-pressure.parquet");
        fs::rename(pressure_file, &withheld).unwrap();
        assert_eq!(
            frontier(),
            3,
            "negative control must keep the catalog frontier"
        );
        println!("negative_control=withheld_generated_pressure_file custody_already_verified=true");
    }
    assert_durable(&runtime, &layout, &origin, &final_raw[1], DURING);
    let result = runtime
        .block_on(execute_unified_query(
            layout.data_dir(),
            &UnifiedQuerySpec {
                domain: QueryDomain::Metrics,
                since_ms: None,
                where_clauses: vec!["name=pressure.during".into()],
                group_by: vec![],
                agg_specs: vec![],
                limit: 2,
            },
            &[],
            None,
        ))
        .unwrap();
    assert_eq!(result.row_count, 1);
    assert_eq!(result.rows[0]["value"], 2.0);
    assert!(
        result.rows[0]["labels_json"]
            .as_str()
            .unwrap()
            .contains("\"metric_unit\":\"count\"")
    );
    println!("durable_provenance_verified=1,2,3 pressure_row_count=1");
}
