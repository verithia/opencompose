//! Terminal adapter to the authenticated, project-bound loopback listener.
use clap::{Args, Subcommand};
use oc_audio::{bounded_file::FileAccess, private_fs};
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const MAX_INPUT: usize = 4 * 1024 * 1024;
const MAX_RESPONSE: usize = 16 * 1024 * 1024;
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Args)]
pub struct Session {
    /// Explicit host incarnation from discover or start.
    #[arg(long, global = true)]
    host: Option<String>,
    #[arg(long, global = true)]
    workspace: Option<PathBuf>,
    #[arg(long, global = true)]
    project: Option<PathBuf>,
    #[arg(long, global = true)]
    session: Option<String>,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Start the windowless host. Supply --title for a new conversation or --session to reopen.
    Start {
        #[arg(long)]
        title: Option<String>,
        /// Compatibility flag (authored clip mode is always used).
        #[arg(long, hide = true)]
        clips: bool,
        /// Permit reversible edits subject to the saved session permission.
        #[arg(long)]
        allow_edits: bool,
        /// Native application executable (defaults to oc-gui next to ocp).
        #[arg(long)]
        host_bin: Option<PathBuf>,
    },
    Discover,
    Attach,
    Status,
    /// Recover recent request IDs and outcomes for this binding without replay.
    Recent,
    Tools,
    Schema {
        tool: String,
        /// Inspect one query or edit operation, for example move_range or transform_points.insert.
        #[arg(long)]
        op: Option<String>,
    },
    /// Pass the arguments object on standard input or in --file.
    Call {
        tool: String,
        /// Optional activity title. Use one line of plain text up to 160 characters.
        #[arg(long)]
        description: Option<String>,
        #[command(flatten)]
        input: Input,
    },
    /// Supply a JSON array of {tool,args,description?} edits, each with the base expected_revision in args.
    Batch {
        #[command(flatten)]
        input: Input,
    },
    Progress {
        id: String,
    },
    Cancel {
        id: String,
    },
    Artifact {
        id: String,
    },
    /// Read a bounded WAV page from a retained native audio reference.
    NativeAudio {
        reference: String,
        #[arg(long)]
        id: String,
        #[arg(long)]
        start_frame: u64,
        #[arg(long)]
        frame_count: usize,
    },
    /// Protect one native audio capture or a pair from archive eviction.
    PinNativeAudio {
        #[arg(required = true, num_args = 1..=2)]
        references: Vec<String>,
    },
    /// Release this conversation's references to native audio captures.
    ReleaseNativeAudio {
        #[arg(required = true, num_args = 1..=2)]
        references: Vec<String>,
    },
    Detach,
    Shutdown,
}

#[derive(Args)]
struct Input {
    #[arg(long)]
    id: String,
    #[arg(long)]
    file: Option<PathBuf>,
}

fn bounded(mut input: impl Read, cap: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input
        .by_ref()
        .take(cap as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "read_failed")?;
    if bytes.len() > cap {
        return Err("too_large");
    }
    Ok(bytes)
}

impl Input {
    fn value(&self) -> Result<Value> {
        let bytes = match &self.file {
            Some(path) => {
                if path.metadata().is_ok_and(|m| m.len() > MAX_INPUT as u64) {
                    return Err("too_large");
                }
                oc_audio::bounded_file::read_regular_state_file(path, MAX_INPUT)
                    .map_err(|_| "read_failed")?
            }
            None => bounded(std::io::stdin().lock(), MAX_INPUT)?,
        };
        serde_json::from_slice(&bytes).map_err(|_| "invalid_json")
    }
}

