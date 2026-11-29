use fabric_corpus::{
    Corpus, Kind, RevisionBody,
    as_of::AsOfView,
    portable::{Availability, AvailabilityClaim, MAX_PORTABLE_BYTES, PortableView},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{SystemTime, UNIX_EPOCH},
};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let root = std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/data/tmp"));
        let root = fabric_store::validate_non_tmp_path_on_disk(&root).unwrap();
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = root.join(format!("fabric-corpus-diff-{}-{stamp}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn tempdir() -> Scratch {
    Scratch::new()
}

fn body() -> RevisionBody {
    RevisionBody {
        object_id: "fixture".into(),
        kind: Kind::Source,
        text: "selected portable revision".into(),
        parents: BTreeSet::new(),
        sources: Vec::new(),
        extensions: BTreeMap::new(),
    }
}

fn portable(
    body: Option<RevisionBody>,
    id: [u8; 32],
    claim: AvailabilityClaim,
) -> (Vec<u8>, String) {
    let mut corpus = Corpus::default();
    if let Some(body) = body {
        assert_eq!(corpus.admit(body).unwrap(), id);
    }
    let view = AsOfView::capture(
        &corpus,
        [id].into_iter().collect(),
        BTreeSet::new(),
        BTreeSet::new(),
    )
    .unwrap();
    let portable = PortableView::new(view, [(id, claim)].into_iter().collect()).unwrap();
    let (bytes, digest) = portable.export().unwrap();
    let digest = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    (bytes, digest)
}

fn run(
    root: &Path,
    from: &[u8],
    from_digest: &str,
    to: &[u8],
    to_digest: &str,
    selectors: &[&str],
) -> Output {
    let from_path = root.join("from.view");
    let to_path = root.join("to.view");
    fs::write(&from_path, from).unwrap();
    fs::write(&to_path, to).unwrap();
    invoke(&from_path, from_digest, &to_path, to_digest, selectors)
}

fn invoke(
    from_path: &Path,
    from_digest: &str,
    to_path: &Path,
    to_digest: &str,
    selectors: &[&str],
) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_fabric"));
    command
        .args(["--json", "corpus", "diff", "--from"])
        .arg(from_path)
        .args(["--from-sha256", from_digest, "--to"])
        .arg(to_path)
        .args(["--to-sha256", to_digest]);
    command.args(selectors).output().unwrap()
}

fn exact() -> AvailabilityClaim {
    AvailabilityClaim {
        archive: Availability::Exact,
        current: Availability::Exact,
    }
}

#[test]
fn reports_unchanged_stale_and_unknown_selected_revision_states() {
    let temp = tempdir();
    let body = body();
    let id = body.digest().unwrap();
    let (same, same_digest) = portable(Some(body.clone()), id, exact());
    let unchanged = run(
        temp.path(),
        &same,
        &same_digest,
        &same,
        &same_digest,
        &["--revision", &hex(&id)],
    );
    assert!(
        unchanged.status.success(),
        "{}",
        String::from_utf8_lossy(&unchanged.stderr)
    );
    assert_eq!(report(&unchanged)["data"]["status"], "unchanged");
    assert_eq!(
        report(&unchanged)["data"]["revisions"][0]["from"]["state"],
        "present"
    );

    let stale_claim = AvailabilityClaim {
        archive: Availability::Aggregate,
        current: Availability::Exact,
    };
    let (stale_view, stale_digest) = portable(Some(body.clone()), id, stale_claim);
    let stale = run(
        temp.path(),
        &same,
        &same_digest,
        &stale_view,
        &stale_digest,
        &["--revision", &hex(&id)],
    );
    assert!(
        stale.status.success(),
        "{}",
        String::from_utf8_lossy(&stale.stderr)
    );
    assert_eq!(report(&stale)["data"]["status"], "stale");

    let (missing, missing_digest) = portable(None, id, exact());
    let unknown = run(
        temp.path(),
        &same,
        &same_digest,
        &missing,
        &missing_digest,
        &["--revision", &hex(&id)],
    );
    assert!(
        unknown.status.success(),
        "{}",
        String::from_utf8_lossy(&unknown.stderr)
    );
    assert_eq!(report(&unknown)["data"]["status"], "unknown");
    assert_eq!(
        report(&unknown)["data"]["revisions"][0]["to"]["state"],
        "missing"
    );
}

#[test]
fn refuses_wrong_digest_and_empty_selector_without_json_output() {
    let temp = tempdir();
    let body = body();
    let id = body.digest().unwrap();
    let (view, digest) = portable(Some(body), id, exact());
    let wrong_digest = run(
        temp.path(),
        &view,
        &"0".repeat(64),
        &view,
        &digest,
        &["--revision", &hex(&id)],
    );
    assert!(!wrong_digest.status.success());
    assert!(wrong_digest.stdout.is_empty());

    let empty = run(temp.path(), &view, &digest, &view, &digest, &[]);
    assert!(!empty.status.success());
    assert!(empty.stdout.is_empty());
}

#[test]
fn refuses_final_component_symlink_and_over_bound_input_without_json_output() {
    let temp = tempdir();
    let body = body();
    let id = body.digest().unwrap();
    let (view, digest) = portable(Some(body), id, exact());
    let regular = temp.path().join("regular.view");
    let target = temp.path().join("target.view");
    fs::write(&regular, &view).unwrap();
    fs::write(&target, &view).unwrap();
    let symlink_path = temp.path().join("linked.view");
    symlink(&regular, &symlink_path).unwrap();
    let id_hex = hex(&id);
    let selected = ["--revision", id_hex.as_str()];

    let symlinked = invoke(&symlink_path, &digest, &target, &digest, &selected);
    assert!(!symlinked.status.success());
    assert!(symlinked.stdout.is_empty());

    let oversized_path = temp.path().join("oversized.view");
    fs::File::create(&oversized_path)
        .unwrap()
        .set_len((MAX_PORTABLE_BYTES as u64) + 1)
        .unwrap();
    let oversized = invoke(&oversized_path, &digest, &target, &digest, &selected);
    assert!(!oversized.status.success());
    assert!(oversized.stdout.is_empty());
}

fn report(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap()
}

fn hex(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
