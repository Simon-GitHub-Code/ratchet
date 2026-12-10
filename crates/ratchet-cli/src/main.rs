use std::io;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    let code = ratchet_cli::run_with_stdin(&args, &mut stdin, &mut stdout, &mut stderr);
    ExitCode::from(code.as_u8())
}
