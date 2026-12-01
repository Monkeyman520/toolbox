use std::process::ExitCode;

use clap::Parser;
use fsm_cli::cli::{Cli, Commands};

fn main() -> ExitCode {
    let cli = Cli::parse();

    let result = match cli.command {
        Commands::Split(args) => fsm_cli::split::run(&args),
        Commands::Verify(args) => fsm_cli::verify::run(&args),
        Commands::Merge(args) => fsm_cli::merge::run(&args),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::from(1)
        }
    }
}
