//! Local JSON-RPC over stdio. Each child is bound to one app and has no
//! access to worker settings, the conversation, the clipboard or workspace.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use std::io::{self, BufRead, Read, Write};

struct Server {
    target: String,
    actions: bool,
    images: bool,
    desktop: Desktop,
    initialized: bool,
}

impl Server {
    fn new(args: &[String]) -> Result<Self> {
        let [flag, name, flags @ ..] = args else {
            bail!("Specify --app NAME or --app PID.")
        };
        ensure!(
            flag == "--app"
                && !name.trim().is_empty()
                && !name.starts_with('-')
                && flags
                    .iter()
                    .all(|f| matches!(f.as_str(), "--allow-actions" | "--allow-images")),
            "Use mcp --app APP [--allow-actions] [--allow-images]."
        );
        Ok(Self {
            target: name.clone(),
            actions: flags.iter().any(|f| f == "--allow-actions"),
            images: flags.iter().any(|f| f == "--allow-images"),
            desktop: Desktop::default(),
            initialized: false,
        })
    }
    fn tools(&self) -> Vec<Value> {
        let mut tools = vec![];
        let mut tool = |name: &str, description: &str, write: bool, extra: Value| {
            let mut properties = json!({"app":{"type":"string","const": self.target}});
            let mut required = vec![];
            if write {
                properties["snapshot"] = json!({"type":"integer","minimum":1});
                properties["element_index"] = json!({"type":"integer","minimum":1});
                required.extend(["snapshot", "element_index"]);
            }
            for (key, value) in extra.as_object().unwrap() {
                properties[key] = value.clone();
                required.push(key);
            }
            tools.push(json!({"name":name,"description":description,
                "annotations":{"readOnlyHint":!write},
                "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}}));
        };
        tool(
            "list_apps",
            "Show the single application authorized for this connection.",
            false,
            json!({}),
        );
        tool(
            "get_app_state",
            "Inspect the current window. Use only the listed actions and indices. Read again after each action.",
            false,
            json!({}),
        );
        if self.images {
            tool(
                "screenshot",
                "Capture the selected app window as PNG.",
                false,
                json!({}),
            );
        }
        if self.actions {
            let text = json!({"text":{"type":"string","maxLength":4096}});
            tool(
                "click",
                "Press a control with the click action.",
                true,
                json!({}),
            );
            tool("set_value", "Replace editable text.", true, text.clone());
            tool(
                "type_text",
                "Insert text at the current selection.",
                true,
                text,
            );
            tool(
                "perform_secondary_action",
                "Use a listed secondary action.",
                true,
                json!({"action":{"enum":["menu","confirm","increment","decrement"]}}),
            );
            tool(
                "scroll",
                "Scroll one page in a supported direction.",
                true,
                json!({"direction":{"enum":["up","down","left","right"]}}),
            );
        }
        tools
    }

    fn call(&mut self, params: &Value) -> Result<Value> {
        let name = params["name"].as_str().context("Missing tool name.")?;
        let tool = self
            .tools()
            .into_iter()
            .find(|v| v["name"] == name)
            .context("Tool unavailable or disabled for this session.")?;
        let empty = json!({});
        let args = params
            .get("arguments")
            .filter(|v| !v.is_null())
            .unwrap_or(&empty);
        let properties = &tool["inputSchema"]["properties"];
        let args_map = args.as_object().context("Expected an argument object.")?;
        for (k, v) in args_map {
            let schema = properties.get(k).context("Unexpected argument.")?;
            if let Some(expected) = schema.get("const") {
                ensure!(v == expected, "App is outside this session.");
            }
            if let Some(choices) = schema["enum"].as_array() {
                ensure!(choices.contains(v), "Unsupported action.");
            }
            if schema["type"] == "string" {
                let s = v.as_str().context("Expected a string.")?;
                if let Some(max) = schema["maxLength"].as_u64() {
                    ensure!(s.len() as u64 <= max, "Text exceeds maximum length.");
                }
            }
            if schema["type"] == "integer" {
                let n = v.as_u64().context("Expected a positive integer.")?;
                if let Some(min) = schema["minimum"].as_u64() {
                    ensure!(n >= min, "Integer below minimum.");
                }
            }
        }
        for key in tool["inputSchema"]["required"].as_array().unwrap() {
            ensure!(
                args_map.contains_key(key.as_str().unwrap()),
                "Missing required tool argument."
            );
        }
        ensure!(
            args.get("app").is_none_or(|app| app == &self.target),
            "App is outside this session."
        );
        if self.desktop.app.is_none() {
            self.desktop.app = Some(resolve(&self.target)?);
        }
        let result = match name {
            "list_apps" => json!({"apps":[self.desktop.app()?]}),
            "get_app_state" => {
                self.desktop.refresh()?;
                json!({"snapshot":self.desktop.generation,"view":self.desktop.view()?})
            }
            "screenshot" => {
                let image = platform::shot(self.desktop.app()?)?;
                return Ok(
                    json!({"content":[{"type":"image","mimeType":"image/png","data":STANDARD.encode(image)}]}),
                );
            }
            _ => {
                ensure!(
                    self.actions
                        && self.desktop.generation > 0
                        && args["snapshot"].as_u64() == Some(self.desktop.generation),
                    "Stale snapshot. Request get_app_state first."
                );
                let verb = match name {
                    "click" => "click",
                    "set_value" => "set",
                    "type_text" => "type",
                    "perform_secondary_action" => {
                        args["action"].as_str().context("Missing action.")?
                    }
                    "scroll" => args["direction"].as_str().context("Missing direction.")?,
                    _ => bail!("Unknown action."),
                };
                let action = Action {
                    action: verb.into(),
                    element_index: serde_json::from_value(args["element_index"].clone())?,
                    text: args["text"].as_str().unwrap_or_default().into(),
                };
                self.desktop.execute(&action)?;
                json!({"sent":true,"refresh_required":true})
            }
        };
        Ok(json!({"content":[{"type":"text","text":result.to_string()}]}))
    }

    fn handle(&mut self, request: Value) -> Option<Value> {
        let id = request.get("id")?;
        let error = |code: i32, message: &str| json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}});
        let valid_id = id.is_i64() || id.is_u64() || id.as_str().is_some_and(|s| s.len() <= 512);
        let Some(method) = request["method"].as_str() else {
            return Some(error(-32600, "Invalid request"));
        };
        if request["jsonrpc"] != "2.0" || !valid_id {
            return Some(error(-32600, "Invalid request"));
        }
        let params = &request["params"];
        let result = match method {
            "initialize" if !self.initialized => {
                self.initialized = true;
                let version = params["protocolVersion"]
                    .as_str()
                    .filter(|v| matches!(*v, "2024-11-05" | "2025-03-26" | "2025-06-18"))
                    .unwrap_or("2025-11-25");
                json!({"protocolVersion":version,"capabilities":{"tools":{}},
                    "serverInfo":{"name":"totemcli","version":env!("CARGO_PKG_VERSION")}})
            }
            "ping" => json!({}),
            _ if !self.initialized => return Some(error(-32002, "Initialize first")),
            "tools/list" => json!({"tools":self.tools()}),
            "tools/call" => self.call(params).unwrap_or_else(
                |e| json!({"isError":true,"content":[{"type":"text","text":e.to_string()}]}),
            ),
            _ => return Some(error(-32601, "Method not found")),
        };
        Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }
}

