//! Terminal adapter to the authenticated, project-bound loopback listener.
use clap::{Args, Subcommand};
use oc_audio::private_fs;
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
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
        #[arg(long)]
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
    Tools,
    Schema {
        tool: String,
    },
    /// Pass the arguments object on standard input or in --file.
    Call {
        tool: String,
        #[command(flatten)]
        input: Input,
    },
    /// Supply a JSON array of {tool,args} edits, each with the base expected_revision.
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

    fn post(&self, request: &Value) -> Result<Value> {
        let http = reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|_| "transport")?;
        let base = format!("http://127.0.0.1:{}", self.port);
        // A stale port can belong to someone else. Verify a fresh challenge
        // before sending the credential, launch proof or any project text.
        let challenge = nonce()?;
        let proof = http
            .get(format!("{base}/session-proof/{challenge}"))
            .timeout(Duration::from_secs(3))
            .send()
            .map_err(|_| "unreachable")?;
        if proof.status() != reqwest::StatusCode::OK {
            return Err("unauthorized");
        }
        let signature: String =
            serde_json::from_slice(&bounded(proof, 128)?).map_err(|_| "unauthorized")?;
        let key = hmac::Key::new(hmac::HMAC_SHA256, self.token.as_bytes());
        let tag = oc_market::index::hex_decode(&signature).map_err(|_| "unauthorized")?;
        hmac::verify(&key, challenge.as_bytes(), &tag).map_err(|_| "unauthorized")?;

        let body = serde_json::to_vec(request).map_err(|_| "invalid_json")?;
        if body.len() > MAX_INPUT + 65536 {
            return Err("too_large");
        }
        let reply = http
            .post(format!("{base}/session"))
            .bearer_auth(&self.token)
            .header("Content-Type", "application/json")
            .body(body)
            .send()
            .map_err(|_| "indeterminate")?;
        if reply.status() != reqwest::StatusCode::OK {
            return Err(match reply.status().as_u16() {
                401 => "unauthorized",
                413 => "too_large",
                503 => "busy",
                _ => "transport",
            });
        }
        let bytes = bounded(reply, MAX_RESPONSE).map_err(|_| "indeterminate")?;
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

fn canonical(path: Option<&Path>) -> Result<PathBuf> {
    let path = path
        .ok_or("binding_required")?
        .canonicalize()
        .map_err(|_| "path")?;
    path.to_str().ok_or("path")?;
    Ok(path)
}

impl Session {
    fn run(self) -> Result<Value> {
        if matches!(self.command, Action::Discover) {
            return Endpoint::read()?.post(&json!({"action":"discover"}));
        }
        let workspace = canonical(self.workspace.as_deref())?;
        let project = canonical(self.project.as_deref())?;
        if !workspace.is_dir() || !project.is_file() || !project.starts_with(&workspace) {
            return Err("path");
        }
        if let Action::Start {
            title,
            clips,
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
            return start(
                host_bin,
                json!({"workspace":workspace,"project":project,"session":self.session,
                "title":title,"clips":clips,"allow_edits":allow_edits}),
            );
        }
        let host = self.host.ok_or("binding_required")?;
        let session = self.session.ok_or("binding_required")?;
        let binding =
            json!({"workspace":workspace,"project":project,"session":session,"host":host});
        let endpoint = Endpoint::read()?;
        let mut request = match self.command {
            Action::Start { .. } | Action::Discover => unreachable!(),
            Action::Attach => json!({"action":"attach"}),
            Action::Status => json!({"action":"status"}),
            Action::Tools => json!({"action":"tools"}),
            Action::Schema { tool } => json!({"action":"schema","tool":tool}),
            Action::Call { tool, input } => {
                json!({"action":"invoke","id":input.id,"calls":[{"tool":tool,"args":input.value()?}]})
            }
            Action::Batch { input } => {
                json!({"action":"invoke","id":input.id,"calls":input.value()?})
            }
            Action::Progress { id } => json!({"action":"progress","id":id}),
            Action::Cancel { id } => json!({"action":"cancel","id":id}),
            Action::Artifact { id } => json!({"action":"artifact","id":id}),
            Action::Detach => json!({"action":"detach"}),
            Action::Shutdown => {
                let owner: Value = serde_json::from_slice(
                    &private("session-owner.json").map_err(|_| "not_owner")?,
                )
                .map_err(|_| "not_owner")?;
                if owner["host"] != host || owner["pid"] != endpoint.pid {
                    return Err("not_owner");
                }
                json!({"action":"shutdown","proof":owner["proof"]})
            }
        };
        request["binding"] = binding;
        let result = endpoint.post(&request)?;
        if request["action"] == "shutdown" && result["ok"] == true {
            let until = Instant::now() + Duration::from_secs(10);
            while Endpoint::read()
                .is_ok_and(|current| current.pid == endpoint.pid && current.token == endpoint.token)
            {
                if Instant::now() >= until {
                    return Err("shutdown_pending");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        Ok(result)
    }

    pub fn print(self) -> bool {
        let value = self
            .run()
            .unwrap_or_else(|code| json!({"ok":false,"code":code}));
        println!("{value}");
        value["ok"] == true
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
                return Err(match status.code() {
                    Some(3) => "busy",
                    Some(4) => "binding",
                    Some(5) => "project",
                    _ => "start_failed",
                });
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
                let owner = json!({"host":ready["host"],"pid":child.id(),"proof":proof});
                private_fs::write_atomic(
                    &private_fs::config_dir().join("session-owner.json"),
                    owner.to_string().as_bytes(),
                )
                .map_err(|_| "owner_write")?;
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
    use std::{
        io::{BufRead, BufReader},
        net::{TcpListener, TcpStream},
    };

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
                    write!(socket,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{signature}",signature.len()).unwrap();
                    drop(socket);
                    let (mut socket,_)=listener.accept().unwrap();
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
