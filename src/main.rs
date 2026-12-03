use std::process::ExitCode;

use cairnex::config::{Config, Parsed, HELP};

fn main() -> ExitCode {
    let parsed = Config::parse(
        std::env::args().skip(1),
        std::env::var("CAIRNEX_API_KEY").ok(),
    );
    let cfg = match parsed {
        Ok(Parsed::Run(cfg)) => *cfg,
        Ok(Parsed::Help) => {
            print!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Ok(Parsed::Version) => {
            println!("cairnex {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Err(msg) => {
            eprintln!("cairnex: {msg}");
            return ExitCode::from(2);
        }
    };

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("cairnex: cannot start runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(cairnex::run(cfg, async {
        let _ = tokio::signal::ctrl_c().await;
    }));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("cairnex: {msg}");
            ExitCode::FAILURE
        }
    }
}
