use crate::metrics::read_thread_id;
use crate::{Result, error};
use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

static INTERRUPT_SIGNAL: AtomicI32 = AtomicI32::new(0);

#[derive(Debug)]
pub struct Interrupted {
    signal: i32,
}

impl std::fmt::Display for Interrupted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "interrupted by signal {}", self.signal)
    }
}

impl std::error::Error for Interrupted {}

#[cfg(unix)]
extern "C" fn record_interrupt(signal: libc::c_int) {
    INTERRUPT_SIGNAL.store(signal, Ordering::Relaxed);
}

pub fn install_interrupt_handler() -> Result<()> {
    INTERRUPT_SIGNAL.store(0, Ordering::Relaxed);
    #[cfg(unix)]
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let handler = record_interrupt as *const () as libc::sighandler_t;
        let previous = unsafe { libc::signal(signal, handler) };
        if previous == libc::SIG_ERR {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(())
}

pub fn check_interrupted() -> Result<()> {
    let signal = INTERRUPT_SIGNAL.load(Ordering::Relaxed);
    if signal != 0 {
        Err(Interrupted { signal }.into())
    } else {
        Ok(())
    }
}

pub fn is_interrupted(error: &(dyn std::error::Error + Send + Sync + 'static)) -> bool {
    error.downcast_ref::<Interrupted>().is_some()
}

pub fn interrupt_signal(error: &(dyn std::error::Error + Send + Sync + 'static)) -> Option<i32> {
    error
        .downcast_ref::<Interrupted>()
        .map(|interrupted| interrupted.signal)
}

#[derive(Debug)]
pub struct ProcessResult {
    pub exit_code: i32,
    pub signal: Option<String>,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug)]
pub struct CodexResult {
    pub exit_code: i32,
    pub signal: Option<String>,
    pub wall_ms: f64,
    pub events_path: PathBuf,
    pub stderr_path: PathBuf,
    pub last_message_path: PathBuf,
    pub thread_id: Option<String>,
    pub session_path: Option<PathBuf>,
}

pub struct CodexRequest<'a> {
    pub cwd: &'a Path,
    pub codex_home: &'a Path,
    pub output_dir: &'a Path,
    pub prompt: &'a str,
    pub model: &'a str,
    pub reasoning_effort: &'a str,
    pub sandbox: &'a str,
    pub output_schema: Option<&'a Path>,
    pub resume_session_id: Option<&'a str>,
}

pub fn run_codex(request: CodexRequest<'_>) -> Result<CodexResult> {
    fs::create_dir_all(request.output_dir)?;
    fs::create_dir_all(request.codex_home)?;
    let auth_path = install_auth(request.codex_home)?;
    let events_path = request.output_dir.join("events.jsonl");
    let stderr_path = request.output_dir.join("stderr.log");
    let last_message_path = request.output_dir.join(if request.output_schema.is_some() {
        "response.json"
    } else {
        "last-message.md"
    });
    let mut args = Vec::<String>::new();
    args.push("exec".into());
    if request.resume_session_id.is_some() {
        args.push("resume".into());
    }
    args.extend([
        "--json".into(),
        "--ignore-user-config".into(),
        "--ignore-rules".into(),
        "--model".into(),
        request.model.into(),
        "-c".into(),
        format!(
            "model_reasoning_effort={}",
            serde_json::to_string(request.reasoning_effort)?
        ),
        "-c".into(),
        "model_reasoning_summary=\"auto\"".into(),
        "-c".into(),
        "personality=\"pragmatic\"".into(),
    ]);
    if let Some(schema) = request.output_schema {
        args.push("--output-schema".into());
        args.push(schema.to_string_lossy().into_owned());
    }
    args.push("--output-last-message".into());
    args.push(last_message_path.to_string_lossy().into_owned());
    if let Some(session_id) = request.resume_session_id {
        args.push(session_id.into());
    } else {
        args.extend([
            "--sandbox".into(),
            request.sandbox.into(),
            "--cd".into(),
            request.cwd.to_string_lossy().into_owned(),
        ]);
    }
    args.push("-".into());

    let started = Instant::now();
    let run = (|| -> Result<std::process::ExitStatus> {
        check_interrupted()?;
        let mut child = Command::new("codex")
            .args(&args)
            .current_dir(request.cwd)
            .env("CODEX_HOME", request.codex_home)
            .stdin(Stdio::piped())
            .stdout(Stdio::from(File::create(&events_path)?))
            .stderr(Stdio::from(File::create(&stderr_path)?))
            .spawn()?;
        child
            .stdin
            .take()
            .ok_or_else(|| error("failed to open Codex stdin"))?
            .write_all(request.prompt.as_bytes())?;
        wait_for_child(&mut child)
    })();
    if let Some(path) = auth_path {
        let _ = fs::remove_file(path);
    }
    let status = run?;
    let wall_ms = started.elapsed().as_secs_f64() * 1000.0;
    let thread_id = read_thread_id(&events_path)?;
    let found_session = thread_id.as_deref().and_then(|thread| {
        find_session(&request.codex_home.join("sessions"), thread)
            .ok()
            .flatten()
    });
    let stored_session = if let Some(source) = found_session {
        let destination = request.output_dir.join("session.jsonl");
        fs::copy(source, &destination)?;
        Some(destination)
    } else {
        None
    };
    Ok(CodexResult {
        exit_code: status.code().unwrap_or(1),
        signal: (!status.success()).then(|| format!("{status:?}")),
        wall_ms,
        events_path,
        stderr_path,
        last_message_path,
        thread_id: thread_id.or_else(|| request.resume_session_id.map(str::to_string)),
        session_path: stored_session,
    })
}

pub fn run_command(
    command: &str,
    args: &[&str],
    cwd: &Path,
    envs: &[(&str, &str)],
) -> Result<ProcessResult> {
    let output = Command::new(command)
        .args(args)
        .current_dir(cwd)
        .envs(envs.iter().copied())
        .output()?;
    Ok(ProcessResult {
        exit_code: output.status.code().unwrap_or(1),
        signal: (!output.status.success()).then(|| format!("{:?}", output.status)),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

pub fn command_version(command: &str) -> Option<String> {
    let output = Command::new(command).arg("--version").output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub fn run_shell(
    command: &str,
    cwd: &Path,
    stdout_path: &Path,
    stderr_path: &Path,
) -> Result<(i32, f64)> {
    let started = Instant::now();
    check_interrupted()?;
    let mut child = Command::new("sh")
        .args(["-c", command])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::from(File::create(stdout_path)?))
        .stderr(Stdio::from(File::create(stderr_path)?))
        .spawn()?;
    let status = wait_for_child(&mut child)?;
    Ok((
        status.code().unwrap_or(1),
        started.elapsed().as_secs_f64() * 1000.0,
    ))
}

fn wait_for_child(child: &mut Child) -> Result<ExitStatus> {
    loop {
        let signal = INTERRUPT_SIGNAL.load(Ordering::Relaxed);
        if signal != 0 {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Interrupted { signal }.into());
        }
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn install_auth(codex_home: &Path) -> Result<Option<PathBuf>> {
    if env::var_os("CODEX_API_KEY").is_some() {
        return Ok(None);
    }
    let source_home = env::var_os("SKILLBENCH_AUTH_HOME")
        .or_else(|| env::var_os("CODEX_HOME"))
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".codex")))
        .ok_or_else(|| error("cannot locate Codex auth home"))?;
    let source = source_home.join("auth.json");
    if !source.is_file() {
        return Err(error(format!(
            "Codex auth not found at {}; run codex login or set CODEX_API_KEY",
            source.display()
        )));
    }
    let destination = codex_home.join("auth.json");
    if source == destination {
        return Ok(None);
    }
    fs::copy(source, &destination)?;
    #[cfg(unix)]
    fs::set_permissions(&destination, fs::Permissions::from_mode(0o600))?;
    Ok(Some(destination))
}

fn find_session(directory: &Path, thread_id: &str) -> Result<Option<PathBuf>> {
    if !directory.is_dir() {
        return Ok(None);
    }
    let mut entries = fs::read_dir(directory)?.collect::<std::result::Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            if let Some(found) = find_session(&path, thread_id)? {
                return Ok(Some(found));
            }
        } else if entry.file_type()?.is_file()
            && path.extension().and_then(|extension| extension.to_str()) == Some("jsonl")
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.contains(thread_id))
        {
            return Ok(Some(path));
        }
    }
    Ok(None)
}
