//! `knobhub.exe`: the command-line tool. See `knobhub help`.

fn main() -> std::process::ExitCode {
    knobhub_agent::cli::run()
}
