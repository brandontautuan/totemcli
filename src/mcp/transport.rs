//! A single outstanding request per server. Never retry tool calls or forward
//! credentials across origins. Server messages cannot start a model request.
use super::catalog::Server;
use crate::{
    native::{Adapter, Worker, restricted_features},
    provider::{endpoint, read_json},
};
use anyhow::{Context, Result, bail, ensure};
use reqwest::{
    Client, Response, Url,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde_json::{Value, json};
use std::{env, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout, Command},
};

const MAX: usize = 2_000_000;
const VERSION: &str = "2025-11-25";

struct Pipes {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    _child: Worker,
}

fn variable(key: &str) -> Result<String> {
    env::var(key).context("An environment variable named by the MCP server is unset.")
}

fn base_environment(cmd: &mut Command) {
    cmd.env_clear();
    for key in [
        "PATH",
        "HOME",
        "USER",
        "LANG",
        "TMPDIR",
        "TEMP",
        "SYSTEMROOT",
        "APPDATA",
        "LOCALAPPDATA",
        "USERPROFILE",
    ] {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
}

fn valid_env_name(name: &str) -> bool {
    !name.is_empty() && !name.contains('=') && name.chars().all(|c| !c.is_control())
}

impl Pipes {
    fn build_command(config: &Value) -> Result<Command> {
        let program = config["command"].as_str().context("Missing MCP command.")?;
        ensure!(
            !program.is_empty() && program.chars().all(|c| !c.is_control()),
            "Invalid MCP command."
        );
        let mut cmd = Command::new(program);
        base_environment(&mut cmd);
        if let Some(dir) = config.get("cwd").filter(|v| !v.is_null()) {
            let dir = dir
                .as_str()
                .filter(|d| Path::new(d).is_absolute() && !d.contains('\0'))
                .context("Use an absolute MCP working directory.")?;
            cmd.current_dir(dir);
        }
        if let Some(args) = config.get("args").filter(|v| !v.is_null()) {
            for a in args.as_array().context("Expected MCP arguments.")? {
                let arg = a.as_str().context("Expected a string argument.")?;
                ensure!(!arg.contains('\0'), "Invalid MCP argument.");
                cmd.arg(arg);
            }
        }
        if let Some(keys) = config.get("env_vars").filter(|v| !v.is_null()) {
            for k in keys.as_array().context("Expected MCP variable names.")? {
                let k = k
                    .as_str()
                    .context("Expected an environment variable name.")?;
                ensure!(valid_env_name(k), "Invalid MCP environment variable name.");
                if let Some(v) = env::var_os(k) {
                    cmd.env(k, v);
                }
            }
        }
        if let Some(vars) = config.get("env").filter(|v| !v.is_null()) {
            for (k, v) in vars.as_object().context("Expected MCP environment.")? {
                ensure!(valid_env_name(k), "Invalid MCP environment variable name.");
                let val = v.as_str().context("Expected a string variable.")?;
                ensure!(
                    !val.contains('\0'),
                    "Invalid MCP environment variable value."
                );
                cmd.env(k, val);
            }
        }
        Ok(cmd)
    }

    fn spawn(config: &Value) -> Result<Self> {
        Self::start(Self::build_command(config)?)
    }

    fn start(mut cmd: Command) -> Result<Self> {
        #[cfg(unix)]
        cmd.process_group(0);
        let mut child = Worker(
            cmd.kill_on_drop(true)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .context(
                    "Cannot start MCP command. Check its installation and working directory.",
                )?,
        );
        Ok(Self {
            input: child.0.stdin.take().unwrap(),
            output: BufReader::new(child.0.stdout.take().unwrap()),
            _child: child,
        })
    }

    async fn send(&mut self, message: &Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(message)?;
        bytes.push(b'\n');
        self.input.write_all(&bytes).await?;
        self.input.flush().await?;
        Ok(())
    }

    async fn exchange(&mut self, message: &Value) -> Result<Value> {
        self.send(message).await?;
        if message.get("id").is_none() {
            return Ok(Value::Null);
        }
        let mut line = Vec::new();
        for _ in 0..256 {
            line.clear();
            let n = (&mut self.output)
                .take(MAX as u64 + 1)
                .read_until(b'\n', &mut line)
                .await?;
            ensure!(n != 0, "MCP process closed the connection.");
            ensure!(n <= MAX, "MCP message too large.");
            let event: Value = serde_json::from_slice(&line)
                .ok()
                .context("Expected a JSON line from the MCP server.")?;
            if let Some(method) = event["method"].as_str() {
                if let Some(id) = event.get("id") {
                    let mut reply = json!({"jsonrpc":"2.0","id":id});
                    if method == "ping" {
                        reply["result"] = json!({});
                    } else {
                        reply["error"] =
                            json!({"code":-32601,"message":"Unsupported client method"});
                    }
                    self.send(&reply).await?;
                }
                continue;
            }
            let mut event = event;
            if message.get("jsonrpc").is_none() && event.is_object() {
                // App-server uses JSON lines without a protocol-version field.
                event["jsonrpc"] = json!("2.0");
            }
            return response(event, &message["id"]);
        }
        bail!("Too many MCP notifications.")
    }
}

fn response(mut msg: Value, id: &Value) -> Result<Value> {
    ensure!(
        msg["jsonrpc"] == "2.0" && &msg["id"] == id && msg.get("method").is_none(),
        "Unexpected MCP response."
    );
    if let Some(err) = msg.get("error") {
        bail!(
            "MCP request failed (RPC {}). Check the server and tool arguments.",
            err["code"].as_i64().unwrap_or(-1)
        );
    }
    msg.get_mut("result")
        .map(Value::take)
        .context("Missing MCP result.")
}

struct Http {
    client: Client,
    url: Url,
    headers: HeaderMap,
}

fn add(headers: &mut HeaderMap, key: &str, value: &str) -> Result<()> {
    let name = HeaderName::from_bytes(key.as_bytes()).context("Invalid MCP header name.")?;
    ensure!(
        !matches!(
            name.as_str(),
            "host"
                | "connection"
                | "transfer-encoding"
                | "content-length"
                | "content-type"
                | "accept"
                | "mcp-session-id"
                | "mcp-protocol-version"
                | "upgrade"
                | "proxy-authorization"
        ),
        "Reserved MCP header."
    );
    let mut value = HeaderValue::from_str(value).context("Invalid MCP header.")?;
    value.set_sensitive(true);
    headers.insert(name, value);
    Ok(())
}

impl Http {
    fn new(config: &Value) -> Result<Self> {
        let url = endpoint(config["url"].as_str().context("Missing MCP URL.")?)?;
        ensure!(
            config.get("headersHelper").is_none(),
            "Dynamic MCP credentials require the native client."
        );
        let mut headers = HeaderMap::new();
        for key in ["headers", "http_headers", "env_http_headers"] {
            if let Some(data) = config.get(key) {
                for (k, v) in data.as_object().context("Expected MCP headers.")? {
                    let v = v.as_str().context("Expected a string header.")?;
                    if key == "env_http_headers" {
                        add(&mut headers, k, &variable(v)?)?;
                    } else {
                        add(&mut headers, k, v)?;
                    }
                }
            }
        }
        if let Some(key) = config.get("bearer_token_env_var").filter(|v| !v.is_null()) {
            let key = key
                .as_str()
                .context("Expected an environment variable name.")?;
            add(
                &mut headers,
                "authorization",
                &format!("Bearer {}", variable(key)?),
            )?;
        }
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(8))
            .read_timeout(Duration::from_secs(120))
            .timeout(Duration::from_secs(120))
            .build()?;
        Ok(Self {
            client,
            url,
            headers,
        })
    }

    async fn exchange(&mut self, message: &Value) -> Result<Value> {
        let reply = self
            .client
            .post(self.url.clone())
            .headers(self.headers.clone())
            .header("accept", "application/json, text/event-stream")
            .json(message)
            .send()
            .await
            .map_err(|e| e.without_url())
            .context("Cannot reach MCP server.")?;
        let status = reply.status();
        ensure!(
            !matches!(status.as_u16(), 401 | 403),
            "MCP authorization required. For Codex OAuth, try /mcp native codex:NAME. Otherwise configure a server token."
        );
        ensure!(
            status.is_success(),
            "MCP server returned HTTP {}.",
            status.as_u16()
        );
        if message.get("id").is_none() {
            return Ok(Value::Null);
        }
        if message["method"] == "initialize"
            && let Some(id) = reply.headers().get("mcp-session-id")
        {
            ensure!(!id.is_empty() && id.len() <= 1024, "Invalid MCP session.");
            let mut id = id.clone();
            id.set_sensitive(true);
            self.headers.insert("mcp-session-id", id);
        }
        let mime = reply
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        if mime.starts_with("text/event-stream") {
            return sse(reply, &message["id"]).await;
        }
        let value = read_json(reply)
            .await
            .ok()
            .context("Invalid or oversized MCP response.")?;
        response(value, &message["id"])
    }
}