pub(super) fn serve(args: &[String]) -> Result<()> {
    let mut server = Server::new(args)?;
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        let size = input.by_ref().take(65537).read_until(b'\n', &mut line)?;
        if size == 0 {
            break;
        }
        ensure!(size <= 65536, "Desktop request exceeds 64 KiB.");
        let response = match serde_json::from_slice(&line) {
            Ok(request) => server.handle(request),
            Err(_) => Some(
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}),
            ),
        };
        if let Some(response) = response {
            writeln!(output, "{response}")?;
            output.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn server_new_validates_flags_and_app_scope() {
        assert!(Server::new(&args(&[])).is_err());
        assert!(Server::new(&args(&["--app", ""])).is_err());
        assert!(Server::new(&args(&["--app", "-bad"])).is_err());
        assert!(Server::new(&args(&["--app", "Demo", "--unknown"])).is_err());

        let readonly = Server::new(&args(&["--app", "Demo"])).unwrap();
        assert!(!readonly.actions);
        assert!(!readonly.images);
        let names: Vec<_> = readonly
            .tools()
            .into_iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(names, vec!["list_apps", "get_app_state"]);

        let full = Server::new(&args(&[
            "--app",
            "Demo",
            "--allow-actions",
            "--allow-images",
        ]))
        .unwrap();
        assert!(full.actions);
        assert!(full.images);
        assert!(full.tools().iter().any(|t| t["name"] == "screenshot"));
        assert!(full.tools().iter().any(|t| t["name"] == "click"));
    }

    #[test]
    fn handle_enforces_lifecycle_and_strict_jsonrpc_ids() {
        let mut server = Server::new(&args(&["--app", "Demo"])).unwrap();

        // Notifications return None.
        assert_eq!(
            server.handle(json!({"jsonrpc":"2.0","method":"notifications/initialized"})),
            None
        );

        // Pre-initialization tools/list is refused, ping works.
        let early = server
            .handle(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
            .unwrap();
        assert_eq!(early["error"]["code"], -32002);
        let ping = server
            .handle(json!({"jsonrpc":"2.0","id":2,"method":"ping"}))
            .unwrap();
        assert_eq!(ping["result"], json!({}));

        // Float IDs, oversized string IDs, and missing method return -32600.
        for bad in [
            json!({"jsonrpc":"2.0","id":1.5,"method":"ping"}),
            json!({"jsonrpc":"2.0","id":"x".repeat(513),"method":"ping"}),
            json!({"jsonrpc":"2.0","id":3,"method":42}),
        ] {
            let reply = server.handle(bad).unwrap();
            assert_eq!(reply["error"]["code"], -32600);
        }

        // Initialize negotiates supported protocol version and rejects duplicate init.
        let init = server
            .handle(json!({
                "jsonrpc":"2.0","id":4,"method":"initialize",
                "params":{"protocolVersion":"2025-06-18"}
            }))
            .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
        let reinit = server
            .handle(json!({"jsonrpc":"2.0","id":5,"method":"initialize","params":{}}))
            .unwrap();
        assert_eq!(reinit["error"]["code"], -32601);
    }

    #[test]
    fn call_enforces_schema_bounds_and_stale_snapshots() {
        let mut server = Server::new(&args(&["--app", "Demo", "--allow-actions"])).unwrap();
        server.desktop.app = Some(App {
            name: "Demo".into(),
            pid: 42,
            window: 1,
        });

        // Null arguments work for zero-arg tools.
        let apps = server
            .call(&json!({"name":"list_apps","arguments":null}))
            .unwrap();
        assert!(
            apps["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Demo")
        );

        // Invalid app scope, unknown args, and disabled screenshot fail cleanly.
        assert!(
            server
                .call(&json!({"name":"list_apps","arguments":{"app":"Other"}}))
                .is_err()
        );
        assert!(
            server
                .call(&json!({"name":"list_apps","arguments":{"extra":1}}))
                .is_err()
        );
        assert!(server.call(&json!({"name":"screenshot"})).is_err());

        // Integer minimum, maxLength, enum, and stale-snapshot checks.
        for bad in [
            json!({"name":"click","arguments":{"snapshot":0,"element_index":1}}),
            json!({"name":"click","arguments":{"snapshot":1,"element_index":0}}),
            json!({"name":"click","arguments":{"snapshot":"1","element_index":1}}),
            json!({"name":"set_value","arguments":{"snapshot":1,"element_index":1,"text":"a".repeat(4097)}}),
            json!({"name":"scroll","arguments":{"snapshot":1,"element_index":1,"direction":"diagonal"}}),
            json!({"name":"click","arguments":{"snapshot":1,"element_index":1}}),
        ] {
            assert!(server.call(&bad).is_err(), "{bad}");
        }
    }
}
