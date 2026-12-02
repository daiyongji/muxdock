use super::*;
use std::fs;
use std::io::{BufReader, Cursor};

use muxdock_core::manager::Agent;
use muxdock_core::manager_workspace::{ManagerId, ManagerSettings};
use muxdock_platform::manager_workspace_store::FileManagerWorkspaces;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture {
    directory: tempfile::TempDir,
    store: FileManagerWorkspaces,
    id: ManagerId,
    other_id: ManagerId,
    reader: ManagerReader,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let store = FileManagerWorkspaces::at(directory.path().join("registry"));
        let mut ids = Vec::new();
        for name in ["visible-manager", "hidden-other-manager"] {
            ids.push(
                store
                    .create(ManagerSettings {
                        name: name.into(),
                        workspace: directory.path().join(name),
                        agent: Agent::Codex,
                    })?
                    .id()
                    .clone(),
            );
        }
        let id = ids.remove(0);
        let other_id = ids.remove(0);
        let reader = ManagerReader::new(store.clone(), id.clone());
        Ok(Self {
            directory,
            store,
            id,
            other_id,
            reader,
        })
    }

    fn file(&self, id: &ManagerId) -> std::path::PathBuf {
        self.store.root().join(format!("{}.json", id.as_str()))
    }

    fn exchange(&self, messages: &[Value]) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
        let mut input = Vec::new();
        for message in messages {
            line(&mut input, message)?;
        }
        self.bytes(&input)
    }

    fn bytes(&self, input: &[u8]) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
        let mut output = Vec::new();
        serve(
            &self.reader,
            BufReader::with_capacity(7, Cursor::new(input)),
            &mut output,
        )?;
        responses(&output)
    }
}

fn responses(bytes: &[u8]) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
    assert!(bytes.is_empty() || bytes.last() == Some(&b'\n'));
    bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).map_err(Into::into))
        .collect()
}

fn line(output: &mut Vec<u8>, value: &Value) -> serde_json::Result<()> {
    output.extend(serde_json::to_vec(value)?);
    output.push(b'\n');
    Ok(())
}

fn request(id: impl Into<Value>, method: &str, params: Value) -> Value {
    let mut request = json!({"jsonrpc":"2.0", "id":id.into(), "method":method});
    request["params"] = params;
    request
}

fn initialize(id: i64, protocol: &str) -> Value {
    request(
        id,
        "initialize",
        json!({
            "protocolVersion":protocol,"capabilities":{},"clientInfo":{"name":"fixture","version":"1"}
        }),
    )
}

fn ready() -> Vec<Value> {
    vec![
        initialize(1, LATEST_PROTOCOL),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    ]
}

fn call(id: i64, arguments: Value) -> Value {
    let mut params = json!({"name":TOOL_NAME});
    params["arguments"] = arguments;
    request(id, "tools/call", params)
}

#[test]
fn manager_read_mcp_requires_initialize_then_initialized_and_only_lists_read_tool() -> TestResult {
    let f = Fixture::new()?;
    let output = f.exchange(&[
        request(10, "tools/list", json!({})),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        initialize(11, LATEST_PROTOCOL),
        call(12, json!({"view":"overview"})),
        json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{"_meta":{}}}),
        request(13, "tools/list", json!({})),
        initialize(14, PREVIOUS_PROTOCOL),
        request(15, "ping", json!({})),
    ])?;
    assert_eq!(output.len(), 6);
    assert_eq!(output[0]["error"]["code"], -32002);
    assert_eq!(output[1]["result"]["protocolVersion"], LATEST_PROTOCOL);
    assert_eq!(output[2]["error"]["code"], -32002);
    let tools = output[3]["result"]["tools"]
        .as_array()
        .ok_or("missing tools")?;
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], TOOL_NAME);
    assert_eq!(
        tools[0]["annotations"],
        json!({
            "readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false
        })
    );
    assert_eq!(output[4]["error"]["code"], -32600);
    assert_eq!(output[5]["result"], json!({}));
    Ok(())
}

#[test]
fn manager_read_mcp_negotiates_known_versions_without_echoing_unknown_versions() -> TestResult {
    let f = Fixture::new()?;
    for (asked, expected) in [
        (LATEST_PROTOCOL, LATEST_PROTOCOL),
        (PREVIOUS_PROTOCOL, PREVIOUS_PROTOCOL),
        ("unsupported-private-version", LATEST_PROTOCOL),
    ] {
        let output = f.exchange(&[initialize(1, asked)])?;
        assert_eq!(output[0]["result"]["protocolVersion"], expected);
        assert_eq!(output[0]["result"]["capabilities"], json!({"tools":{}}));
        assert!(!serde_json::to_string(&output)?.contains("unsupported-private-version"));
    }
    let output = f.exchange(&[
        request(1, "initialize", json!({"protocolVersion":LATEST_PROTOCOL})),
        initialize(2, LATEST_PROTOCOL),
    ])?;
    assert_eq!(output[0]["error"]["code"], -32602);
    assert_eq!(output[1]["result"]["protocolVersion"], LATEST_PROTOCOL);
    Ok(())
}