// Success can arrive on a long-lived stream. Stop at the matching event.
async fn sse(mut reply: Response, id: &Value) -> Result<Value> {
    let mut total = 0;
    let mut line = Vec::new();
    let mut data = Vec::new();
    while let Some(chunk) = reply.chunk().await.map_err(|e| e.without_url())? {
        total += chunk.len();
        ensure!(total <= MAX, "MCP stream too large.");
        for part in chunk.split_inclusive(|&b| b == b'\n') {
            line.extend_from_slice(part);
            if !line.ends_with(b"\n") {
                continue;
            }
            let trimmed = line.trim_ascii();
            if let Some(payload) = trimmed.strip_prefix(b"data:") {
                data.extend_from_slice(payload);
                data.push(b'\n');
            } else if trimmed.is_empty() && !data.is_empty() {
                let msg: Value = serde_json::from_slice(&data)
                    .ok()
                    .context("Invalid MCP event.")?;
                data.clear();
                if msg.get("method").is_none() {
                    return response(msg, id);
                }
            }
            line.clear();
        }
    }
    bail!("MCP stream closed before the result.")
}

// Keep Codex-managed OAuth inside the user's CLI. No turn/start, model
// prompt or workspace is ever sent to the app-server.
struct Codex {
    pipe: Pipes,
    _dir: tempfile::TempDir,
    thread: String,
    name: String,
}