fn single_call(tool: String, args: Value, description: Option<String>) -> Value {
    let mut call = json!({"tool":tool,"args":args});
    if let Some(description) = description {
        call["description"] = json!(description);
    }
    call
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Endpoint {
    port: u16,
    pid: u32,
    token: String,
    version: String,
}

fn private(name: &str) -> Result<Vec<u8>> {
    private_fs::read_private(&private_fs::config_dir().join(name), 4096).map_err(|_| "discovery")
}

fn nonce() -> Result<String> {
    let mut bytes = [0; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "entropy")?;
    Ok(oc_market::verify::hex(&bytes))
}

/// Only the two fixed-size-header, bounded Content-Length responses issued
/// by this loopback protocol are accepted. No proxies, redirects or retries.
fn response(socket: &mut TcpStream, cap: usize, challenge: bool) -> Result<Vec<u8>> {
    let failure = if challenge {
        "unauthorized"
    } else {
        "indeterminate"
    };
    let mut headers = BufReader::new(socket).take(16384);
    let mut line = String::new();
    headers.read_line(&mut line).map_err(|_| failure)?;
    if !line.starts_with("HTTP/1.1 ") {
        return Err(failure);
    }
    match line.split_ascii_whitespace().nth(1) {
        Some("200") => {}
        Some("503") => return Err("busy"),
        Some("401") => return Err("unauthorized"),
        Some("413") => return Err("too_large"),
        _ => return Err(failure),
    }
    let mut length = None;
    let mut keep_alive = false;
    loop {
        line.clear();
        headers.read_line(&mut line).map_err(|_| failure)?;
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.trim_end().split_once(':').ok_or(failure)?;
        if name.eq_ignore_ascii_case("Content-Length") {
            if length.is_some() {
                return Err(failure);
            }
            length = value.trim().parse::<usize>().ok();
            if length.is_none() {
                return Err(failure);
            }
        } else if name.eq_ignore_ascii_case("Transfer-Encoding") {
            return Err(failure);
        } else if name.eq_ignore_ascii_case("Connection") {
            keep_alive = value.trim().eq_ignore_ascii_case("keep-alive");
        }
    }
    if challenge && !keep_alive {
        return Err(failure);
    }
    let length = length.filter(|n| *n <= cap).ok_or(failure)?;
    let mut body = vec![0; length];
    headers
        .into_inner()
        .read_exact(&mut body)
        .map_err(|_| failure)?;
    Ok(body)
}

impl Endpoint {
    fn read() -> Result<Self> {
        let endpoint: Self =
            serde_json::from_slice(&private("agent.json")?).map_err(|_| "discovery")?;
        if endpoint.port == 0
            || endpoint.pid == 0
            || endpoint.version != env!("CARGO_PKG_VERSION")
            || endpoint.token.len() != 64
            || !endpoint.token.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("discovery");
        }
        Ok(endpoint)
    }

    // The exit handler removes discovery before it flushes history and
    // releases the listener lock. A client can immediately start the same
    // project again after shutdown, so wait for both signals. A successor
    // owns a different reservation and must never delay the old shutdown.
    fn shutdown_finished(&self, current: Option<&Self>, lock: &Path) -> Result<bool> {
        if let Some(current) = current {
            return Ok(current.pid != self.pid || current.token != self.token);
        }
        let file =
            oc_audio::bounded_file::open_regular_no_follow(lock).map_err(|_| "shutdown_pending")?;
        match file.try_lock_shared() {
            Ok(()) => Ok(true),
            Err(std::fs::TryLockError::WouldBlock) => Ok(false),
            Err(std::fs::TryLockError::Error(_)) => Err("shutdown_pending"),
        }
    }

    fn post(&self, request: &Value) -> Result<Value> {
        let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, self.port);
        let mut socket = TcpStream::connect_timeout(&address.into(), Duration::from_secs(2))
            .map_err(|_| "unreachable")?;
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .map_err(|_| "transport")?;
        socket
            .set_write_timeout(Some(Duration::from_secs(5)))
            .map_err(|_| "transport")?;
        // Hold this exact socket until the response. A fresh connection
        // could point at a replacement listener after server verification.
        let challenge = nonce()?;
        write!(socket,"GET /session-proof/{challenge} HTTP/1.1\r\nHost: {address}\r\nConnection: keep-alive\r\n\r\n").map_err(|_|"unreachable")?;
        let signature: String = serde_json::from_slice(&response(&mut socket, 128, true)?)
            .map_err(|_| "unauthorized")?;
        let key = hmac::Key::new(hmac::HMAC_SHA256, self.token.as_bytes());
        let tag = oc_market::index::hex_decode(&signature).map_err(|_| "unauthorized")?;
        hmac::verify(&key, challenge.as_bytes(), &tag).map_err(|_| "unauthorized")?;

        let body = serde_json::to_vec(request).map_err(|_| "invalid_json")?;
        if body.len() > MAX_INPUT + 65536 {
            return Err("too_large");
        }
        socket
            .set_read_timeout(Some(Duration::from_secs(120)))
            .map_err(|_| "transport")?;
        write!(socket,"POST /session HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",self.token,body.len())
            .and_then(|()|socket.write_all(&body)).map_err(|_|"indeterminate")?;
        let bytes = response(&mut socket, MAX_RESPONSE, false)?;
        let result: Value = serde_json::from_slice(&bytes).map_err(|_| "indeterminate")?;
        let text = result.to_string();
        if !result["ok"].is_boolean()
            || text.contains(&self.token)
            || request["proof"]
                .as_str()
                .is_some_and(|proof| text.contains(proof))
        {
            return Err("indeterminate");
        }
        Ok(result)
    }
}