#[test]
fn manager_read_mcp_notifications_and_unsolicited_responses_never_reply() -> TestResult {
    let f = Fixture::new()?;
    let mut input = ready();
    input.extend([
        json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":"manager_stop","arguments":{"evidence":"false"}}}),
        json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":TOOL_NAME,"arguments":{"view":"overview"}}}),
        json!({"jsonrpc":"2.0","method":"ping"}),
        json!({"jsonrpc":"2.0","method":"unknown"}),
        json!({"jsonrpc":"2.0","id":99,"result":{}}),
        request(2,"ping",json!({})),
    ]);
    let output = f.exchange(&input)?;
    assert_eq!(output.len(), 2);
    assert_eq!(output[1]["id"], 2);
    assert_eq!(output[1]["result"], json!({}));
    Ok(())
}

#[test]
fn manager_read_mcp_rejects_mutation_tools_and_unknown_methods_without_echo_or_fallback()
-> TestResult {
    let f = Fixture::new()?;
    let original = fs::read(f.file(&f.id))?;
    let mut input = ready();
    let dangerous = [
        "manager_create",
        "manager_resolve",
        "manager_transact",
        "manager_prepare",
        "manager_send",
        "manager_reclaim",
        "manager_consume",
        "manager_stop",
        "manager_ack",
        "manager_bridge",
        "screenshot",
        "computer_use",
    ];
    for (index, name) in dangerous.iter().enumerate() {
        input.push(request(
            u64::try_from(index)? + 2,
            "tools/call",
            json!({"name":name,"arguments":{"evidence":"private-evidence"}}),
        ));
    }
    input.push(request(99, "unknown-method-C:/private/path", json!({})));
    let output = f.exchange(&input)?;
    assert_eq!(output.len(), dangerous.len() + 2);
    for response in &output[1..=dangerous.len()] {
        assert_eq!(response["error"]["code"], -32602);
        assert_eq!(response["error"]["message"], "Unknown tool");
    }
    assert_eq!(
        output.last().ok_or("missing response")?["error"]["code"],
        -32601
    );
    let encoded = serde_json::to_string(&output)?;
    assert!(!encoded.contains("private-evidence") && !encoded.contains("C:/private/path"));
    assert_eq!(fs::read(f.file(&f.id))?, original);
    Ok(())
}

#[test]
fn manager_read_mcp_scope_and_arguments_cannot_change_fixed_manager_or_write_records() -> TestResult
{
    let f = Fixture::new()?;
    let original = fs::read(f.file(&f.id))?;
    let other = fs::read(f.file(&f.other_id))?;
    let mut input = ready();
    input.push(call(2, json!({"view":"overview"})));
    for (index, extra) in ["manager_id", "root", "evidence"].into_iter().enumerate() {
        let mut arguments = json!({"view":"overview"});
        arguments[extra] = json!(f.other_id.as_str());
        input.push(call(i64::try_from(index)? + 3, arguments));
    }
    input.push(call(
        6,
        json!({"view":"goals","page":{"root":"private-root"}}),
    ));
    input.push(request(
        7,
        "tools/call",
        json!({"name":TOOL_NAME,"arguments":{"view":"overview"},"root":"private-root"}),
    ));
    let output = f.exchange(&input)?;
    let text = output[1]["result"]["content"][0]["text"]
        .as_str()
        .ok_or("missing snapshot")?;
    let view: Value = serde_json::from_str(text)?;
    assert_eq!(view["data"]["manager_id"], f.id.as_str());
    assert_eq!(view["snapshot_only"], true);
    assert!(!text.contains("hidden-other-manager"));
    for response in &output[2..] {
        assert_eq!(response["error"]["code"], -32602);
    }
    assert_eq!(fs::read(f.file(&f.id))?, original);
    assert_eq!(fs::read(f.file(&f.other_id))?, other);
    Ok(())
}

