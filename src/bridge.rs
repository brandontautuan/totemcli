//! Headless integrations. The operator chooses the complete file scope once
//! on the command line. Stdio peers never supply paths, commands or providers.
mod acp;
mod batch;
mod mcp;
pub use batch::Operation;

use crate::{Session, Source};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::{self, BufRead, Read, Write},
};
use tokio::sync::mpsc;

#[derive(Clone, Copy, PartialEq)]
pub enum Protocol {
    Mcp,
    Acp,
}

// Clients can discover supported interfaces without parsing human help,
// invoking another process, reading credentials or requesting a model list.
pub fn capabilities() -> Value {
    use crate::native::Adapter;
    let workers: Vec<_> = Adapter::ALL
        .into_iter()
        .map(|adapter| {
            json!({"id":adapter.id(), "program":adapter.program(),
               "onPath":adapter.executable().is_some(),
               "images":matches!(adapter, Adapter::Codex | Adapter::Claude)})
        })
        .collect();
    json!({
        "schemaVersion":1, "name":"totemcli", "version":env!("CARGO_PKG_VERSION"),
        "os":std::env::consts::OS, "arch":std::env::consts::ARCH,
        "workers":workers,
        "httpFormats":["chat-completions","responses","messages"],
        "json":{"version":1, "operations":["ask","check","preview","edit","solve"],
            "previewFormats":["edits","git-diff"],"writes":false},
        "stdio":{
            "mcp":{"versions":mcp::VERSIONS,"tools":["totem_context","totem_preview","totem_check"]},
            "acp":{"version":1,"promptTypes":["text","resource_link"]},
            "maxInputBytes":MAX_FRAME, "writes":false
        },
        "edits":{"maxFiles":8,"maxFileBytes":crate::workspace::MAX_FILE,"maxEdits":crate::workspace::MAX_EDITS,
            "previewOnly":crate::workspace::preview_only()},
        "verifier":{
            "nativeMacOS":cfg!(target_os = "macos"),"localDocker":cfg!(unix),
            "nodeMinimumMajor":24
        }
    })
}

struct Scope<'a> {
    session: &'a Session,
    files: Vec<Source>,
    tests: Vec<Source>,
}

impl<'a> Scope<'a> {
    fn new(session: &'a Session) -> Result<Self> {
        let (files, tests) = if session.state.inputs.is_empty() {
            (session.selected()?, Vec::new())
        } else {
            session.sources()?
        };
        let scope = Self {
            session,
            files,
            tests,
        };
        scope.validate()?;
        Ok(scope)
    }

    fn validate(&self) -> Result<()> {
        Source::validate_inputs(&self.session.root, self.files.iter().chain(&self.tests)).map_err(
            |_| anyhow::anyhow!("Selection changed. Review the files and restart TotemCLI."),
        )
    }

    fn context(&self) -> Value {
        json!({
            "files":crate::solve::numbered(&self.files),
            "checks":&self.tests[..self.session.state.inputs.len()],
        })
    }

    async fn check(&self, files: &[Source]) -> Result<crate::verify::Check> {
        ensure!(!self.tests.is_empty(), "Select --test at startup.");
        self.validate()?;
        let outcome = crate::verify::suite(
            files,
            &self.tests,
            self.session.state.inputs.len(),
            self.session.state.pytest,
        )
        .await
        .map_err(|_| anyhow::anyhow!("Check setup failed. Inspect locally with --check."))?;
        self.validate()?;
        Ok(outcome)
    }
}

fn emit(message: Value) -> Result<()> {
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{message}")?;
    stdout.flush()?;
    Ok(())
}

fn result(id: &Value, data: Value) -> Result<()> {
    emit(json!({"jsonrpc":"2.0","id":id,"result":data}))
}

fn error(id: &Value, code: i32, message: &str) -> Result<()> {
    emit(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}))
}

fn valid_id(id: &Value) -> bool {
    id.is_i64() || id.is_u64() || id.as_str().is_some_and(|s| s.len() <= 512)
}

const MAX_FRAME: usize = 2 * 1024 * 1024;
struct Input {
    frames: mpsc::Receiver<Vec<u8>>,
    queue: VecDeque<Value>,
}

impl Input {
    fn new() -> Self {
        let (tx, frames) = mpsc::channel(4);
        // A separate bounded reader can receive cancellation while a model
        // request is in flight. No blocking stdin task holds up runtime exit.
        std::thread::spawn(move || {
            let mut stdin = io::stdin().lock();
            loop {
                let mut line = Vec::new();
                let Ok(size) = stdin
                    .by_ref()
                    .take(MAX_FRAME as u64 + 1)
                    .read_until(b'\n', &mut line)
                else {
                    break;
                };
                if size == 0 || tx.blocking_send(line).is_err() || size > MAX_FRAME {
                    break;
                }
            }
        });
        Self {
            frames,
            queue: VecDeque::new(),
        }
    }

