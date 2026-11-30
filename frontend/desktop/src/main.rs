#![forbid(unsafe_code)]
use fabric_client::FabricQueryClient;
use fabric_ui_gateway_core::{MAX_INPUT_BYTES, QueryPolicy};
use std::{env, net::SocketAddr, path::PathBuf};
use tauri::{Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tokio::sync::Semaphore;

struct LocalQuery {
    policy: QueryPolicy,
    client: FabricQueryClient,
    active: Semaphore,
}

#[tauri::command]
async fn query(
    window: WebviewWindow,
    state: tauri::State<'_, LocalQuery>,
    request: String,
) -> Result<Vec<u8>, &'static str> {
    if window.label() != "main" || request.len() > MAX_INPUT_BYTES {
        return Err("Invalid request");
    }
    let _permit = state
        .active
        .try_acquire()
        .map_err(|_| "Query already in progress")?;
    state
        .policy
        .authorize_and_query(&state.client, request.as_bytes())
        .await
        .map_err(|_| "Query unavailable")
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let endpoint = env::var("FABRIC_DESKTOP_ENDPOINT")?;
    let address: SocketAddr = endpoint.parse()?;
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err("backend must be a concrete loopback socket".into());
    }
    let credential = PathBuf::from(
        env::var_os("FABRIC_DESKTOP_CREDENTIAL_FILE").ok_or("credential file required")?,
    );
    if !credential.is_absolute() {
        return Err("credential path must be absolute".into());
    }
    fabric::query::read_credential_fd(&credential, true, 4096)
        .map_err(|_| "invalid private credential")?;
    let authority = env::var("FABRIC_DESKTOP_AUTHORITY")?;
    let configured_sources = env::var("FABRIC_DESKTOP_SOURCES")?;
    if configured_sources.len() > 8192 {
        return Err("invalid query policy".into());
    }
    let sources = configured_sources.split(',').map(str::to_owned).collect();
    let policy = QueryPolicy::new(authority, sources).map_err(|_| "invalid query policy")?;
    let client = FabricQueryClient::with_bin(None, endpoint, credential)
        .with_direct_socket(true)
        .with_private_credential_file(true);
    tauri::Builder::default()
        .manage(LocalQuery {
            policy,
            client,
            active: Semaphore::new(1),
        })
        .invoke_handler(tauri::generate_handler![query])
        .setup(|app| {
            WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("Fabric investigation")
                .on_navigation(|url| url.scheme() == "tauri" && url.host_str() == Some("localhost"))
                .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
                .build()?;
            Ok(())
        })
        .run(tauri::generate_context!())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn desktop_policy_rejects_unprovisioned_scope_and_oversize() {
        let request = include_bytes!("../../fixtures/request.json");
        let policy =
            QueryPolicy::new("other-authority".into(), vec!["other-source".into()]).unwrap();
        assert!(policy.authorize(request).is_err());
        assert!(policy.authorize(&vec![b' '; MAX_INPUT_BYTES + 1]).is_err());
    }
}