// Diagnostic text goes to stderr. The session JSON contains only the code.
fn access_error(access: FileAccess) -> &'static str {
    let notice = crate::project::access_notice(access);
    eprintln!("{}", notice.recovery);
    notice.code
}

impl Action {
    fn path_error(&self, error: std::io::Error) -> &'static str {
        if matches!(self, Self::Start { .. }) {
            access_error(error.kind().into())
        } else {
            "path"
        }
    }
}

fn canonical(path: Option<&Path>, action: &Action) -> Result<PathBuf> {
    let path = path.ok_or("binding_required")?;
    let path = match path.canonicalize() {
        Ok(path) => path,
        Err(error)
            if matches!(action, Action::Shutdown)
                && error.kind() == std::io::ErrorKind::NotFound =>
        {
            // Use the original spelling from discovery if even the parent
            // directory was renamed. The owner proof and binding still apply.
            let original = std::path::absolute(path).map_err(|_| "path")?;
            match (
                original.parent().and_then(|dir| dir.canonicalize().ok()),
                original.file_name(),
            ) {
                (Some(parent), Some(file)) => parent.join(file),
                _ => original,
            }
        }
        Err(error) => return Err(action.path_error(error)),
    };
    path.to_str().ok_or("path")?;
    Ok(path)
}

fn send_shutdown(
    workspace: &Path,
    project: &Path,
    mut post: impl FnMut(&Path, &Path) -> Result<Value>,
) -> Result<Value> {
    let absolute = |path: &Path| -> Result<PathBuf> {
        let path = std::path::absolute(path).map_err(|_| "path")?;
        path.to_str().ok_or("path")?;
        Ok(path)
    };
    let original = (absolute(workspace)?, absolute(project)?);
    let mut refusal = None;
    if original.1.starts_with(&original.0) {
        // The launch spelling still identifies the host when the same names
        // resolve elsewhere. Try aliases only after a definite rejection.
        let reply = post(&original.0, &original.1)?;
        if reply["code"] != "binding" {
            return Ok(reply);
        }
        refusal = Some(reply);
    }
    let scope = || {
        let workspace = canonical(Some(workspace), &Action::Shutdown)?;
        let project = canonical(Some(project), &Action::Shutdown)?;
        project
            .starts_with(&workspace)
            .then_some((workspace, project))
            .ok_or("path")
    };
    match scope() {
        Ok(scope) if scope != original => post(&scope.0, &scope.1),
        Ok(_) => refusal.ok_or("path"),
        Err(error) => refusal.ok_or(error),
    }
}

// Keep discovery stdout compatible with clients that expect just ok and code.
// Only the local, fixed recovery text is suitable for the terminal.
fn discovery_reply(mut reply: Value, mut diagnostics: impl Write) -> Value {
    if reply["ok"] == false
        && reply["code"] == "binding"
        && let Some(hint) = reply
            .as_object_mut()
            .and_then(|fields| fields.remove("hint"))
        && hint == "select_conversation"
    {
        let _ = writeln!(
            diagnostics,
            "Open the AI panel and select a conversation for the saved project, then run ocp session discover again."
        );
    }
    reply
}