#[test]
fn manager_read_mcp_reader_errors_are_tool_errors_without_paths_or_storage_contents() -> TestResult
{
    let f = Fixture::new()?;
    let mut input = ready();
    input.push(call(
        2,
        json!({"view":"task","task_id":"missing-private-task"}),
    ));
    let output = f.exchange(&input)?;
    assert_eq!(output[1]["result"]["isError"], true);
    assert!(!serde_json::to_string(&output)?.contains("missing-private-task"));
    fs::write(f.file(&f.id), b"{private-storage-token")?;
    let mut input = ready();
    input.push(call(3, json!({"view":"overview"})));
    let output = f.exchange(&input)?;
    assert_eq!(output[1]["result"]["isError"], true);
    assert_eq!(
        output[1]["result"]["content"][0]["text"],
        "{\"error\":\"unavailable\"}"
    );
    let encoded = serde_json::to_string(&output)?;
    assert!(
        !encoded.contains("private-storage-token")
            && !encoded.contains(&f.file(&f.id).to_string_lossy().to_string())
    );
    assert_eq!(fs::read(f.file(&f.id))?, b"{private-storage-token");
    Ok(())
}

#[test]
fn manager_read_mcp_rejects_invalid_and_duplicate_ids_and_does_not_dispatch_batches() -> TestResult
{
    let f = Fixture::new()?;
    let mut input = ready();
    input.extend([
        request(Value::Null, "ping", json!({})),
        request(true, "ping", json!({})),
        request(json!(1.5), "ping", json!({})),
        request("same", "ping", json!({})),
        request(
            "same",
            "tools/call",
            json!({"name":TOOL_NAME,"arguments":{"view":"overview"}}),
        ),
        json!([request(30, "ping", json!({}))]),
        request(31, "ping", json!({})),
    ]);
    let output = f.exchange(&input)?;
    for response in &output[1..=3] {
        assert_eq!(response["error"]["code"], -32600);
        assert!(response.get("id").is_none());
    }
    assert_eq!(output[4]["result"], json!({}));
    assert_eq!(output[5]["error"]["message"], "Request ID already used");
    assert_eq!(output[6]["error"]["code"], -32600);
    assert_eq!(output[7]["id"], 31);
    Ok(())
}

#[test]
fn manager_read_mcp_malformed_utf8_json_and_partial_eof_use_negotiated_error_ids() -> TestResult {
    let f = Fixture::new()?;
    for version in [LATEST_PROTOCOL, PREVIOUS_PROTOCOL] {
        let mut input = Vec::new();
        line(&mut input, &initialize(1, version))?;
        input.extend_from_slice(b"\xff\n{broken-json\n");
        line(&mut input, &request(2, "ping", json!({})))?;
        input.extend_from_slice(b"{\"incomplete\":");
        let output = f.bytes(&input)?;
        assert_eq!(output.len(), 5);
        for index in [1, 2, 4] {
            assert_eq!(output[index]["error"]["code"], -32700);
            if version == PREVIOUS_PROTOCOL {
                assert_eq!(output[index].get("id"), Some(&Value::Null));
            } else {
                assert!(output[index].get("id").is_none());
            }
        }
        assert_eq!(output[3]["id"], 2);
        assert!(!serde_json::to_string(&output)?.contains("broken-json"));
    }
    Ok(())
}

#[test]
fn manager_read_mcp_oversized_frame_resynchronizes_and_unbounded_line_exits() -> TestResult {
    let f = Fixture::new()?;
    let mut input = vec![b' '; MAX_INPUT_BYTES + 5];
    input.push(b'\n');
    line(&mut input, &request(4, "ping", json!({})))?;
    let output = f.bytes(&input)?;
    assert_eq!(output.len(), 2);
    assert_eq!(output[0]["error"]["code"], -32600);
    assert_eq!(output[1]["id"], 4);
    let mut huge = vec![b' '; MAX_SCANNED_BYTES + 1];
    huge.push(b'\n');
    line(&mut huge, &request(5, "ping", json!({})))?;
    let mut output = Vec::new();
    assert!(
        serve(
            &f.reader,
            BufReader::with_capacity(13, Cursor::new(huge)),
            &mut output
        )
        .is_err()
    );
    assert!(output.is_empty());
    Ok(())
}

#[test]
fn manager_read_mcp_full_response_limit_never_writes_truncated_success() -> TestResult {
    let mut output = Vec::new();
    write_response(
        &mut output,
        &ok(&json!(9), json!({"oversize":"x".repeat(MAX_OUTPUT_BYTES)})),
    )?;
    assert!(output.len() <= MAX_OUTPUT_BYTES);
    let parsed = responses(&output)?;
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0]["id"], 9);
    assert_eq!(parsed[0]["error"]["code"], -32000);
    assert!(parsed[0].get("result").is_none());
    Ok(())
}

