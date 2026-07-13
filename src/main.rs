fn main() {
    if let Err(error) = skillbench_cli::cli::main(std::env::args().skip(1).collect()) {
        eprintln!("skillbench: {error}");
        std::process::exit(1);
    }
}
