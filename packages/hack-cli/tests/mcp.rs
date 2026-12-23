mod common;
use common::Fixture;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::Shutdown,
    os::unix::{fs::MetadataExt, io::OwnedFd, net::UnixStream},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

/// Use a pair of bidirectional sockets to put real, bounded reads around
/// both sides of the stdio contract. Fixtures never inherit client settings.
struct Client {
    writer: UnixStream,
    reader: BufReader<UnixStream>,
    child: Child,
    next: usize,
}
impl Client {
    fn start(mut cmd: Command) -> Self {
        let (writer, transport) = UnixStream::pair().unwrap();
        writer
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        let reader = BufReader::new(writer.try_clone().unwrap());
        let input: OwnedFd = transport.try_clone().unwrap().into();
        let output: OwnedFd = transport.into();
        let child = cmd
            .args(["--no-interactive", "mcp", "serve"])
            .stdin(Stdio::from(input))
            .stdout(Stdio::from(output))
            .spawn()
            .unwrap();
        drop(cmd);
        let mut client = Self {
            writer,
            reader,
            child,
            next: 1,
        };
        let hello=client.request("initialize",json!({"protocolVersion":"2024-11-05","clientInfo":{"name":"fixture","version":"1"},"capabilities":{}}));
        assert_eq!(hello["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(hello["result"]["serverInfo"]["name"], "hack-cli");
        writeln!(
            client.writer,
            r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
        )
        .unwrap();
        client
    }
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        let message = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}).to_string();
        self.writer.write_all(&message.as_bytes()[..4]).unwrap();
        writeln!(self.writer, "{}", &message[4..]).unwrap();
        let mut buf = String::new();
        self.reader.read_line(&mut buf).unwrap();
        let v: Value = serde_json::from_str(&buf).unwrap();
        assert_eq!(v["id"], id);
        assert_eq!(v["jsonrpc"], "2.0");
        v
    }
    fn tool(&mut self, name: &str, input: Value) -> Value {
        let reply = self.request(
            "tools/call",
            json!({"name":format!("hack.project.{name}"),"arguments":input}),
        );
        let body = &reply["result"];
        let payload = &body["structuredContent"];
        let text = body["content"][0]["text"].as_str().unwrap();
        assert_eq!(serde_json::from_str::<Value>(text).unwrap(), *payload);
        assert_ne!(payload["ok"] == true, body["isError"] == true);
        payload.clone()
    }
    fn close(&mut self) {
        self.writer.shutdown(Shutdown::Write).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success());
                return;
            }
            assert!(Instant::now() < deadline, "server ignored EOF");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.writer.shutdown(Shutdown::Write);
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
fn compose() -> Fixture {
    let f = Fixture::new();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "services: {app: {image: fixture}}\n",
    )
    .unwrap();
    f.script("hack-cli-compat", "echo attempted >>companion; exit 79");
    f
}

#[test]
fn stdio_advertises_one_schema_and_refuses_without_spawn_or_audit() {
    let f = compose();
    f.script("test-child", "echo attempted >>called; exit 81");
    let mut cmd = f.cmd();
    cmd.env("HACK_MCP_COMMAND", f.path.join("test-child"));
    let mut client = Client::start(cmd);
    let listed = client.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 22);
    for tool in tools {
        assert_eq!(tool["outputSchema"]["properties"]["ok"]["type"], "boolean");
    }
    let p = client.tool(
        "exec",
        json!({"service":"-untrusted","cmd":[],"unknown-user-key":true,"timeoutMs":0}),
    );
    assert_eq!(p["spawned"], false);
    assert_eq!(p["error"]["reason"], "invalid_arguments");
    assert!(!p.to_string().contains("untrusted") && !p.to_string().contains("unknown-user-key"));
    assert!(
        p["stderr"]
            .as_str()
            .unwrap()
            .starts_with("Invalid arguments: service, cmd, timeoutMs.")
    );
    let p = client.tool("up", json!({"projectName":"a","repoRoot":"ignored"}));
    assert_eq!(p["error"]["reason"], "conflicting_project_selection");
    let prompt = client.request(
        "prompts/get",
        json!({"name":"hack-init","arguments":{"repoRoot":"sensitive-missing-location"}}),
    );
    assert_eq!(prompt["error"]["code"], -32602);
    assert!(!prompt.to_string().contains("sensitive-missing-location"));
    client.close();
    for file in ["companion", "called", ".hack/mcp-audit.log"] {
        assert!(!f.path.join(file).exists());
    }
}