impl Session {
    fn run(self, launch: impl FnOnce(Option<PathBuf>, Value) -> Result<Value>) -> Result<Value> {
        if matches!(self.command, Action::Discover) {
            let reply = Endpoint::read()?.post(&json!({"action":"discover"}))?;
            return Ok(discovery_reply(reply, std::io::stderr()));
        }
        if matches!(self.command, Action::Shutdown) {
            return self.shutdown();
        }
        let workspace = canonical(self.workspace.as_deref(), &self.command)?;
        let project = canonical(self.project.as_deref(), &self.command)?;
        let metadata = |path: &Path| {
            path.metadata()
                .map_err(|error| self.command.path_error(error))
        };
        if !project.starts_with(&workspace)
            || !metadata(&workspace)?.is_dir()
            || !metadata(&project)?.is_file()
        {
            return Err("path");
        }
        if let Action::Start {
            title,
            clips: _,
            allow_edits,
            host_bin,
        } = self.command
        {
            if self.host.is_some()
                || self.session.is_some() == title.is_some()
                || title
                    .as_ref()
                    .is_some_and(|s| s.trim().is_empty() || s.len() > 200)
            {
                return Err("arguments");
            }
            return launch(
                host_bin,
                json!({"workspace":workspace,"project":project,"session":self.session,
                "title":title,"clips":true,"allow_edits":allow_edits}),
            );
        }
        let host = self.host.ok_or("binding_required")?;
        let session = self.session.ok_or("binding_required")?;
        let binding =
            json!({"workspace":workspace,"project":project,"session":session,"host":host});
        let mut request = match self.command {
            Action::Start { .. } | Action::Discover | Action::Shutdown => unreachable!(),
            Action::Attach => json!({"action":"attach"}),
            Action::Status => json!({"action":"status"}),
            Action::Recent => json!({"action":"recent"}),
            Action::Tools => json!({"action":"tools"}),
            Action::Schema { tool, op } => {
                let mut request = json!({"action":"schema","tool":tool});
                if let Some(op) = op {
                    request["op"] = json!(op);
                }
                request
            }
            Action::Call {
                tool,
                description,
                input,
            } => {
                let call = single_call(tool, input.value()?, description);
                json!({"action":"invoke","id":input.id,"calls":[call]})
            }
            Action::Batch { input } => {
                json!({"action":"invoke","id":input.id,"batch":true,"calls":input.value()?})
            }
            Action::Progress { id } => json!({"action":"progress","id":id}),
            Action::Cancel { id } => json!({"action":"cancel","id":id}),
            Action::Artifact { id } => json!({"action":"artifact","id":id}),
            Action::NativeAudio {
                reference,
                id,
                start_frame,
                frame_count,
            } => json!({
                "action":"native_audio","id":id,"reference":reference,"start_frame":start_frame,"frame_count":frame_count
            }),
            Action::PinNativeAudio { references } => {
                json!({"action":"pin_native_audio","references":references})
            }
            Action::ReleaseNativeAudio { references } => {
                json!({"action":"release_native_audio","references":references})
            }
            Action::Detach => json!({"action":"detach"}),
        };
        request["binding"] = binding;
        Endpoint::read()?.post(&request)
    }

    fn shutdown(self) -> Result<Value> {
        let workspace = self.workspace.as_deref().ok_or("binding_required")?;
        let project = self.project.as_deref().ok_or("binding_required")?;
        let host = self.host.ok_or("binding_required")?;
        let session = self.session.ok_or("binding_required")?;
        let endpoint = Endpoint::read()?;
        let proof = owner_proof(&host, endpoint.pid)?;
        let result = send_shutdown(workspace, project, |workspace, project| {
            endpoint.post(&json!({"action":"shutdown","proof":proof,
                "binding":{"workspace":workspace,"project":project,"host":host,"session":session}}))
        })?;
        if result["ok"] == true {
            let until = Instant::now() + Duration::from_secs(10);
            let lock = private_fs::config_dir().join("agent.lock");
            while !endpoint.shutdown_finished(Endpoint::read().ok().as_ref(), &lock)? {
                if Instant::now() >= until {
                    return Err("shutdown_pending");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        Ok(result)
    }

    pub fn print(self) -> bool {
        let value = self.run(start).unwrap_or_else(local_failure_reply);
        println!("{value}");
        value["ok"] == true
    }
}

fn local_failure_reply(code: &'static str) -> Value {
    let mut reply = json!({"ok":false,"code":code});
    let message = match code {
        "arguments" => "For start, supply exactly one of --title and --session. Omit --host.",
        "binding_required" => {
            "Supply the host, conversation, workspace, and project from session start or discover."
        }
        "invalid_json" => "Supply valid JSON on standard input or through --file.",
        "read_failed" => "Could not read the request body. Check the input or --file.",
        "too_large" => "The request exceeds the session input limit.",
        "path" => "Supply a saved project inside the specified workspace directory.",
        "host_missing" => {
            "The windowless host executable was not found. Supply its path with --host-bin."
        }
        "start_failed" => {
            "The windowless host exited before becoming ready. Check the host executable and selected profile."
        }
        "start_timeout" => "The windowless host did not become ready before the startup timeout.",
        "project" => {
            "The host could not open the project. Check the saved project with ocp validate."
        }
        _ => return reply,
    };
    reply["message"] = json!(message);
    reply
}

fn owner_proof(host: &str, pid: u32) -> Result<String> {
    let bytes = private("session-owner.json").map_err(|_| "not_owner")?;
    parse_owner(&bytes, host, pid)
}

fn parse_owner(bytes: &[u8], host: &str, pid: u32) -> Result<String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Owner {
        host: String,
        pid: u32,
        proof: String,
    }
    let owner: Owner = serde_json::from_slice(bytes).map_err(|_| "not_owner")?;
    if owner.host != host
        || owner.pid != pid
        || owner.proof.len() != 64
        || !owner.proof.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("not_owner");
    }
    Ok(owner.proof)
}

// The host may lack read access even if this process resolved both paths.
fn launch_failure(exit: Option<i32>) -> &'static str {
    match exit {
        Some(3) => "busy",
        Some(4) => "binding",
        Some(5) => "project",
        Some(6) => access_error(FileAccess::Missing),
        Some(7) => access_error(FileAccess::Denied),
        Some(8) => access_error(FileAccess::TimedOut),
        Some(9) => access_error(FileAccess::Unavailable),
        Some(10) => "project_in_use",
        Some(11) => "session_in_use",
        _ => "start_failed",
    }
}

