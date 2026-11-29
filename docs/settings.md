# FabricO11y settings

Use `fabric settings` to inspect resolved collector settings as TOML without
starting services or creating telemetry storage. Use `--json` for the
versioned CLI envelope. The report identifies command-line values, environment
values, profile values, automatic settings, defaults, and missing inputs. Discovered service
settings show credential file references and do not open credential files.

```sh
fabric settings
fabric --config /data/fabrico11y/fabric.toml settings --json
fabric --config /data/fabrico11y/fabric.toml daemon --interval-ms 5000
```

## Collector profile

Copy the [collector example](../config/fabric.toml) to
`$XDG_CONFIG_HOME/fabrico11y/fabric.toml` or
`$HOME/.config/fabrico11y/fabric.toml` when XDG_CONFIG_HOME is unset.
An explicit `--config` takes priority over `FABRIC_CONFIG_FILE` and discovery.
If an explicitly selected file is missing or invalid, the command fails.

TOML documents start with `version = 1`. Collector fields belong to
`[daemon]` and are optional. Values resolve independently, with an explicit
flag ahead of its environment variable, then the profile, then the fallback.

| Field | Flag | Environment | Fallback |
| --- | --- | --- | --- |
| `data_dir` | `--data-dir` | `FABRIC_DATA_DIR` | `/data/fabrico11y` |
| `tmp_dir` | `--tmp-dir` | `FABRIC_TMP_DIR` | Valid `TMPDIR`, then `/data/tmp` |
| `spindle_socket` | `--spindle-socket` | `SPINDLE_SOCKET` | `$XDG_RUNTIME_DIR/spindle/spindle.sock` when available |
| `interval_ms` | `--interval-ms` | | 2,000 milliseconds |
| `max_ticks` | `--max-ticks` | | Run until shutdown |
| `ring_budget_bytes` | `--ring-budget-bytes` | | [Automatic collector budget](collection.md#elastic-collector-memory) |
| `max_disk_bytes` | `--max-disk-bytes` | | 4,294,967,296 bytes |

The resident collector enforces a minimum interval of 250 milliseconds.
The report's `ring_budget` table gives the automatically calculated byte
budget and the effective cgroup limit used as input when available.
An explicit hot ring budget is a byte count from 4,096 through 33,554,432.
The disk budget is a positive byte count within the TOML signed integer
range. Use absolute data and socket paths outside `/tmp` and `/dev/shm`.
Paths are literal and receive no environment or tilde expansion. The
`--spindle-only` mode requires an explicit Spindle socket through a flag,
environment variable, or profile.

## Spindle and receiver settings

Spindle and Fabric Server accept either a versioned TOML document selected by
its `.toml` filename or a legacy JSON file. Explicit launch paths select what
the service reads. The installer continues to create and use JSON.

```sh
spindle serve /data/fabrico11y/spindle.toml
fabric-server serve /data/fabrico11y/server.toml
```

Use the [standalone Spindle example](../config/spindle.toml) on a disconnected
host, or the [forwarding example](../config/spindle-fleet.toml) through an
authenticated tunnel to the [receiver example](../config/server.toml).
Replace paths, origin, and authority with those of the deployment. Keep
credential contents in private credential files and configure their paths.

For custody and projection-readiness discovery, the CLI looks for
`spindle.toml` and `server.toml` in the user configuration directory,
then falls back to the corresponding JSON file if the TOML file is absent.
Explicit endpoint and credential switches keep priority. Use the service
configuration actually passed by your units so discovery reports those values.
Each input file is capped at 64 KiB and must resolve to a regular file.

When a receiver profile is discovered, `receiver_resources` previews the
connection cap and pressure inputs in both output formats. Its
`settings_process` scope refers to the process running `fabric settings`.
A receiver connection setting outside 1 through 32 is marked invalid. The
installed receiver can have different systemd limits. Its startup readiness
record contains the actual effective cap and the descriptor and cgroup inputs
used by that process. Inspect the readiness record in the receiver unit's
journal. Optional inputs are omitted in TOML and have a null value in JSON.

### Local alert readers

For local alert history, configure the optional server table
`[alert_inbox]` with a literal loopback listener. Set `journal_path`
to an already provisioned private journal directory. Set `provision_id`
and the complete `[alert_inbox.provision]` including its rule. Add
`[[alert_inbox.readers]]` entries with `principal` and a private
`credential_file` for each named reader. Use separate credentials from
the other server roles. The server validates the journal and reader
grants before binding. Edit the grants in the server configuration and
restart the process to apply the new grants.

Use this profile from a trusted local listener. The canonical response
does not authenticate the listener, so establish its identity separately
before relying on its first response.

```sh
fabric --json alert-inbox --endpoint 127.0.0.1:17440 \
  --credential-file /data/fabrico11y/credentials/alert-reader \
  --expected-authority lab-receiver --expected-provision alerts-1 \
  --checkpoint /data/fabrico11y/checkpoints/alert-reader.json
```

The checkpoint directory must already exist on disk and be private to
the caller. Use `--limit` with a value from one through four to set
the page size. The first authenticated response binds the checkpoint to
its principal. Later polls verify the previous receipt. The CLI keeps
the checkpoint on a gap and advances it after successful output flush.
Use the immutable event ID to deduplicate replay after interruption.

For the optional local MCP stdio reader, set `FABRIC_MCP_MODE=alert-reader`,
`FABRIC_ALERT_ENDPOINT`, `FABRIC_ALERT_CREDENTIAL_FILE`,
`FABRIC_ALERT_EXPECTED_AUTHORITY`, `FABRIC_ALERT_EXPECTED_PROVISION` and
`FABRIC_ALERT_EXPECTED_PRINCIPAL`. Leave generic credential, HTTP and live
socket settings unset. The `alert_inbox_page` and `alert_inbox_resume`
tools each return up to four entries. Store the last fully consumed
entry's decimal ordinal, event ID and exact receipt SHA-256 in the caller
and supply them for resume. A structured gap means the prior receipt
could not be confirmed in this provision.
