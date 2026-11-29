//! Read-only selected mapping of one retained, origin-bound Spindle record.
use crate::OutputFormat;
use std::{
    io::{self, Write},
    path::PathBuf,
};

#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    /// Existing local Spindle Unix socket.
    #[arg(long)]
    socket: PathBuf,
    /// Exact custody origin, as returned by Spindle status.
    #[arg(long)]
    origin: String,
    /// Nonzero retained Spindle record ID.
    #[arg(long)]
    record_id: u64,
}
pub(crate) fn run(args: &Args, format: OutputFormat) -> Result<(), String> {
    if format != OutputFormat::Json {
        return Err("spindle-otel-mapping requires JSON output".into());
    }
    let result =
        fabric_collect::otel_mapping::read_retained(&args.socket, &args.origin, args.record_id);
    let mut out = io::stdout().lock();
    match result {
        Ok(report) => {
            serde_json::to_writer(
                &mut out,
                &serde_json::json!({"status":"ok","report":report}),
            )
            .map_err(|e| e.to_string())?;
            writeln!(&mut out).map_err(|e| e.to_string())?;
            out.flush().map_err(|e| e.to_string())
        }
        Err(reason) => {
            serde_json::to_writer(
                &mut out,
                &serde_json::json!({"status":"refused","reason":reason}),
            )
            .map_err(|e| e.to_string())?;
            writeln!(&mut out).map_err(|e| e.to_string())?;
            out.flush().map_err(|e| e.to_string())?;
            Err("selected mapping unavailable".into())
        }
    }
}