impl Codex {
    async fn open(name: &str, configured: Vec<String>) -> Result<Self> {
        let exe = Adapter::Codex
            .executable()
            .context("Install Codex CLI for /mcp native.")?;
        let dir = tempfile::Builder::new().prefix("totem-mcp-").tempdir()?;
        let mut cmd = Command::new(exe);
        base_environment(&mut cmd);
        cmd.current_dir(dir.path()).args(["app-server", "--stdio"]);
        if let Some(home) = env::var_os("CODEX_HOME") {
            cmd.env("CODEX_HOME", home);
        }
        restricted_features(&mut cmd);
        for other in configured {
            if other == name {
                continue;
            }
            ensure!(
                super::catalog::valid_name(&other) && !other.contains('.'),
                "Cannot isolate this Codex configuration. Use a direct connection."
            );
            cmd.arg("-c")
                .arg(format!("mcp_servers.{other}.enabled=false"));
        }
        let mut pipe = Pipes::start(cmd)?;
        pipe.exchange(&json!({
            "id":1,"method":"initialize","params":{
                "clientInfo":{"name":"totemcli","version":env!("CARGO_PKG_VERSION")},
                "capabilities":{"experimentalApi":true}
            }
        }))
        .await?;
        pipe.send(&json!({"method":"initialized","params":{}}))
            .await?;
        let result = pipe
            .exchange(&json!({
                "id":2,"method":"thread/start","params":{
                    "cwd":dir.path(),"ephemeral":true,"approvalPolicy":"never","sandbox":"read-only"
                }
            }))
            .await?;
        let thread = result["thread"]["id"]
            .as_str()
            .context("Missing Codex thread.")?
            .to_owned();
        Ok(Self {
            pipe,
            _dir: dir,
            thread,
            name: name.to_owned(),
        })
    }

