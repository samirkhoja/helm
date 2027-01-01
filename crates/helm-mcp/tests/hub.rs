//! The hub, bridge and MCP protocol together, over real local sockets.

use std::io::{BufRead, BufReader, Write};
use std::sync::{Arc, Barrier, Mutex};

use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{GenericFilePath, GenericNamespaced, Stream};
use serde_json::{Value, json};

use helm_core::cto::Job;
use helm_core::swarm::{Swarm, SwarmAgent, SwarmKind, SwarmRole, ToolReply};
use helm_core::{ProjectId, ThreadId};
use helm_mcp::{Backend, Caller, HANDSHAKE, Hub, IssueSeat, Member};

/// A backend holding one swarm, the way the app's coordinator does.
struct SwarmBackend {
    swarm: Mutex<Swarm>,
    connections: Mutex<Vec<String>>,
}

fn handle(caller: &Caller) -> &str {
    caller
        .member
        .as_ref()
        .map_or("solo", |member| &member.handle)
}

impl Backend for SwarmBackend {
    fn call(&self, caller: &Caller, tool: &str, arguments: Value) -> ToolReply {
        if helm_core::arch::TOOL_NAMES.contains(&tool) {
            return ToolReply::ok(format!("{tool} by {}", caller.agent));
        }
        let mut swarm = self.swarm.lock().unwrap();
        swarm.call_tool(handle(caller), tool, &arguments, 0).0
    }

    fn connected(&self, caller: &Caller) {
        self.connections
            .lock()
            .unwrap()
            .push(format!("+{}", handle(caller)));
    }

    fn disconnected(&self, caller: &Caller) {
        self.connections
            .lock()
            .unwrap()
            .push(format!("-{}", handle(caller)));
    }
}

fn setup(handles: &[String]) -> (Hub, Arc<SwarmBackend>, Vec<(Caller, String)>) {
    let mut swarm = Swarm::new(ProjectId::new(), SwarmKind::Mesh, "Test", "Build it", 0);
    for handle in handles {
        swarm
            .add_agent(SwarmAgent {
                handle: handle.clone(),
                role: SwarmRole::Peer,
                thread: ThreadId::new(),
                harness: "fake".into(),
                model: None,
                reasoning: None,
                summary: None,
                worktree: None,
                branch: None,
                phase: Default::default(),
                brief: None,
            })
            .unwrap();
    }
    let callers: Vec<Caller> = swarm
        .agents
        .iter()
        .map(|agent| Caller {
            thread: agent.thread,
            agent: "Fake agent".into(),
            arch: None,
            member: Some(Member {
                swarm: swarm.id,
                handle: agent.handle.clone(),
                role: agent.role,
            }),
            issue: None,
            cto: None,
        })
        .collect();
    let backend = Arc::new(SwarmBackend {
        swarm: Mutex::new(swarm),
        connections: Mutex::new(Vec::new()),
    });
    let hub = Hub::start(backend.clone()).unwrap();
    let tokens = callers
        .into_iter()
        .map(|caller| {
            let token = hub.register(caller.clone()).unwrap();
            (caller, token)
        })
        .collect();
    (hub, backend, tokens)
}

/// One socket used for reading and writing.
#[derive(Clone)]
struct Shared(Arc<Stream>);

impl std::io::Read for Shared {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        std::io::Read::read(&mut &*self.0, buf)
    }
}

impl Write for Shared {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        (&*self.0).write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        (&*self.0).flush()
    }
}

/// A minimal MCP client speaking the hub's protocol directly.
struct Client {
    reader: BufReader<Shared>,
    writer: Shared,
    next_id: u64,
}

fn connect(socket: &str) -> Stream {
    let name = if cfg!(unix) {
        socket.to_fs_name::<GenericFilePath>().unwrap()
    } else {
        socket.to_ns_name::<GenericNamespaced>().unwrap()
    };
    Stream::connect(name).unwrap()
}

impl Client {
    fn open(socket: &str, token: &str) -> Result<Self, String> {
        let stream = Shared(Arc::new(connect(socket)));
        let mut writer = stream.clone();
        writeln!(writer, "{HANDSHAKE} {token}").unwrap();
        let mut reader = BufReader::new(stream);
        let mut answer = String::new();
        reader.read_line(&mut answer).unwrap();
        if answer.trim_end() != format!("{HANDSHAKE} ok") {
            return Err(answer);
        }
        Ok(Self {
            reader,
            writer,
            next_id: 1,
        })
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        writeln!(self.writer, "{message}").unwrap();
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], id);
        reply
    }

    fn call(&mut self, tool: &str, arguments: Value) -> (bool, String) {
        let reply = self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        );
        let result = &reply["result"];
        (
            !result["isError"].as_bool().unwrap(),
            result["content"][0]["text"].as_str().unwrap().to_string(),
        )
    }
}