#[test]
fn value_free_metadata_uses_real_self_for_legacy_list_and_explain() {
    let f = compose();
    fs::write(f.path.join(".hack/hack.env.json"),r#"{"version":1,"vars":[{"key":"MOCK_FIELD","required":true},{"key":"MOCK_SERVICE","required":true,"services":["app"]}]}"#).unwrap();
    fs::write(f.path.join(".hack/.env"), "MOCK_FIELD=sample-base\n").unwrap();
    fs::write(f.path.join(".hack/.env.dev"), "MOCK_FIELD=sample-overlay\n").unwrap();
    let mut client = Client::start(f.cmd());
    let p = client.tool(
        "env.keys",
        json!({"env":"dev","service":"global","showSecrets":true}),
    );
    assert_eq!(p["ok"], true);
    assert_eq!(p["data"]["keys"].as_array().unwrap().len(), 1);
    assert_eq!(p["data"]["keys"][0]["resolved_from"], "dotenv");
    assert!(!p.to_string().contains("sample-"));
    let p = client.tool("env.keys", json!({}));
    assert_eq!(p["ok"], false);
    assert_eq!(p["data"]["missing_required"], json!(["MOCK_SERVICE"]));
    assert_eq!(p["stdout"], "");
    assert!(!p.to_string().contains("sample-"));
    let p = client.tool(
        "env.explain",
        json!({"key":"MOCK_FIELD","env":"dev","target":"compose"}),
    );
    assert_eq!(p["data"]["delivered_to"], json!(["compose"]));
    assert_eq!(p["data"]["source"], "dotenv");
    assert!(!p.to_string().contains("sample-"));
    client.close();
    let audit = f.path.join(".hack/mcp-audit.log");
    assert_eq!(fs::metadata(&audit).unwrap().mode() & 0o777, 0o600);
    assert!(!fs::read_to_string(audit).unwrap().contains("sample-"));
    assert!(!f.path.join("companion").exists());
}

#[test]
fn no_replay_or_raw_output_after_a_child_error_and_no_arguments_in_start_audit() {
    let f = compose();
    f.script(
        "child",
        r#"
printf '%s\n' "$@" >>invocations
if [ "$1" = env ]; then
    echo '{"vars":[{"key":"MOCK","value":"synthetic-error"}]}'
    echo synthetic-error >&2
    exit 7
fi
test "$HACK_NO_INTERACTIVE" = 1
test "$HACK_ORIGIN" = agent
case "$HACK_COMMAND_CALLER" in mcp:*) : ;; *) exit 8 ;; esac
echo '{"ok":true,"data":{"reused":false}}'
"#,
    );
    let mut cmd = f.cmd();
    cmd.env("HACK_MCP_COMMAND", f.path.join("child"));
    let mut client = Client::start(cmd);
    let p = client.tool("env.keys", json!({}));
    assert_eq!(p["exitCode"], 7);
    assert_eq!(p["data"]["keys"][0]["key"], "MOCK");
    assert!(!p.to_string().contains("synthetic-error"));
    let p=client.tool("command.start",json!({"operation":"exec","requestKey":"demo","branch":"topic","service":"app","cmd":["echo","mock-argument","--branch","other"]}));
    assert_eq!(p["data"]["reused"], false);
    client.close();
    assert_eq!(
        fs::read_to_string(f.path.join("invocations")).unwrap(),
        "env\nlist\n--json\nexec\n--branch=topic\n--detach\n--json\n--request-key=demo\n--\napp\necho\nmock-argument\n--branch\nother\n"
    );
    let audit = fs::read_to_string(f.path.join(".hack/mcp-audit.log")).unwrap();
    assert_eq!(audit.lines().count(), 2);
    assert!(audit.contains("sha256="));
    assert!(!audit.contains("mock-argument") && !audit.contains("synthetic-error"));
    assert!(!f.path.join("companion").exists());
}