fn start(host_bin: Option<PathBuf>, mut launch: Value) -> Result<Value> {
    let bin = match host_bin {
        Some(path) => path,
        None => std::env::current_exe()
            .map_err(|_| "host_missing")?
            .with_file_name(format!("oc-gui{}", std::env::consts::EXE_SUFFIX)),
    }
    .canonicalize()
    .map_err(|_| "host_missing")?;
    let proof = nonce()?;
    launch["proof"] = json!(proof);
    if launch.to_string().len() > 32768 {
        return Err("too_large");
    }
    // A caller capturing the reply must see EOF as soon as this CLI exits.
    // Redirecting the child's stdio alone leaves the original inheritable
    // pipe writers open in a long-lived Windows host.
    #[cfg(windows)]
    oc_host::child_process::prevent_stdio_inheritance().map_err(|_| "start_failed")?;
    let mut child = Command::new(bin)
        .arg("--session-host")
        .env("OPENCOMPOSE_HEADLESS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "start_failed")?;
    let ready = (|| {
        child
            .stdin
            .take()
            .ok_or("start_failed")?
            .write_all(launch.to_string().as_bytes())
            .map_err(|_| "start_failed")?;
        let until = Instant::now() + Duration::from_secs(30);
        while Instant::now() < until {
            if let Some(status) = child.try_wait().map_err(|_| "start_failed")? {
                return Err(launch_failure(status.code()));
            }
            if let Ok(endpoint) = Endpoint::read()
                && endpoint.pid == child.id()
                && let Ok(ready) = endpoint.post(&json!({"action":"ready","proof":proof}))
                && ready["ok"] == true
                && ready["mode"] == "standalone"
                && ready["project"] == launch["project"]
                && ready["workspace"] == launch["workspace"]
                && (launch["session"].is_null() || launch["session"] == ready["session"])
            {
                let host = ready["host"].as_str().ok_or("start_failed")?;
                if owner_proof(host, child.id())? != proof {
                    return Err("not_owner");
                }
                return Ok(ready);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err("start_timeout")
    })();
    if ready.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    ready
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use std::net::TcpListener;

    #[test]
    fn external_description_is_forwarded_as_optional_call_metadata() {
        let args = json!({"view":"summary"});
        for extra in [vec![], vec!["--description", "Inspect the chorus"]] {
            let description = extra.get(1).copied();
            let mut command = vec!["ocp", "session", "call", "project_get", "--id", "summary"];
            command.extend(extra);
            let crate::Commands::Session(session) =
                crate::Cli::try_parse_from(command).unwrap().command
            else {
                panic!("expected session command")
            };
            let Action::Call {
                tool,
                description: supplied,
                ..
            } = session.command
            else {
                panic!("expected call command")
            };
            let wire = single_call(tool, args.clone(), supplied);
            assert_eq!(wire["tool"], "project_get");
            assert_eq!(wire["args"], args);
            assert_eq!(wire.get("description").and_then(Value::as_str), description);
        }
    }

    #[test]
    fn local_session_failures_explain_input_and_startup_errors() {
        for (code, guidance) in [
            ("invalid_json", "standard input"),
            ("binding_required", "session start or discover"),
            ("host_missing", "--host-bin"),
            ("project", "ocp validate"),
        ] {
            let reply = local_failure_reply(code);
            assert_eq!(reply["code"], code);
            assert!(reply["message"].as_str().unwrap().contains(guidance));
        }
    }

    #[test]
    fn desktop_discovery_keeps_binding_json_and_prints_only_the_known_hint() {
        let mut diagnostics = Vec::new();
        let binding = json!({"ok":false,"code":"binding"});
        for (hint, expected) in [
            (
                "select_conversation",
                "Open the AI panel and select a conversation for the saved project, then run ocp session discover again.\n",
            ),
            ("unknown", ""),
        ] {
            diagnostics.clear();
            let mut reply = binding.clone();
            reply["hint"] = json!(hint);
            assert_eq!(discovery_reply(reply, &mut diagnostics), binding);
            assert_eq!(diagnostics, expected.as_bytes());
        }
        for reply in [
            binding,
            json!({"ok":false,"code":"unavailable"}),
            json!({"ok":true,"mode":"desktop","attached":false}),
        ] {
            diagnostics.clear();
            assert_eq!(discovery_reply(reply.clone(), &mut diagnostics), reply);
            assert!(diagnostics.is_empty());
        }
    }

    #[test]
    fn project_access_reports_the_same_failure_before_and_after_host_launch() {
        use std::io::ErrorKind;
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("song.ocp");
        let session = || {
            let crate::Commands::Session(session) = crate::Cli::try_parse_from([
                "ocp",
                "session",
                "start",
                "--workspace",
                root.path().to_str().unwrap(),
                "--project",
                project.to_str().unwrap(),
                "--title",
                "Sketch",
            ])
            .unwrap()
            .command
            else {
                panic!()
            };
            session
        };
        assert_eq!(
            session().run(|_, _| panic!("must reject before launch")),
            Err("project_not_found")
        );
        assert!(!project.exists());
        let mut unavailable = session();
        unavailable.workspace = Some(root.path().join("missing"));
        assert_eq!(unavailable.run(|_, _| panic!()), Err("project_not_found"));
        for (kind, status, expected) in [
            (ErrorKind::NotFound, 6, "project_not_found"),
            (ErrorKind::PermissionDenied, 7, "project_access_denied"),
            (ErrorKind::TimedOut, 8, "project_access_timeout"),
            (ErrorKind::Other, 9, "project_unavailable"),
        ] {
            let error = std::io::Error::new(kind, "private file name");
            assert_eq!(session().command.path_error(error), expected);
            assert_eq!(launch_failure(Some(status)), expected);
        }
        assert_eq!(launch_failure(Some(3)), "busy");
        assert_eq!(launch_failure(Some(4)), "binding");
        assert_eq!(launch_failure(Some(5)), "project");
        assert_eq!(launch_failure(Some(10)), "project_in_use");
        assert_eq!(launch_failure(Some(11)), "session_in_use");
        assert_eq!(launch_failure(None), "start_failed");
        std::fs::create_dir(&project).unwrap();
        assert_eq!(session().run(|_, _| panic!()), Err("path"));
        std::fs::remove_dir(&project).unwrap();
        std::fs::write(&project, b"demo").unwrap();
        let other = tempfile::tempdir().unwrap();
        let mut outside = session();
        outside.workspace = Some(other.path().to_owned());
        assert_eq!(outside.run(|_, _| panic!()), Err("path"));
        assert_eq!(session().run(|_, _| Ok(json!(true))), Ok(json!(true)));
    }

    #[test]
    fn only_shutdown_preserves_an_absent_original_path() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("project.ocp");
        std::fs::write(&path, b"score").unwrap();
        let expected = canonical(Some(&path), &Action::Status).unwrap();
        std::fs::rename(&path, root.path().join("moved.ocp")).unwrap();
        assert_eq!(canonical(Some(&path), &Action::Status), Err("path"));
        assert_eq!(
            canonical(Some(&path), &Action::Shutdown),
            Ok(expected.clone())
        );
        assert!(!path.exists());
        let workspace = expected.parent().unwrap();
        let mut attempts = 0;
        let reply = send_shutdown(workspace, &expected, |sent_workspace, sent_project| {
            attempts += 1;
            assert_eq!(sent_workspace, workspace);
            assert_eq!(sent_project, expected);
            Ok(json!({"ok":false,"code":"save_failed"}))
        })
        .unwrap();
        assert_eq!(reply["code"], "save_failed");
        assert_eq!(attempts, 1);
    }

    #[cfg(unix)]
    #[test]
    fn shutdown_tries_the_original_binding_before_resolving_aliases() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let original = root.join("original");
        let replacement = root.join("replacement");
        std::fs::create_dir(&original).unwrap();
        std::fs::create_dir(&replacement).unwrap();
        std::fs::write(replacement.join("Song.ocp"), b"different project").unwrap();
        std::fs::rename(&original, root.join("moved")).unwrap();
        std::os::unix::fs::symlink(&replacement, &original).unwrap();
        let project = original.join("Song.ocp");
        let mut attempts = Vec::new();
        let reply = send_shutdown(&original, &project, |workspace, project| {
            attempts.push((workspace.to_owned(), project.to_owned()));
            Ok(json!({"ok":true,"shutdown":true}))
        })
        .unwrap();
        assert_eq!(reply["shutdown"], true);
        assert_eq!(attempts, [(original.clone(), project.clone())]);

        attempts.clear();
        send_shutdown(&original, &project, |workspace, project| {
            attempts.push((workspace.to_owned(), project.to_owned()));
            if attempts.len() == 1 {
                Ok(json!({"ok":false,"code":"binding"}))
            } else {
                Ok(json!({"ok":true,"shutdown":true}))
            }
        })
        .unwrap();
        assert_eq!(
            attempts,
            [
                (original, project),
                (replacement.clone(), replacement.join("Song.ocp"))
            ]
        );
    }

    #[test]
    fn shutdown_waits_for_the_listener_lock_but_never_for_a_replacement_host() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.lock");
        let host = std::fs::File::create(&path).unwrap();
        host.lock().unwrap();
        let endpoint = Endpoint {
            port: 1234,
            pid: 10,
            token: nonce().unwrap(),
            version: String::new(),
        };
        let replacement = Endpoint {
            port: endpoint.port,
            pid: endpoint.pid,
            token: nonce().unwrap(),
            version: String::new(),
        };
        assert!(!endpoint.shutdown_finished(Some(&endpoint), &path).unwrap());
        assert!(!endpoint.shutdown_finished(None, &path).unwrap());
        assert!(
            endpoint
                .shutdown_finished(Some(&replacement), &path)
                .unwrap()
        );
        drop(host);
        assert!(endpoint.shutdown_finished(None, &path).unwrap());
        // A successful check must drop its own shared probe immediately.
        std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap()
            .try_lock()
            .unwrap();
    }

    #[test]
    fn shutdown_proof_is_bound_to_a_single_host_and_process() {
        let proof = nonce().unwrap();
        let bytes = json!({"host":"test","pid":42,"proof":proof}).to_string();
        assert!(parse_owner(bytes.as_bytes(), "test", 42).is_ok_and(|stored| stored == proof));
        assert!(parse_owner(bytes.as_bytes(), "other", 42).is_err());
        assert!(parse_owner(bytes.as_bytes(), "test", 41).is_err());
        assert!(parse_owner(br#"{"host":"test","pid":42,"proof":""}"#, "test", 42).is_err());
    }

    fn headers(socket: &TcpStream) -> String {
        let mut reader = BufReader::new(socket);
        let mut text = String::new();
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            text.push_str(&line);
            if line == "\r\n" {
                break;
            }
        }
        if let Some(length) = text
            .lines()
            .find_map(|line| line.strip_prefix("Content-Length: "))
        {
            let mut body = vec![0; length.parse().unwrap()];
            reader.read_exact(&mut body).unwrap();
        }
        text
    }

    #[test]
    fn endpoint_rejects_redirects_and_never_discloses_credentials_to_a_stale_port() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let endpoint = Endpoint {
            port: listener.local_addr().unwrap().port(),
            pid: 1,
            token: nonce().unwrap(),
            version: String::new(),
        };
        std::thread::scope(|threads| {
            let server=threads.spawn(||{
                let (mut socket,_)=listener.accept().unwrap();
                let request=headers(&socket);
                assert!(!request.contains(&endpoint.token));
                assert!(!request.to_lowercase().contains("authorization"));
                write!(socket,"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            });
            assert_eq!(
                endpoint.post(&json!({"action":"discover"})),
                Err("unauthorized")
            );
            server.join().unwrap();
        });
    }

    #[test]
    fn a_disconnected_challenge_never_sends_credentials_on_a_replacement_connection() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let endpoint = Endpoint {
            port: listener.local_addr().unwrap().port(),
            pid: 1,
            token: nonce().unwrap(),
            version: String::new(),
        };
        std::thread::scope(|threads| {
            let server=threads.spawn(||{
                let(mut stream,_)=listener.accept().unwrap();
                let request=headers(&stream);
                let challenge=request.split_whitespace().nth(1).unwrap().strip_prefix("/session-proof/").unwrap();
                let key=hmac::Key::new(hmac::HMAC_SHA256,endpoint.token.as_bytes());
                let signature=json!(oc_market::verify::hex(hmac::sign(&key,challenge.as_bytes()).as_ref())).to_string();
                write!(stream,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{signature}",signature.len()).unwrap();
                drop(stream);
            });
            let result = endpoint.post(&json!({"action":"discover"}));
            server.join().unwrap();
            listener.set_nonblocking(true).unwrap();
            assert!(listener.accept().is_err());
            assert!(result.is_err());
        });
    }

    #[test]
    fn ambiguous_or_unbounded_responses_are_rejected() {
        for headers in [
            "Transfer-Encoding: chunked\r\nContent-Length: 2".to_owned(),
            "Content-Length: 2\r\nContent-Length: 2".to_owned(),
            "Content-Length: 1025".to_owned(),
            format!("Extra: {}\r\nContent-Length: 2", "x".repeat(16384)),
        ] {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (mut server, _) = listener.accept().unwrap();
            write!(server, "HTTP/1.1 200 OK\r\n{headers}\r\n\r\n{{}}").unwrap();
            drop(server);
            assert!(response(&mut client, 1024, false).is_err());
        }
    }

    #[test]
    fn authenticated_replies_do_not_echo_endpoint_or_launch_secrets() {
        for launch in [false, true] {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let endpoint = Endpoint {
                port: listener.local_addr().unwrap().port(),
                pid: 1,
                token: nonce().unwrap(),
                version: String::new(),
            };
            let proof = nonce().unwrap();
            std::thread::scope(|threads| {
                let server=threads.spawn(||{
                    let (mut socket,_)=listener.accept().unwrap();
                    let request=headers(&socket);
                    let challenge=request.split_whitespace().nth(1).unwrap().strip_prefix("/session-proof/").unwrap();
                    let key=hmac::Key::new(hmac::HMAC_SHA256,endpoint.token.as_bytes());
                    let signature=json!(oc_market::verify::hex(hmac::sign(&key,challenge.as_bytes()).as_ref())).to_string();
                    write!(socket,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{signature}",signature.len()).unwrap();
                    let request=headers(&socket);
                    assert!(request.contains(&endpoint.token));
                    let secret=if launch{&proof}else{&endpoint.token};
                    let reply=json!({"ok":true,"unexpected":secret}).to_string();
                    write!(socket,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",reply.len()).unwrap();
                });
                assert_eq!(
                    endpoint.post(&json!({"action":"ready","proof":proof})),
                    Err("indeterminate")
                );
                server.join().unwrap();
            });
        }
    }

    #[test]
    fn session_start_selects_one_reader_in_the_existing_launch_request() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        let project = workspace.join("song.ocp");
        std::fs::write(&project, "@project Song").unwrap();
        let parse = |flags: &[&str]| {
            let args = [
                "ocp",
                "session",
                "start",
                "--workspace",
                workspace.to_str().unwrap(),
                "--project",
                project.to_str().unwrap(),
            ];
            crate::Cli::try_parse_from(args.into_iter().chain(flags.iter().copied()))
        };

        for reader in [None, Some("--clips")] {
            for (binding, reopen) in [("--title", false), ("--session", true)] {
                let mut flags = vec![binding, "demo"];
                flags.extend(reader);
                let crate::Commands::Session(session) = parse(&flags).unwrap().command else {
                    panic!()
                };
                // Capture the exact request before a child or listener is created.
                let request = session.run(|_, request| Ok(request)).unwrap();
                assert_eq!(
                    request,
                    json!({
                        "workspace":workspace, "project":project, "clips":true,
                        "title":(!reopen).then_some("demo"), "session":reopen.then_some("demo"),
                        "allow_edits":false,
                    })
                );
            }
        }
        assert!(matches!(
            parse(&["--title", "demo", "--score"]),
            Err(error) if error.kind() == clap::error::ErrorKind::UnknownArgument
        ));
    }

    #[test]
    fn session_options_bind_on_either_side_and_arguments_are_bounded() {
        let cli = crate::Cli::try_parse_from([
            "ocp",
            "session",
            "--workspace",
            "works",
            "--project",
            "song.ocp",
            "call",
            "list_skills",
            "--id",
            "inspect",
            "--host",
            "selected",
            "--session",
            "one",
            "--file",
            "data.json",
        ])
        .unwrap();
        let crate::Commands::Session(session) = cli.command else {
            panic!()
        };
        assert_eq!(session.host.as_deref(), Some("selected"));
        assert_eq!(session.session.as_deref(), Some("one"));
        assert_eq!(bounded(&b"1234"[..], 3), Err("too_large"));
        let dir = tempfile::tempdir().unwrap();
        let input = Input {
            id: "inspect".into(),
            file: Some(dir.path().join("данные.json")),
        };
        let file = input.file.as_ref().unwrap();
        std::fs::write(file, "{").unwrap();
        assert_eq!(input.value(), Err("invalid_json"));
        std::fs::write(file, "{}").unwrap();
        assert_eq!(input.value(), Ok(json!({})));
        std::fs::File::create(file)
            .unwrap()
            .set_len(MAX_INPUT as u64 + 1)
            .unwrap();
        assert_eq!(input.value(), Err("too_large"));
    }
}
