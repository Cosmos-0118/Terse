#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod engine;
mod model;
mod perf;
mod platform;
mod ui;

use crate::app::LaunchConfig;
use crate::app::actions::WindowPlacement;

/// Parses command-line arguments (`--incognito` / `-i` / `--private`, optional `--`, and an
/// optional initial URL). Unknown flags before `--` are ignored to prevent flag injection.
fn parse_launch_args<I, S>(args: I) -> LaunchConfig
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut cfg = LaunchConfig::default();
    let mut after_sep = false;
    for arg in args {
        let s = arg.as_ref().trim();
        if s.is_empty() {
            continue;
        }
        if !after_sep {
            if s == "--" {
                after_sep = true;
                continue;
            }
            if s.eq_ignore_ascii_case("--incognito")
                || s.eq_ignore_ascii_case("--private")
                || s.eq_ignore_ascii_case("-i")
            {
                cfg.incognito = true;
                continue;
            }
            if s.eq_ignore_ascii_case("--tor") {
                cfg.incognito = true;
                cfg.tor = true;
                continue;
            }
            if let Some(place) = WindowPlacement::parse(s) {
                cfg.window = Some(place);
                continue;
            }
            if s.starts_with('-') {
                continue;
            }
        }
        if cfg.initial_url.is_none() {
            cfg.initial_url = Some(s.to_string());
        }
    }
    cfg
}

fn main() {
    let launch = parse_launch_args(
        std::env::args_os()
            .skip(1)
            .filter_map(|a| a.into_string().ok()),
    );
    model::storage::set_incognito(launch.incognito);
    engine::telemetry::install_panic_hook();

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

    let code = platform::window::run(rt.handle().clone(), launch);
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_incognito_flags_and_urls() {
        assert_eq!(parse_launch_args(["--incognito"]), LaunchConfig {
            incognito: true,
            tor: false,
            initial_url: None,
            window: None,
        });
        assert_eq!(parse_launch_args(["--tor"]), LaunchConfig {
            incognito: true,
            tor: true,
            initial_url: None,
            window: None,
        });
        assert_eq!(
            parse_launch_args(["--incognito", "--tor", "--", "http://example.onion"]),
            LaunchConfig {
                incognito: true,
                tor: true,
                initial_url: Some("http://example.onion".into()),
                window: None,
            }
        );
        assert_eq!(
            parse_launch_args(["--incognito", "--", "https://example.com"]),
            LaunchConfig {
                incognito: true,
                tor: false,
                initial_url: Some("https://example.com".into()),
                window: None,
            }
        );
        assert_eq!(
            parse_launch_args(["-i", "https://example.com/a?b=1"]),
            LaunchConfig {
                incognito: true,
                tor: false,
                initial_url: Some("https://example.com/a?b=1".into()),
                window: None,
            }
        );
        assert_eq!(
            parse_launch_args(["--private", "--unknown-flag", "https://rust-lang.org"]),
            LaunchConfig {
                incognito: true,
                tor: false,
                initial_url: Some("https://rust-lang.org".into()),
                window: None,
            }
        );
        assert_eq!(
            parse_launch_args(["https://example.com"]),
            LaunchConfig {
                incognito: false,
                tor: false,
                initial_url: Some("https://example.com".into()),
                window: None,
            }
        );
    }

    #[test]
    fn parses_inherited_window_placement() {
        let place = WindowPlacement {
            x: -1920,
            y: 0,
            w: 1280,
            h: 820,
            maximized: true,
        };
        let cfg = parse_launch_args([place.to_arg().as_str(), "--tor"]);
        assert_eq!(cfg.window, Some(place));
        assert!(cfg.tor);
        // Malformed or absurd placements are dropped, never half-applied.
        for bad in ["--window=1,2,3", "--window=0,0,50,50,0", "--window=0,0,800,600,2", "--window=a,0,800,600,0"] {
            assert_eq!(parse_launch_args([bad]).window, None, "{bad}");
        }
        // After `--` it is a URL, not a flag.
        assert_eq!(parse_launch_args(["--", "--window=0,0,800,600,0"]).window, None);
    }
}
