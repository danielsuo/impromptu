//! Standalone `imp-push-relay` server binary.

#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use impromptu_push_relay::{CliArgs, RelayConfig, RelayState};
use tokio::net::TcpListener;
use tokio::sync::watch;

#[tokio::main]
async fn main() -> ExitCode {
    let cli = CliArgs::parse();
    let mut cfg = match RelayConfig::from_env() {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("imp-push-relay: config error: {err}");
            return ExitCode::from(2);
        }
    };
    if let Err(err) = cfg.apply_cli(&cli) {
        eprintln!("imp-push-relay: config error: {err}");
        return ExitCode::from(2);
    }

    let bind = cfg.bind;
    let metrics_bind = cfg.metrics_bind;
    let log_interval = cfg.log_interval;
    let apns_on = cfg.apns.is_some();
    let fcm_on = cfg.fcm.is_some();

    let state = match RelayState::new(cfg) {
        Ok(state) => Arc::new(state),
        Err(err) => {
            eprintln!("imp-push-relay: init error: {err}");
            return ExitCode::from(2);
        }
    };

    if cli.check_config {
        eprintln!(
            "{{\"event\":\"config_ok\",\"apns_configured\":{apns_on},\"fcm_configured\":{fcm_on}}}"
        );
        return ExitCode::SUCCESS;
    }

    let public_listener = match TcpListener::bind(bind).await {
        Ok(l) => l,
        Err(err) => {
            eprintln!("imp-push-relay: failed to bind {bind}: {err}");
            return ExitCode::FAILURE;
        }
    };
    let metrics_listener = match metrics_bind {
        None => None,
        Some(addr) => match TcpListener::bind(addr).await {
            Ok(l) => Some(l),
            Err(err) => {
                eprintln!("imp-push-relay: failed to bind metrics {addr}: {err}");
                return ExitCode::FAILURE;
            }
        },
    };

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let sig_tx = shutdown_tx.clone();
    tokio::spawn(async move {
        wait_for_shutdown_signal().await;
        let _ = sig_tx.send(true);
    });

    let log_task = if !log_interval.is_zero() {
        let log_state = Arc::clone(&state);
        let mut rx = shutdown_rx.clone();
        Some(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(log_interval);
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = ticker.tick() => log_state.emit_metrics_summary(),
                    _ = rx.changed() => break,
                }
            }
        }))
    } else {
        None
    };

    let metrics_task = metrics_listener.map(|listener| {
        let router = state.metrics_router();
        let rx = shutdown_rx.clone();
        tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(await_shutdown(rx))
                .await
        })
    });

    eprintln!(
        "{{\"event\":\"relay_started\",\"bind\":\"{bind}\",\"apns_configured\":{apns_on},\"fcm_configured\":{fcm_on}}}"
    );

    let public_res = axum::serve(
        public_listener,
        state
            .router()
            .into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(await_shutdown(shutdown_rx))
    .await;

    let _ = shutdown_tx.send(true);
    if let Some(task) = log_task {
        task.abort();
    }
    if let Some(task) = metrics_task {
        let _ = task.await;
    }
    state.emit_metrics_summary();

    match public_res {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("imp-push-relay: server error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn await_shutdown(mut rx: watch::Receiver<bool>) {
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            break;
        }
    }
}

async fn wait_for_shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}
