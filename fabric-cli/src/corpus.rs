//! Read-only comparison of caller-selected portable research dependencies.
use clap::{Args as ClapArgs, Subcommand};
use fabric_corpus::{
    RelationDigest, RevisionDigest,
    as_of::{
        GroupProjection, MAX_ATTRIBUTION_BYTES, MAX_VIEW_GROUPS, MAX_VIEW_RELATIONS,
        MAX_VIEW_REVISIONS, PremiseStatus,
    },
    differential::{
        self, Applicability, Dependencies, GroupSelector, GroupState, RelationState, RevisionState,
    },
    portable::{Availability, MAX_PORTABLE_BYTES},
};
use rustix::fs::{Mode, OFlags, open};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Debug, ClapArgs)]
pub(crate) struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Compare selected dependencies in two digest-bound portable views.
    Diff(DiffArgs),
}

#[derive(Debug, ClapArgs)]
struct DiffArgs {
    /// First portable view file (maximum 5 MiB, regular files only).
    #[arg(long, value_name = "FILE")]
    from: PathBuf,
    /// Caller-provided SHA-256 of the exact first file bytes.
    #[arg(long, value_name = "SHA256")]
    from_sha256: String,
    /// Second portable view file (maximum 5 MiB, regular files only).
    #[arg(long, value_name = "FILE")]
    to: PathBuf,
    /// Caller-provided SHA-256 of the exact second file bytes.
    #[arg(long, value_name = "SHA256")]
    to_sha256: String,
    /// Selected revision digest; repeat to select multiple revisions.
    #[arg(long = "revision", value_name = "SHA256")]
    revisions: Vec<String>,
    /// Selected relation digest; repeat to select multiple relations.
    #[arg(long = "relation", value_name = "SHA256")]
    relations: Vec<String>,
    /// Selected support group as CONCLUSION_SHA256=ATTRIBUTED_TO; repeatable.
    #[arg(long = "group", value_name = "CONCLUSION_SHA256=ATTRIBUTED_TO")]
    groups: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Unchanged,
    Stale,
    Unknown,
}

#[derive(Serialize)]
struct Report {
    status: Status,
    from_sha256: String,
    to_sha256: String,
    revisions: Vec<Value>,
    relations: Vec<Value>,
    groups: Vec<Value>,
}

fn parse_digest<T>(raw: &str, label: &str) -> Result<T, String>
where
    T: From<[u8; 32]>,
{
    if raw.len() != 64 || !raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!("{label} must be exactly 64 hexadecimal characters"));
    }
    let mut bytes = [0u8; 32];
    for (index, slot) in bytes.iter_mut().enumerate() {
        let high = (raw.as_bytes()[index * 2] as char)
            .to_digit(16)
            .ok_or_else(|| format!("invalid {label}"))?;
        let low = (raw.as_bytes()[index * 2 + 1] as char)
            .to_digit(16)
            .ok_or_else(|| format!("invalid {label}"))?;
        *slot = ((high << 4) | low) as u8;
    }
    Ok(T::from(bytes))
}

fn format_digest(digest: &[u8; 32]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn read_view(path: &Path) -> Result<Vec<u8>, String> {
    let input = open(
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|error| format!("open corpus view {}: {error}", path.display()))?;
    let input = File::from(input);
    if !input
        .metadata()
        .map_err(|error| error.to_string())?
        .is_file()
    {
        return Err("corpus view must be a regular file".into());
    }
    let mut bytes = Vec::new();
    input
        .take(MAX_PORTABLE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() > MAX_PORTABLE_BYTES {
        return Err("corpus view exceeds 5 MiB".into());
    }
    Ok(bytes)
}

fn parse_dependencies(args: &DiffArgs) -> Result<Dependencies, String> {
    if args.revisions.len() > MAX_VIEW_REVISIONS
        || args.relations.len() > MAX_VIEW_RELATIONS
        || args.groups.len() > MAX_VIEW_GROUPS
    {
        return Err("selected dependency limit exceeded".into());
    }
    let revisions: BTreeSet<RevisionDigest> = args
        .revisions
        .iter()
        .map(|raw| parse_digest(raw, "revision digest"))
        .collect::<Result<_, _>>()?;
    let relations: BTreeSet<RelationDigest> = args
        .relations
        .iter()
        .map(|raw| parse_digest(raw, "relation digest"))
        .collect::<Result<_, _>>()?;
    let groups: BTreeSet<GroupSelector> = args
        .groups
        .iter()
        .map(|raw| {
            let (conclusion, attributed_to) = raw.split_once('=').ok_or_else(|| {
                "group selector must be CONCLUSION_SHA256=ATTRIBUTED_TO".to_owned()
            })?;
            if attributed_to.is_empty()
                || attributed_to.len() > MAX_ATTRIBUTION_BYTES
                || attributed_to.chars().any(char::is_control)
            {
                return Err("invalid group attribution selector".into());
            }
            Ok(GroupSelector {
                conclusion: parse_digest(conclusion, "group conclusion digest")?,
                attributed_to: attributed_to.to_owned(),
            })
        })
        .collect::<Result<_, String>>()?;
    if revisions.len() != args.revisions.len()
        || relations.len() != args.relations.len()
        || groups.len() != args.groups.len()
    {
        return Err("duplicate selected dependency".into());
    }
    let dependencies = Dependencies {
        revisions,
        relations,
        groups,
    };
    if dependencies.revisions.is_empty()
        && dependencies.relations.is_empty()
        && dependencies.groups.is_empty()
    {
        return Err("at least one dependency selector is required".into());
    }
    Ok(dependencies)
}

fn revision_json(state: &RevisionState) -> Value {
    match state {
        RevisionState::Omitted => json!({"state": "omitted"}),
        RevisionState::Missing(claim) => json!({
            "state": "missing",
            "availability": {"archive": availability(claim.archive), "current": availability(claim.current)}
        }),
        RevisionState::Present(claim) => json!({
            "state": "present",
            "availability": {"archive": availability(claim.archive), "current": availability(claim.current)}
        }),
    }
}

fn availability(value: Availability) -> &'static str {
    match value {
        Availability::Exact => "exact",
        Availability::Aggregate => "aggregate",
        Availability::ReferenceOnly => "reference_only",
        Availability::Missing => "missing",
    }
}

fn relation_json(state: RelationState) -> &'static str {
    match state {
        RelationState::Omitted => "omitted",
        RelationState::Missing => "missing",
        RelationState::Present => "present",
    }
}

