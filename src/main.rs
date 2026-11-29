#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod engine;
mod model;
mod perf;
mod platform;
mod ui;

fn main() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("terse=info,warn")),
        )
        .try_init();

    // Small runtime for background work (favicons, filter-list downloads).
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("Failed to start Tokio runtime");

    let code = platform::window::run(rt.handle().clone());
    std::process::exit(code);
}
