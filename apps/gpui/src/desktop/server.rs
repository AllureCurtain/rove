//! Own the authenticated loopback listener for one native application lifetime.

use std::env;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use reqwest::Client;
use reqwest::redirect::Policy;
use rove_api::{ProductRuntimeInfo, ProductStoreStatus};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub(super) struct Server {
    pub(super) addr: SocketAddr,
    pub(super) token: String,
    stop: CancellationToken,
    task: JoinHandle<anyhow::Result<()>>,
}

impl Server {
    pub(super) async fn start() -> anyhow::Result<Self> {
        Self::start_at(&env::current_dir()?, state_dir()?).await
    }

    pub(super) async fn start_at(cwd: &Path, state_dir: PathBuf) -> anyhow::Result<Self> {
        anyhow::ensure!(
            state_dir.is_absolute(),
            "Desktop state path must be absolute"
        );
        std::fs::create_dir_all(&state_dir).context("Cannot create Desktop state directory")?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        // The only client runs in this process. Rotate the bearer on every launch
        // without reading or updating the Tauri host's persisted credentials.
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let stop = CancellationToken::new();
        let state = rove_api::embedded_api_state(
            cwd,
            addr,
            state_dir,
            token.clone(),
            Vec::new(),
            stop.clone(),
        )?;
        let server = Self {
            addr,
            token,
            stop,
            task: tokio::spawn(rove_api::serve_state_listener(listener, state)),
        };
        if let Err(error) = server.check_ready().await {
            server.shutdown().await;
            return Err(error.context("Embedded Rove API failed its startup check"));
        }
        Ok(server)
    }

    async fn check_ready(&self) -> anyhow::Result<()> {
        // The socket is already listening, so one bounded request can wait for
        // router initialization. /health alone does not verify the store or auth.
        let response = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(10))
            .build()?
            .get(format!("http://{}/product/runtime", self.addr))
            .bearer_auth(&self.token)
            .send()
            .await?
            .error_for_status()?;
        let runtime: ProductRuntimeInfo = serde_json::from_slice(&response.bytes().await?)?;
        anyhow::ensure!(
            runtime.product_store == ProductStoreStatus::Ready,
            "ProductStore unavailable"
        );
        Ok(())
    }

    pub(super) async fn shutdown(mut self) {
        self.stop.cancel();
        match tokio::time::timeout(Duration::from_secs(5), &mut self.task).await {
            Ok(Ok(Ok(()))) => {}
            Ok(_) => eprintln!("Rove API stopped with an error."),
            Err(_) => {
                self.task.abort();
                eprintln!("Rove API shutdown timed out after five seconds.");
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // A failed window launch must still signal the listener and all workers.
        self.stop.cancel();
    }
}

// Share the installed Desktop's ProductStore and its exclusive ownership lock.
fn state_dir() -> anyhow::Result<PathBuf> {
    if let Some(root) = env::var_os("ROVE_DESKTOP_ROOT") {
        let root = PathBuf::from(root);
        anyhow::ensure!(
            root.is_absolute(),
            "ROVE_DESKTOP_ROOT must be an absolute path"
        );
        return Ok(root.join("state"));
    }
    #[cfg(target_os = "windows")]
    let path =
        PathBuf::from(env::var_os("APPDATA").context("APPDATA is unset")?).join("Rove/state");
    #[cfg(target_os = "macos")]
    let path = PathBuf::from(env::var_os("HOME").context("HOME is unset")?)
        .join("Library/Application Support/Rove/state");
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let path = match env::var_os("XDG_DATA_HOME") {
        Some(base) => PathBuf::from(base).join("rove"),
        None => {
            PathBuf::from(env::var_os("HOME").context("HOME is unset")?).join(".local/share/rove")
        }
    };
    Ok(path)
}