    async fn request(&mut self, id: u64, method: &str, mut params: Value) -> Result<Value> {
        match method {
            "tools/list" => {
                let query = json!({
                    "id": id,
                    "method": "mcpServerStatus/list",
                    "params": {
                        "threadId": self.thread,
                        "serverName": self.name,
                        "detail": "toolsAndAuthOnly"
                    }
                });
                let result = self.pipe.exchange(&query).await?;
                let tools = result["data"]
                    .as_array()
                    .and_then(|items| items.iter().find(|item| item["name"] == self.name))
                    .and_then(|server| server["tools"].as_object())
                    .filter(|tools| !tools.is_empty())
                    .context(
                        "No available tools. Check the server and sign in with Codex first.",
                    )?;
                Ok(json!({"tools": tools.values().collect::<Vec<_>>()}))
            }
            "tools/call" => {
                let call = json!({
                    "id": id,
                    "method": "mcpServer/tool/call",
                    "params": {
                        "threadId": self.thread,
                        "server": self.name,
                        "tool": params["name"].take(),
                        "arguments": params["arguments"].take()
                    }
                });
                self.pipe.exchange(&call).await
            }
            _ => bail!("Unsupported Codex MCP operation."),
        }
    }
}

enum Channel {
    Codex(Codex),
    Pipes(Pipes),
    Http(Http),
}
pub struct Transport {
    channel: Channel,
    seq: u64,
}
impl Transport {
    pub async fn open(server: &Server, native: Option<Vec<String>>) -> Result<Self> {
        if let Some(names) = native {
            let name = server
                .id
                .strip_prefix("codex:")
                .context("Native connections require a Codex MCP server.")?;
            let client = Codex::open(name, names)
                .await
                .context("Codex MCP unavailable. Check your Codex CLI version and sign-in.")?;
            return Ok(Self {
                channel: Channel::Codex(client),
                seq: 2,
            });
        }
        let channel = match server.transport() {
            "stdio" => Channel::Pipes(Pipes::spawn(&server.config)?),
            "http" => Channel::Http(Http::new(&server.config)?),
            _ => bail!("Unsupported transport."),
        };
        let mut rpc = Self { channel, seq: 0 };
        let info = json!({
            "protocolVersion": VERSION,
            "clientInfo": {"name":"totemcli","version":env!("CARGO_PKG_VERSION")},
            "capabilities": {}
        });
        let init = rpc.request("initialize", info).await?;
        let version = init["protocolVersion"]
            .as_str()
            .context("Missing MCP protocol version.")?;
        ensure!(
            matches!(
                version,
                VERSION | "2025-06-18" | "2025-03-26" | "2024-11-05"
            ),
            "Unsupported MCP protocol version."
        );
        if let Channel::Http(http) = &mut rpc.channel {
            http.headers
                .insert("mcp-protocol-version", version.parse()?);
        }
        rpc.exchange(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await?;
        Ok(rpc)
    }

    async fn exchange(&mut self, msg: &Value) -> Result<Value> {
        match &mut self.channel {
            Channel::Pipes(p) => p.exchange(msg).await,
            Channel::Http(h) => h.exchange(msg).await,
            Channel::Codex(_) => bail!("Unexpected direct request."),
        }
    }

    pub async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.seq += 1;
        if let Channel::Codex(client) = &mut self.channel {
            return client.request(self.seq, method, params).await;
        }
        self.exchange(&json!({"jsonrpc":"2.0","id":self.seq,"method":method,"params":params}))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use tokio::net::TcpListener;

    #[test]
    fn pipes_command_validates_inputs_and_scrubs_env() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cmd = Pipes::build_command(&json!({
            "command": "echo",
            "args": ["hello"],
            "cwd": dir.path(),
            "env": {"MCP_MODE": "strict"}
        }))?;
        let std_cmd = cmd.as_std();
        assert_eq!(std_cmd.get_program(), OsStr::new("echo"));
        assert_eq!(std_cmd.get_current_dir(), Some(dir.path()));
        let envs: Vec<(&OsStr, Option<&OsStr>)> = std_cmd.get_envs().collect();
        assert!(envs.contains(&(OsStr::new("MCP_MODE"), Some(OsStr::new("strict")))));
        assert!(!envs.iter().any(|(k, _)| *k == OsStr::new("OPENAI_API_KEY")));

        for bad in [
            json!({"command": ""}),
            json!({"command": "echo\nbad"}),
            json!({"command": "echo", "cwd": "relative/dir"}),
            json!({"command": "echo", "cwd": 123}),
            json!({"command": "echo", "env": {"": "1"}}),
            json!({"command": "echo", "env": {"BAD=KEY": "1"}}),
            json!({"command": "echo", "env": {"BAD\nKEY": "1"}}),
            json!({"command": "echo", "env_vars": ["BAD=KEY"]}),
        ] {
            assert!(Pipes::build_command(&bad).is_err(), "{bad}");
        }
        Ok(())
    }

