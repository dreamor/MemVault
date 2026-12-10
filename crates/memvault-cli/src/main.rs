use std::process::ExitCode;

use clap::Parser;
use tracing_subscriber::EnvFilter;

use memvault_cli::{Cli, run};

/// Windows debug builds give the main thread a 1 MiB stack, which is not
/// enough for the combined command future (the CLI's smoke tests crash before
/// argument dispatch). Run on a fixed-size worker stack on every platform so
/// behaviour does not depend on the host's default stack size.
const MAIN_STACK_BYTES: usize = 16 * 1024 * 1024;

fn main() -> ExitCode {
    let handle = match std::thread::Builder::new()
        .name("memvault-cli".to_string())
        .stack_size(MAIN_STACK_BYTES)
        .spawn(|| {
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    eprintln!("Error: failed to build the async runtime: {error}");
                    return ExitCode::FAILURE;
                }
            };
            runtime.block_on(async_main())
        }) {
        Ok(handle) => handle,
        Err(error) => {
            eprintln!("Error: failed to start the memvault-cli worker thread: {error}");
            return ExitCode::FAILURE;
        }
    };
    match handle.join() {
        Ok(code) => code,
        Err(_) => {
            eprintln!("Error: memvault-cli worker thread panicked");
            ExitCode::FAILURE
        }
    }
}

async fn async_main() -> ExitCode {
    let cli = Cli::parse();

    // The env file must land before tracing init — RUST_LOG itself may come
    // from it — and before every config reader, which all just read env vars.
    // Detection-only scans and frozen fixtures do not consume user
    // persistence/provider configuration, including an explicit env file.
    let env_report = (!memvault_cli::skips_startup_env(&cli.command))
        .then(|| memvault_core::env_file::load(cli.env_file.as_deref()));

    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
    if let Some(env_report) = env_report {
        memvault_core::env_file::log_report(&env_report);
    }

    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // Reaching this match means `run` returned and its store —
            // including the Markdown backend's directory lock — was already
            // dropped by normal stack unwinding. Command implementations must
            // never `process::exit` while holding the store (issue #4); exit
            // codes are produced here, at the top level, after cleanup.
            if e.downcast_ref::<memvault_cli::UsageError>().is_some() {
                // Usage errors print their message at the detection site;
                // exit 2, matching the historical `process::exit(2)`.
                return ExitCode::from(2);
            }
            // Everything else keeps the old `main() -> Result` behavior:
            // Debug-print the error chain, exit 1.
            eprintln!("Error: {e:?}");
            ExitCode::FAILURE
        }
    }
}