fn premise_status(status: PremiseStatus) -> &'static str {
    match status {
        PremiseStatus::Present => "present",
        PremiseStatus::MissingRevision => "missing_revision",
        PremiseStatus::MissingRelation => "missing_relation",
        PremiseStatus::MismatchedRelation => "mismatched_relation",
    }
}

fn group_projection_json(projection: &GroupProjection) -> Value {
    json!({
        "resolved": projection.is_resolved(),
        "conclusion_present": projection.conclusion_present(),
        "premises": projection.premises().iter().map(|(premise, state)| json!({
            "revision_sha256": format_digest(premise),
            "state": premise_status(*state),
        })).collect::<Vec<_>>(),
    })
}

fn group_json(state: &GroupState) -> Value {
    match state {
        GroupState::Omitted => json!({"state": "omitted"}),
        GroupState::Selected(groups) => json!({
            "state": "selected",
            "groups": groups.iter().map(|(group, projection)| json!({
                "conclusion_sha256": format_digest(&group.conclusion),
                "attributed_to": group.attributed_to,
                "premises": group_projection_json(projection),
            })).collect::<Vec<_>>(),
        }),
    }
}

fn report(args: &DiffArgs) -> Result<Report, String> {
    let from_digest: [u8; 32] = parse_digest(&args.from_sha256, "from SHA-256")?;
    let to_digest: [u8; 32] = parse_digest(&args.to_sha256, "to SHA-256")?;
    let dependencies = parse_dependencies(args)?;
    let from = read_view(&args.from)?;
    let to = read_view(&args.to)?;
    let differential = differential::compare(&from, from_digest, &to, to_digest, &dependencies)
        .map_err(|error| format!("corpus differential: {error:?}"))?;
    let revisions = differential
        .revisions()
        .iter()
        .map(|(id, pair)| {
            json!({"revision_sha256": format_digest(id), "from": revision_json(&pair.from), "to": revision_json(&pair.to)})
        })
        .collect();
    let relations = differential
        .relations()
        .iter()
        .map(|(id, pair)| {
            json!({"relation_sha256": format_digest(id), "from": relation_json(pair.from), "to": relation_json(pair.to)})
        })
        .collect();
    let groups = differential
        .groups()
        .iter()
        .map(|(selector, pair)| {
            json!({"conclusion_sha256": format_digest(&selector.conclusion), "attributed_to": selector.attributed_to, "from": group_json(&pair.from), "to": group_json(&pair.to)})
        })
        .collect();
    let status = match differential.applicability() {
        Applicability::Unchanged => Status::Unchanged,
        Applicability::Stale => Status::Stale,
        Applicability::Unknown => Status::Unknown,
    };
    Ok(Report {
        status,
        from_sha256: format_digest(&differential.from_digest()),
        to_sha256: format_digest(&differential.to_digest()),
        revisions,
        relations,
        groups,
    })
}

pub(crate) fn run(args: &Args, format: super::OutputFormat) -> Result<(), String> {
    if format != super::OutputFormat::Json {
        return Err("fabric corpus supports JSON output only".into());
    }
    let Command::Diff(args) = &args.command;
    super::emit_json("corpus-diff", &report(args)?)
}