    #[test]
    fn http_rejects_headers_helper_reserved_headers_and_marks_sensitive() -> Result<()> {
        for bad in [
            json!({"url": "http://example.com/mcp"}),
            json!({"url": "https://example.com/mcp", "headersHelper": "/bin/echo"}),
            json!({"url": "https://example.com/mcp", "headers": {"Host": "evil.example"}}),
            json!({"url": "https://example.com/mcp", "headers": {"MCP-Session-Id": "forged"}}),
            json!({"url": "https://example.com/mcp", "http_headers": {"Proxy-Authorization": "x"}}),
            json!({"url": "https://example.com/mcp", "bearer_token_env_var": 42}),
        ] {
            assert!(Http::new(&bad).is_err(), "{bad}");
        }

        let http = Http::new(&json!({
            "url": "http://127.0.0.1:9999/mcp",
            "headers": {"Authorization": "Bearer secret-token", "X-Custom": "val"}
        }))?;
        assert!(http.headers["authorization"].is_sensitive());
        assert!(http.headers["x-custom"].is_sensitive());
        Ok(())
    }

    async fn serve_once(
        listener: &TcpListener,
        status_line: &str,
        extra_headers: &str,
        body: &str,
    ) -> String {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut req = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = stream.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            req.extend_from_slice(&buf[..n]);
            if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = std::str::from_utf8(&req[..pos]).unwrap();
                let content_len = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                if req.len() >= pos + 4 + content_len {
                    break;
                }
            }
        }
        let response = format!(
            "HTTP/1.1 {status_line}\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).await.unwrap();
        stream.shutdown().await.unwrap();
        String::from_utf8_lossy(&req).into_owned()
    }

    #[tokio::test]
    async fn http_exchange_tracks_session_refuses_redirects_and_masks_auth_errors() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let mut http = Http::new(&json!({
            "url": format!("http://{addr}/mcp"),
            "headers": {"Authorization": "Bearer secret-123"}
        }))?;

        let server = tokio::spawn(async move {
            let r1 = serve_once(
                &listener,
                "200 OK",
                "Content-Type: application/json\r\nMcp-Session-Id: sess-abc\r\n",
                r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25"}}"#,
            )
            .await;
            let r2 = serve_once(
                &listener,
                "200 OK",
                "Content-Type: application/json\r\n",
                r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}"#,
            )
            .await;
            let _r3 = serve_once(
                &listener,
                "302 Found",
                "Location: http://127.0.0.1:1/steal\r\n",
                "",
            )
            .await;
            let _r4 = serve_once(
                &listener,
                "401 Unauthorized",
                "Content-Type: text/plain\r\n",
                "sensitive-backend-secret",
            )
            .await;
            (r1, r2)
        });

        let init = http
            .exchange(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}))
            .await?;
        assert_eq!(init["protocolVersion"], "2025-11-25");
        assert!(http.headers["mcp-session-id"].is_sensitive());

        let tools = http
            .exchange(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}))
            .await?;
        assert_eq!(tools["tools"], json!([]));

        let redirect_err = http
            .exchange(&json!({"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}}))
            .await
            .unwrap_err();
        assert!(redirect_err.to_string().contains("HTTP 302"));

        let auth_err = http
            .exchange(&json!({"jsonrpc":"2.0","id":4,"method":"tools/list","params":{}}))
            .await
            .unwrap_err();
        assert!(auth_err.to_string().contains("authorization required"));
        assert!(!auth_err.to_string().contains("sensitive-backend-secret"));

        let (_, req2) = server.await?;
        assert!(
            req2.to_ascii_lowercase()
                .contains("mcp-session-id: sess-abc")
        );
        Ok(())
    }
}
