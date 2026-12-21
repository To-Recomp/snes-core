fn main() {
    if let Err(e) = snes_frontend::cli::run("snes-run", None) {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
