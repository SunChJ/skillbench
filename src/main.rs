fn main() {
    let result = skillbench_cli::codex::install_interrupt_handler()
        .and_then(|()| skillbench_cli::cli::main(std::env::args().skip(1).collect()));
    if let Err(error) = result {
        eprintln!("skillbench: {error}");
        let exit_code = skillbench_cli::codex::interrupt_signal(error.as_ref())
            .map(|signal| 128 + signal)
            .unwrap_or(1);
        std::process::exit(exit_code);
    }
}
