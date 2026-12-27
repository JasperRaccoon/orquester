//! The `orquester-daemon` binary.
use orq_root_8::cli::run_cli;
use rt::process;

fn main() {
    process::startup();
    let args = process::args();
    // Exits from inside the event loop, as `process.exit` does: tearing the runtime down first would wait for blocking work still running.
    rt::runtime::run(async {
        let code = run_cli(&args).await;
        process::exit(code.into())
    })
}
