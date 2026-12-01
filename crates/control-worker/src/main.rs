use anyhow::Result;
use aurora_control_worker::{App, Config};
use std::sync::Arc;
use tokio::signal;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

/// Configures Linux `SCHED_OTHER` with mild positive niceness so the control-worker
/// stays responsive for JSON sync without ever competing against NGINX traffic workers.
fn apply_control_plane_scheduling() {
    #[cfg(target_os = "linux")]
    unsafe {
        let param = libc::sched_param { sched_priority: 0 };
        let _ = libc::sched_setscheduler(0, libc::SCHED_OTHER, &param);
        let _ = libc::nice(5);
    }
}

fn main() -> Result<()> {
    apply_control_plane_scheduling();

    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,aurora_control_worker=debug".into()),
        )
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .init();

    let cfg = Arc::new(Config::load());

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("aurora-ctrl")
        .on_thread_start(apply_control_plane_scheduling)
        .enable_all()
        .build()?;

    rt.block_on(async move {
        let app = Arc::new(App::new(cfg).await?);
        let shutdown = CancellationToken::new();
        let trigger = shutdown.clone();

        tokio::spawn(async move {
            wait_for_shutdown_signal().await;
            trigger.cancel();
        });

        app.run(shutdown).await
    })
}

async fn wait_for_shutdown_signal() {
    let ctrl_c = async {
        signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
