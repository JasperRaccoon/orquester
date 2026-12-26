//! The `orquester-daemon` binary.
fn main() {
    let code = rt::runtime::run(orq_root_8::cli::run_cli(&rt::process::args()));
    rt::process::exit(code.into())
}
