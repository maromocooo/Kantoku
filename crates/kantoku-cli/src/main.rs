//! `kantoku` — the headless Kantoku CLI (see [`kantoku_cli`]).

fn main() {
    let code = kantoku_cli::run(
        std::env::args_os(),
        &kantoku_cli::CliDeps::default(),
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    );
    std::process::exit(code);
}
