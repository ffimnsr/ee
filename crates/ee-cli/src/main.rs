// Thin entrypoint over the `ee_cli` library. Errors are rendered by
// `run_checked` with `Display`; returning `io::Result` here would make the
// standard library print `Error: Custom { .. }` debug wrappers.
fn main() -> std::process::ExitCode {
    ee_cli::run_checked()
}
