//! Bridge between GPUI's executor and the tokio runtime that matrix-sdk and
//! livekit need.
//!
//! All network work runs on a dedicated multi-threaded tokio runtime. UI code
//! spawns futures onto it with [`spawn`] and awaits the returned
//! [`tokio::task::JoinHandle`] from a GPUI task (a `JoinHandle` is a plain
//! future and can be awaited from any executor).

use std::future::Future;
use std::sync::OnceLock;

use tokio::runtime::Runtime;

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

pub fn init() {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("muse-net")
            .build()
            .expect("failed to start the tokio runtime")
    });
}

pub fn handle() -> tokio::runtime::Handle {
    RUNTIME.get().expect("runtime::init() must be called first").handle().clone()
}

/// Spawn a future on the network runtime.
pub fn spawn<F>(future: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    handle().spawn(future)
}

/// Run a future on the network runtime and flatten join errors into
/// `anyhow::Error`, so UI code can `.await?` a single result.
pub async fn run<F, T>(future: F) -> anyhow::Result<T>
where
    F: Future<Output = anyhow::Result<T>> + Send + 'static,
    T: Send + 'static,
{
    match spawn(future).await {
        Ok(result) => result,
        Err(join_error) => Err(anyhow::anyhow!("background task failed: {join_error}")),
    }
}