    async fn read(&mut self) -> Result<Option<Value>> {
        while let Some(line) = self.frames.recv().await {
            if line.len() > MAX_FRAME {
                error(&Value::Null, -32600, "Request exceeds 2 MiB")?;
                return Ok(None);
            }
            let Ok(req) = serde_json::from_slice::<Value>(&line) else {
                error(&Value::Null, -32700, "Parse error")?;
                continue;
            };
            if req["jsonrpc"] != "2.0"
                || !req["method"].is_string()
                || req.get("id").is_some_and(|id| !valid_id(id))
            {
                error(&Value::Null, -32600, "Invalid request")?;
                continue;
            }
            return Ok(Some(req));
        }
        Ok(None)
    }

    async fn next(&mut self) -> Result<Option<Value>> {
        if let Some(queued) = self.queue.pop_front() {
            return Ok(Some(queued));
        }
        self.read().await
    }

    fn cancel_queued_prompts(&mut self, sid: &str) -> Result<()> {
        let mut rest = VecDeque::new();
        while let Some(req) = self.queue.pop_front() {
            if req["method"] == "session/prompt" && req["params"]["sessionId"] == sid {
                result(&req["id"], json!({"stopReason":"cancelled"}))?;
            } else {
                rest.push_back(req);
            }
        }
        self.queue = rest;
        Ok(())
    }

    // No concurrent mutation of the selection or history. Handle pings and
    // cancellation immediately, then resume ordinary requests in FIFO order.
    async fn wait<T>(
        &mut self,
        id: &Value,
        session: Option<&str>,
        work: impl Future<Output = T>,
    ) -> Result<Option<T>> {
        tokio::pin!(work);
        loop {
            tokio::select! {
                answer = &mut work => return Ok(Some(answer)),
                request = self.read() => {
                    let Some(request) = request? else { return Ok(Some(work.await)) };
                    let params = &request["params"];
                    let notification = request.get("id").is_none();
                    let close = !notification && request["method"] == "session/close";
                    if session.is_some()
                        && (close || notification && request["method"] == "session/cancel")
                        && let Some(sid) = params["sessionId"].as_str()
                    {
                        self.cancel_queued_prompts(sid)?;
                        if session == Some(sid) {
                            // Drop the work and finish the prompt before freeing its history.
                            if close {
                                self.queue.push_front(request);
                            }
                            return Ok(None)
                        }
                    }
                    if notification {
                        if session.is_none() && request["method"] == "notifications/cancelled" {
                            let target = &params["requestId"];
                            if target == id {
                                return Ok(None)
                            }
                            self.queue.retain(|req| &req["id"] != target);
                        }
                    } else if request["method"] == "ping" {
                        result(&request["id"], json!({}))?;
                    } else if session.is_some() && request["method"] == "session/prompt"
                        && (params["sessionId"].as_str() == session || self.queue.iter().any(|r|
                            r["method"] == "session/prompt" && r["params"]["sessionId"] == params["sessionId"]))
                    {
                        error(&request["id"], -32000, "A prompt is already pending for this session.")?;
                    } else if self.queue.len() < 8 {
                        self.queue.push_back(request);
                    } else {
                        error(&request["id"], -32000, "Too many pending requests")?;
                    }
                }
            }
        }
    }
}

pub async fn serve(session: &Session, protocol: Protocol) -> Result<()> {
    ensure!(
        !io::IsTerminal::is_terminal(&io::stdout()),
        "Use a stdio client or pipe for protocol output."
    );
    let scope = Scope::new(session)?;
    let mut input = Input::new();
    let mut initialized = false;
    let mut ready = false;
    let mut structured = false;
    let mut chats = acp::Chats::default();
    while let Some(request) = input.next().await? {
        let method = request["method"].as_str().context("Missing method")?;
        let params = &request["params"];
        let Some(id) = request.get("id") else {
            if protocol == Protocol::Mcp && initialized && method == "notifications/initialized" {
                ready = true;
            }
            continue;
        };
        if method == "initialize" && !initialized {
            let info = json!({"name":"totemcli","version":env!("CARGO_PKG_VERSION")});
            let capabilities = match protocol {
                Protocol::Mcp => mcp::initialize(params, info),
                Protocol::Acp => acp::initialize(info),
            };
            structured = matches!(
                capabilities["protocolVersion"].as_str(),
                Some("2025-06-18" | "2025-11-25")
            );
            result(id, capabilities)?;
            initialized = true;
            ready = protocol == Protocol::Acp;
        } else if method == "ping" {
            result(id, json!({}))?;
        } else if !ready {
            error(id, -32002, "Complete initialization first")?;
        } else if protocol == Protocol::Mcp {
            mcp::handle(&mut input, &scope, id, method, params, structured).await?;
        } else {
            chats.handle(&mut input, &scope, id, method, params).await?;
        }
    }
    Ok(())
}
