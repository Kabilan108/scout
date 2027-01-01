use std::process::ExitCode;

fn main() -> ExitCode {
    scout_app::memory::configure();
    ExitCode::from(scout_app::cli::main(std::env::args_os().skip(1).collect()))
}
