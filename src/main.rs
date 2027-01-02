use websocat::cli::WebsocatGlobalArgs;

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    #[cfg(feature = "tokioconsole")]
    {
        console_subscriber::init();
    }
    let argv = std::env::args_os();
    let stderr = std::io::stderr();
    let time_base = tokio::time::Instant::now();
    let registry = websocat::scenario_executor::types::Registry::default();
    let exit_code = websocat::scenario_executor::exit_code::ExitCodeTracker::new();
    websocat::websocat_main(
        argv,
        stderr,
        time_base,
        true,
        registry,
        exit_code.clone(),
        init_logging,
    )
    .await?;
    std::process::exit(exit_code.get())
}

/// Same as `tracing_subscriber::fmt::init()`, but logs go to stderr,
/// because stdout is for the data, and `--quiet` and `--debug` override `RUST_LOG`.
#[cfg(not(feature = "tokioconsole"))]
fn init_logging(args: &WebsocatGlobalArgs) {
    use tracing_subscriber::{
        filter::{LevelFilter, Targets},
        prelude::*,
    };

    if args.quiet {
        return;
    }

    let default_filter = Targets::new().with_default(LevelFilter::INFO);
    let filter = if args.debug {
        Targets::new().with_default(LevelFilter::DEBUG)
    } else {
        match std::env::var("RUST_LOG") {
            Ok(x) => x.parse().unwrap_or_else(|e| {
                eprintln!("Ignoring `RUST_LOG={x:?}`: {e}");
                Targets::default()
            }),
            Err(std::env::VarError::NotPresent) => default_filter,
            Err(e) => {
                eprintln!("Ignoring `RUST_LOG`: {e}");
                default_filter
            }
        }
    };

    tracing_subscriber::fmt()
        .with_max_level(LevelFilter::TRACE)
        .with_writer(std::io::stderr)
        .finish()
        .with(filter)
        .init();
}

/// `console_subscriber` is already set as the global subscriber
#[cfg(feature = "tokioconsole")]
fn init_logging(_args: &WebsocatGlobalArgs) {}