#[test]
fn manager_read_mcp_schema_matches_query_names_and_cursor_dependencies() -> TestResult {
    let schema = query_schema();
    let variants = schema["oneOf"]
        .as_array()
        .ok_or("missing schema variants")?;
    assert_eq!(variants.len(), 10);
    for variant in variants {
        assert_eq!(variant["additionalProperties"], false);
    }
    let context = variants
        .iter()
        .find(|v| v["properties"]["view"]["const"] == "project_context")
        .ok_or("missing context view")?;
    let mut required = context["required"]
        .as_array()
        .ok_or("missing required fields")?
        .iter()
        .map(|v| v.as_str().ok_or("invalid required field"))
        .collect::<Result<Vec<_>, _>>()?;
    required.sort_unstable();
    assert_eq!(required, vec!["project_id", "query", "view"]);
    for query in context["properties"]["query"]["oneOf"]
        .as_array()
        .ok_or("missing context queries")?
    {
        assert_eq!(query["additionalProperties"], false);
    }
    for (view, cursor) in [("goals", "after_id"), ("messages", "after_sequence")] {
        let variant = variants
            .iter()
            .find(|value| value["properties"]["view"]["const"] == view)
            .ok_or("missing view")?;
        let page = &variant["properties"]["page"];
        assert_eq!(page["additionalProperties"], false);
        assert_eq!(
            page["dependentRequired"][cursor],
            json!(["expected_ledger_revision"])
        );
        assert_eq!(page["properties"]["limit"]["maximum"], 32);
    }
    Ok(())
}

#[test]
fn manager_read_mcp_request_identity_memory_is_bounded_for_a_long_session() -> TestResult {
    let f = Fixture::new()?;
    let mut protocol = Protocol::default();
    for id in 0..MAX_REQUESTS {
        let bytes = serde_json::to_vec(&request(u64::try_from(id)?, "ping", json!({})))?;
        assert!(protocol.handle(&f.reader, None, &bytes)?.is_some());
    }
    assert_eq!(protocol.request_ids.len(), MAX_REQUESTS);
    let extra = serde_json::to_vec(&request(u64::try_from(MAX_REQUESTS)?, "ping", json!({})))?;
    assert!(protocol.handle(&f.reader, None, &extra).is_err());
    Ok(())
}

#[path = "manager_resolve_mcp_tests.rs"]
mod planning;

#[test]
fn manager_read_mcp_context_reads_legacy_home_snapshots_without_touching_sources() -> TestResult {
    use muxdock_core::manager_workspace::WorkspaceChange;
    use muxdock_platform::manager_project_context;
    use muxdock_platform::manager_setup::VerifiedProjectCatalog;
    let f = Fixture::new()?;
    fs::create_dir_all(f.directory.path().join("visible-manager"))?;
    let project = f.directory.path().join("context-project");
    fs::create_dir(&project)?;
    let source = project.join("MEMORY.md");
    fs::write(&source, "known project context\n")?;
    let catalog_path = f.directory.path().join("context-projects.toml");
    fs::write(
        &catalog_path,
        format!(
            "version=2\n[[project]]\nid='context-project'\nname='Context'\ntarget='local'\npath={}\n",
            serde_json::to_string(&project)?
        ),
    )?;
    let catalog = VerifiedProjectCatalog::load(&catalog_path)?;
    f.store.revise(
        &f.id,
        0,
        &[WorkspaceChange::LinkProject {
            project_id: "context-project".into(),
            agent: None,
        }],
        catalog.catalog(),
    )?;
    let preview = manager_project_context::discover(
        &f.store,
        &f.id,
        "context-project",
        1,
        &catalog,
        None,
        None,
    )?;
    let source_ids: Vec<_> = preview
        .preview()
        .sources
        .iter()
        .map(|s| s.source.id.clone())
        .collect();
    manager_project_context::import(
        &f.store,
        &f.id,
        "context-project",
        "mcp-import",
        0,
        Some(&preview),
        &source_ids,
    )?;
    fs::remove_file(source)?;
    // The CLI canonicalizes its registry when opening a fresh process.
    let reader = ManagerReader::new(
        FileManagerWorkspaces::at(fs::canonicalize(f.store.root())?),
        f.id.clone(),
    );
    let query = json!({"view":"project_context","project_id":"context-project","query":{"kind":"source","revision":1,"source_id":source_ids[0]}});
    let mut input = Vec::new();
    for request in ready().into_iter().chain([call(10, query),call(11,json!({"view":"project_context","project_id":"context-project","query":{"kind":"import","directory":"other"}}))]) {line(&mut input,&request)?;}
    let mut output = Vec::new();
    serve(&reader, Cursor::new(input), &mut output)?;
    let output = responses(&output)?;
    let encoded = output[1]["result"]["content"][0]["text"]
        .as_str()
        .ok_or("missing content")?;
    let value: Value = serde_json::from_str(encoded)?;
    assert_eq!(value["data"]["content"], "known project context\n");
    assert!(output[2].get("error").is_some() || output[2]["result"]["isError"] == true);
    assert_eq!(f.store.load(&f.id)?.ledger().revision(), 0);
    Ok(())
}
