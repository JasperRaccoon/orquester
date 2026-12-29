//! Port of apps/daemon/src/agent-isolation/cli-output.ts
//!
//! Agent isolation: runs an agent CLI once and answers what it printed.
use orq_agent_host_session_tools_1::agent_host::support::spawn::{SpawnProviderChildOptions, describe_exit, spawn_provider_child};
use orq_agent_host_support_2::agent_host::support::deadline::{DeadlineOptions, with_deadline};
use rt::str16;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const MAX_STDOUT_BYTES: usize = 8 * 1024 * 1024;

/// Runs `options.command` with stdin closed and answers its stdout. A spawn failure, a non-zero exit (with the last stderr lines), a
/// deadline or an output over 8 MB is an error text naming `label`, the command as error messages name it.
pub(super) async fn cli_output(options: SpawnProviderChildOptions, label: &str, timeout_ms: i64) -> Result<String, String> {
    let child = spawn_provider_child(options).map_err(|error| format!("{label} could not start: {}", error.message()))?;
    child.stdin.end();
    let stdout: Rc<RefCell<Vec<u8>>> = Rc::default();
    let stdout_bytes = Rc::new(Cell::new(0));
    let stderr: Rc<RefCell<String>> = Rc::default();
    let (out, bytes) = (stdout.clone(), stdout_bytes.clone());
    child.stdout.on_data(move |chunk| {
        if bytes.get() < MAX_STDOUT_BYTES {
            out.borrow_mut().extend_from_slice(chunk);
        }
        bytes.set(bytes.get() + chunk.len());
    });
    let err = stderr.clone();
    child.stderr.on_data(move |chunk| {
        let mut err = err.borrow_mut();
        err.push_str(&rt::stream::text(chunk));
        let kept = str16::slice_from(&err, -2048).into_owned();
        *err = kept;
    });
    let (exited, expired) = (child.exited.clone(), child.clone());
    let deadline = DeadlineOptions::new(label, timeout_ms).on_timeout(move || expired.kill().detach());
    let reason = match with_deadline(async move { Ok(exited.await) }, deadline).await {
        Ok(reason) => reason,
        Err(error) => {
            child.kill().await;
            return Err(error.message().to_owned());
        }
    };
    if reason.code() != Some(0) {
        let stderr = stderr.borrow();
        let lines: Vec<&str> = str16::trim(&stderr).split('\n').collect();
        let tail = lines[lines.len().saturating_sub(3)..].join("\n");
        let tail = if tail.is_empty() { tail } else { format!(": {tail}") };
        return Err(format!("{label} {}{tail}", describe_exit(&reason)));
    }
    if stdout_bytes.get() > MAX_STDOUT_BYTES {
        return Err(format!("{label} printed more than {MAX_STDOUT_BYTES} bytes"));
    }
    Ok(String::from_utf8_lossy(&stdout.take()).into_owned())
}