#[test]
fn speaks_mcp_with_the_caller_from_its_token() {
    let handles = vec!["ada".to_string(), "bo".to_string()];
    let (hub, backend, tokens) = setup(&handles);
    let mut ada = Client::open(hub.socket(), &tokens[0].1).unwrap();

    let init = ada.request(
        "initialize",
        json!({ "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "test", "version": "1" } }),
    );
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(init["result"]["serverInfo"]["name"], "helm");
    writeln!(
        ada.writer,
        "{}",
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
    )
    .unwrap();

    let tools = ada.request("tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"task_claim") && names.contains(&"message_send"));
    assert!(tools["result"]["tools"][0]["inputSchema"]["type"] == "object");

    let (ok, text) = ada.call("task_create", json!({ "title": "Lexer" }));
    assert!(ok, "{text}");
    // Identity comes from the token: a handle in the arguments changes nothing.
    let (ok, _) = ada.call(
        "summary_set",
        json!({ "summary": "On the lexer", "handle": "bo" }),
    );
    assert!(ok);
    let (ok, text) = ada.call("no_such_tool", json!({}));
    assert!(!ok);
    assert!(text.contains("no tool called"));
    let unknown = ada.request("sampling/createMessage", json!({}));
    assert_eq!(unknown["error"]["code"], -32601);
    assert_eq!(ada.request("ping", json!({}))["result"], json!({}));

    drop(ada);
    let swarm = backend.swarm.lock().unwrap();
    assert_eq!(
        swarm.agent("ada").unwrap().summary.as_deref(),
        Some("On the lexer")
    );
    assert_eq!(swarm.agent("bo").unwrap().summary, None);
    assert_eq!(swarm.board.tasks[0].created_by, "ada");
    drop(swarm);
    // The connection is reported closed once the hub notices.
    for _ in 0..100 {
        if backend.connections.lock().unwrap().len() == 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(*backend.connections.lock().unwrap(), vec!["+ada", "-ada"]);
    hub.shutdown();
}

#[test]
fn tools_follow_from_who_is_calling() {
    let (hub, _backend, tokens) = setup(&["ada".to_string()]);
    let peer = tokens[0].0.clone();
    let solo = Caller {
        thread: ThreadId::new(),
        agent: "Fake agent".into(),
        arch: Some("/repo".into()),
        member: None,
        issue: None,
        cto: None,
    };
    let look = |caller: Caller| {
        let token = hub.register(caller).unwrap();
        let mut client = Client::open(hub.socket(), &token).unwrap();
        let init = client.request("initialize", json!({}));
        let told = init["result"]["instructions"].as_str().unwrap().to_string();
        let tools = client.request("tools/list", json!({}))["result"]["tools"].clone();
        let names: Vec<String> = tools
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_string())
            .collect();
        (client, told, names, tools)
    };

    // On its own in a tracked repository: only the architecture tools.
    let (mut client, told, names, tools) = look(solo.clone());
    assert_eq!(names, helm_core::arch::TOOL_NAMES);
    assert!(told.contains("arch_update") && !told.contains("swarm"));
    assert_eq!(tools[0]["annotations"]["readOnlyHint"], true);
    assert_eq!(tools[1]["annotations"], Value::Null);
    let (ok, text) = client.call("arch_read", json!({}));
    assert!(ok && text == "arch_read by Fake agent");
    let (ok, text) = client.call("task_list", json!({}));
    assert!(!ok && text.contains("no tool called task_list"));

    // In a swarm where nothing is tracked: none of them.
    let (mut client, told, names, _) = look(peer.clone());
    assert!(names.iter().all(|name| !name.starts_with("arch_")));
    assert!(!told.contains("arch_"));
    assert!(!client.call("arch_read", json!({})).0);

    // On an issue from a board: its tools, and nothing of a swarm's.
    let (_client, told, names, tools) = look(Caller {
        arch: None,
        issue: Some(IssueSeat {
            project: ProjectId::new(),
            number: 3,
        }),
        ..solo.clone()
    });
    assert_eq!(names, helm_core::board::TOOL_NAMES);
    assert!(told.contains("issue_complete") && !told.contains("swarm"));
    assert_eq!(tools[0]["annotations"]["readOnlyHint"], true);

    // A run of the CTO's: its own tools only, whatever else it's given.
    for (job, last) in [(Job::Learn, "cto_done"), (Job::Decide, "cto_answer")] {
        let (mut client, told, names, tools) = look(Caller {
            cto: Some(job),
            ..solo.clone()
        });
        assert_eq!(names.first().unwrap(), "cto_lookup");
        assert_eq!(names.last().unwrap(), last);
        assert!(names.iter().all(|name| name.starts_with("cto_")));
        assert!(told.contains("cto_lookup") && !told.contains("arch_"));
        assert_eq!(tools[0]["annotations"]["readOnlyHint"], true);
        assert!(!client.call("arch_read", json!({})).0);
    }
    let (mut client, ..) = look(Caller {
        cto: Some(Job::Decide),
        ..solo.clone()
    });
    // One that decides can't add to what it decides from.
    assert!(!client.call("cto_record", json!({})).0);

    // Both, when both hold.
    let (_client, told, names, _) = look(Caller {
        arch: solo.arch.clone(),
        ..peer
    });
    assert!(names.contains(&"task_list".into()) && names.contains(&"arch_decide".into()));
    assert!(told.contains("task board") && told.contains("arch_decide"));
    hub.shutdown();
}

#[test]
fn refuses_unknown_and_revoked_tokens() {
    let (hub, _backend, tokens) = setup(&["ada".to_string()]);
    assert!(Client::open(hub.socket(), "not-a-token").is_err());
    hub.revoke(tokens[0].0.thread);
    assert!(Client::open(hub.socket(), &tokens[0].1).is_err());
    // Re-registering issues a new token and retires the old one.
    let fresh = hub.register(tokens[0].0.clone()).unwrap();
    assert!(Client::open(hub.socket(), &fresh).is_ok());
    hub.shutdown();
}

#[test]
fn racing_claims_over_sockets_have_one_winner() {
    let handles: Vec<String> = (0..32).map(|index| format!("a{index}")).collect();
    let (hub, backend, tokens) = setup(&handles);
    {
        let mut first = Client::open(hub.socket(), &tokens[0].1).unwrap();
        assert!(first.call("task_create", json!({ "title": "Only one" })).0);
    }
    let barrier = Arc::new(Barrier::new(tokens.len()));
    let socket = hub.socket().to_string();
    let racers: Vec<_> = tokens
        .iter()
        .map(|(_, token)| {
            let (barrier, socket, token) = (barrier.clone(), socket.clone(), token.clone());
            std::thread::spawn(move || {
                let mut client = Client::open(&socket, &token).unwrap();
                barrier.wait();
                client.call("task_claim", json!({ "number": 1 })).0
            })
        })
        .collect();
    let winners = racers
        .into_iter()
        .map(|racer| racer.join().unwrap())
        .filter(|won| *won)
        .count();
    assert_eq!(winners, 1);
    assert!(backend.swarm.lock().unwrap().board.tasks[0].owner.is_some());
    hub.shutdown();
}

#[cfg(unix)]
#[test]
fn the_bridge_pipes_stdio_to_the_hub() {
    use std::os::unix::net::UnixStream;

    let (hub, _backend, tokens) = setup(&["ada".to_string(), "bo".to_string()]);
    // One end plays the harness; the other is the bridge's stdin and stdout.
    let (harness, bridge_end) = UnixStream::pair().unwrap();
    let (socket, token) = (hub.socket().to_string(), tokens[1].1.clone());
    let input = bridge_end.try_clone().unwrap();
    std::thread::spawn(move || helm_mcp::bridge::pipe(&socket, &token, input, bridge_end));

    let mut reader = BufReader::new(harness.try_clone().unwrap());
    let mut writer = harness;
    let mut ask = |message: Value| {
        writeln!(writer, "{message}").unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()
    };
    let init = ask(
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2099-01-01" } }),
    );
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    let info = ask(
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "swarm_info", "arguments": {} } }),
    );
    let text = info["result"]["content"][0]["text"].as_str().unwrap();
    let info: Value = serde_json::from_str(text).unwrap();
    assert_eq!(info["you"]["handle"], "bo");

    // A bad token is reported, not hung on.
    let error = helm_mcp::bridge::pipe(hub.socket(), "nope", std::io::empty(), std::io::sink());
    assert!(matches!(error, Err(helm_mcp::bridge::BridgeError::Denied)));
    hub.shutdown();
}
