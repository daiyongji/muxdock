#![allow(clippy::unwrap_used)]
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use muxdock_core::manager_workspace::ManagerId;
use muxdock_platform::manager_workspace_store::FileManagerWorkspaces;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::api::{Api, Command};
use crate::server::{Host, MAX_BODY, router};

const AUTHORITY: &str = "127.0.0.1:32109";
const TOKEN: &str = "fixture-only-owner-key";

struct Fixture {
    root: tempfile::TempDir,
    host: Arc<Host>,
}
impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let catalog = root.path().join("projects.toml");
        std::fs::write(&catalog, "version = 2\n[[project]]\nid = 'web-project'\nname = 'Web project'\npath = '/fixture/project'\ntarget = 'local'\n").unwrap();
        let api = Api::new(
            FileManagerWorkspaces::at(root.path().join("registry")),
            None,
            Some(catalog),
        );
        Self {
            root,
            host: Arc::new(Host::new(api, AUTHORITY.to_owned(), TOKEN)),
        }
    }
    async fn command(&self, command: Value) -> (StatusCode, Value) {
        request(
            self.host.clone(),
            &serde_json::to_string(&command).unwrap(),
            Some(TOKEN),
            None,
            AUTHORITY,
        )
        .await
    }
    async fn create(&self) -> String {
        let (_, boot) = self.command(json!({"action":"bootstrap"})).await;
        let (_, prepared) = self.command(json!({"action":"prepare_create", "name":"Web Manager", "directory":self.root.path().join("manager"), "agent":"ClaudeCode", "project_ids":["web-project"], "catalog_ticket":boot["data"]["catalog_ticket"]})).await;
        let ticket = prepared["data"]["ticket"].as_str().unwrap();
        let (status, created) = self
            .command(json!({"action":"create", "ticket":ticket}))
            .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        created["data"]["manager_id"].as_str().unwrap().to_owned()
    }
}

async fn request(
    host: Arc<Host>,
    body: &str,
    token: Option<&str>,
    origin: Option<&str>,
    authority: &str,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/api")
        .header("host", authority)
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    if let Some(origin) = origin {
        builder = builder.header("origin", origin);
    }
    let response = router(host)
        .oneshot(builder.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let bytes = to_bytes(response.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}
fn goal_plan(manager: &str, expected: u64) -> Value {
    json!({"action":"plan", "manager_id":manager, "request":{
        "planning_id":"web-plan-1", "expected_configuration_revision":0, "expected_ledger_revision":expected,
        "operations":[{"kind":"create_goal", "goal_id":"web-goal", "objective":"Ship <login>", "acceptance":"End to end"},
            {"kind":"create_task", "task_id":"web-task", "goal_id":"web-goal", "project_id":"web-project", "spec":{"objective":"Implement login", "scope":"Owned project", "acceptance":"Login works"}}]}})
}

#[tokio::test]
async fn web_bootstrap_and_rejected_requests_have_no_storage_side_effects() {
    let fixture = Fixture::new();
    let missing = fixture.root.path().join("registry");
    for (token, origin, authority) in [
        (None, None, AUTHORITY),
        (Some("wrong-key"), None, AUTHORITY),
        (Some(TOKEN), Some("https://foreign.invalid"), AUTHORITY),
        (Some(TOKEN), None, "foreign.invalid:32109"),
    ] {
        let (status, _) = request(
            fixture.host.clone(),
            r#"{"action":"bootstrap"}"#,
            token,
            origin,
            authority,
        )
        .await;
        assert!(matches!(
            status,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ));
        assert!(!missing.exists());
    }
    let (status, result) = fixture.command(json!({"action":"bootstrap"})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["data"]["projects"][0]["name"], "Web project");
    assert_eq!(result["data"]["native_execution_available"], true);
    assert_eq!(
        result["data"]["native_execution_transport"],
        "muxdock_session"
    );
    assert!(!missing.exists());
}

#[tokio::test]
async fn web_real_storage_create_plan_replay_revise_and_reopen() {
    let fixture = Fixture::new();
    let manager = fixture.create().await;
    let record = fixture.root.path().join("manager/.muxdock/manager.json");
    assert!(record.is_file());
    let (status, result) = fixture.command(goal_plan(&manager, 0)).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["data"]["delivery_attempted"], false);
    let saved = std::fs::read(&record).unwrap();
    let (_, replay) = fixture.command(goal_plan(&manager, 99)).await;
    assert_eq!(replay["data"]["historical"], true);
    assert_eq!(std::fs::read(&record).unwrap(), saved);
    let mut stale = goal_plan(&manager, 0);
    stale["request"]["planning_id"] = json!("another-plan");
    let (_, rejected) = fixture.command(stale).await;
    assert_eq!(rejected["error"], "stale_ledger");
    assert_eq!(std::fs::read(&record).unwrap(), saved);
    let ledger_revision = result["data"]["ledger_revision"].as_u64().unwrap();
    let (_, revised) = fixture.command(json!({"action":"plan", "manager_id":manager, "request":{
        "planning_id":"revision-2", "expected_configuration_revision":0, "expected_ledger_revision":ledger_revision,
        "operations":[{"kind":"revise_task","task_id":"web-task","expected_task_revision":1,
            "spec":{"objective":"Login with MFA","scope":"Same project","acceptance":"MFA works"}}]}})).await;
    assert_eq!(revised["ok"], true, "{revised}");
    let reopened = Api::new(
        fixture.host.api.store.clone(),
        Some(ManagerId::new(manager.clone()).unwrap()),
        None,
    );
    let read = reopened.execute(serde_json::from_value(json!({"action":"read","manager_id":manager,"query":{"view":"task","task_id":"web-task"}})).unwrap()).unwrap();
    assert_eq!(read["data"]["objective"], "Login with MFA");
    assert_eq!(read["data"]["current_revision"], 2);
    let workspace = fixture
        .host
        .api
        .store
        .load(&ManagerId::new(manager).unwrap())
        .unwrap();
    assert_eq!(workspace.local_native_launch_attempts(), 0);
    assert!(workspace.ledger().runs().is_empty());
    assert!(workspace.ledger().manager_session().is_none());
}

#[tokio::test]
async fn web_frozen_creation_replay_does_not_replace_manager() {
    let fixture = Fixture::new();
    let (_, result) = fixture.command(json!({"action":"prepare_create", "name":"One", "directory":fixture.root.path().join("home"), "agent":"Codex", "project_ids":[]})).await;
    assert!(!fixture.root.path().join("home").exists());
    let command = json!({"action":"create","ticket":result["data"]["ticket"]});
    let (_, first) = fixture.command(command.clone()).await;
    let record = fixture.root.path().join("home/.muxdock/manager.json");
    let before = std::fs::read(&record).unwrap();
    let (_, replay) = fixture.command(command).await;
    assert_eq!(replay["data"]["manager_id"], first["data"]["manager_id"]);
    assert_eq!(replay["data"]["historical"], true);
    assert_eq!(std::fs::read(record).unwrap(), before);
    for option in ["--orchestrator-directory", "--manager-directory"] {
        let opened = crate::Options::parse(vec![
            option.into(),
            fixture.root.path().join("home").into_os_string(),
        ])
        .unwrap();
        assert_eq!(
            opened.manager.unwrap().as_str(),
            first["data"]["manager_id"].as_str().unwrap()
        );
    }
    assert!(
        crate::Options::parse(vec![
            "--orchestrator-directory".into(),
            fixture.root.path().join("home").into_os_string(),
            "--manager-directory".into(),
            fixture.root.path().join("home").into_os_string()
        ])
        .is_err()
    );
    let reopened = Api::new(fixture.host.api.store.clone(), None, None);
    let lost: Command =
        serde_json::from_value(json!({"action":"create","ticket":result["data"]["ticket"]}))
            .unwrap();
    assert_eq!(
        reopened.execute(lost).unwrap_err().0,
        "creation_ticket_expired"
    );
}

#[tokio::test]
async fn web_strict_json_cannot_inject_native_events_or_scope() {
    let fixture = Fixture::new();
    for body in [
        r#"{"action":"bootstrap","action":"create"}"#,
        r#"{"action":"bootstrap","registry":"foreign"}"#,
        r#"{"action":"confirm_stopped","manager_id":"anything"}"#,
        r#"{"action":"read","manager_id":"anything","query":{"view":"overview","ready":true}}"#,
    ] {
        let (status, _) = request(fixture.host.clone(), body, Some(TOKEN), None, AUTHORITY).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    let (status, _) = request(
        fixture.host.clone(),
        &"x".repeat(MAX_BODY + 1),
        Some(TOKEN),
        None,
        AUTHORITY,
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(!fixture.root.path().join("registry").exists());
}

#[tokio::test]
async fn web_fixed_manager_scope_refuses_other_manager_and_creation() {
    let fixture = Fixture::new();
    let manager = fixture.create().await;
    let scoped = Api::new(
        fixture.host.api.store.clone(),
        Some(ManagerId::new(manager).unwrap()),
        None,
    );
    for command in [
        json!({"action":"read","manager_id":"manager-other","query":{"view":"overview"}}),
        json!({"action":"prepare_create","name":"Other","directory":fixture.root.path().join("other"),"agent":"Codex","project_ids":[]}),
    ] {
        assert_eq!(
            scoped
                .execute(serde_json::from_value(command).unwrap())
                .unwrap_err()
                .0,
            "scope_changed"
        );
    }
    assert!(!fixture.root.path().join("other").exists());
}

#[tokio::test]
async fn web_snapshot_uses_one_revision_and_excludes_execution_fields() {
    let fixture = Fixture::new();
    let manager = fixture.create().await;
    let (_, planned) = fixture.command(goal_plan(&manager, 0)).await;
    let command = json!({"action":"snapshot","manager_id":manager,"expected_configuration_revision":0,
        "expected_ledger_revision":planned["data"]["ledger_revision"]});
    let before = std::fs::read(fixture.root.path().join("manager/.muxdock/manager.json")).unwrap();
    let (_, snapshot) = fixture.command(command.clone()).await;
    assert_eq!(snapshot["data"]["snapshot_only"], true);
    assert_eq!(snapshot["data"]["goals"][0]["objective"], "Ship <login>");
    for key in [
        "runs",
        "messages",
        "directory",
        "native_manager_session",
        "authorization",
        "input",
    ] {
        assert!(snapshot["data"].get(key).is_none());
    }
    let mut stale = command;
    stale["expected_ledger_revision"] = json!(0);
    let (_, rejected) = fixture.command(stale).await;
    assert_eq!(rejected["error"], "stale_revision");
    assert_eq!(
        std::fs::read(fixture.root.path().join("manager/.muxdock/manager.json")).unwrap(),
        before
    );
}

#[tokio::test]
async fn web_follow_up_is_saved_without_delivery_and_duplicate_is_historical() {
    let fixture = Fixture::new();
    let manager = fixture.create().await;
    let (_, plan) = fixture.command(goal_plan(&manager, 0)).await;
    let command = json!({"action":"request","manager_id":manager,"request":{
        "request_id":"followup-1","expected_configuration_revision":0,"expected_ledger_revision":plan["data"]["ledger_revision"],
        "message":{"kind":"follow_up","task_id":"web-task","task_revision":1,"run":null,"previous":null,"body":"Cover errors too"}}});
    let (_, first) = fixture.command(command.clone()).await;
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(first["data"]["delivery_attempted"], false);
    let (_, replay) = fixture.command(command).await;
    assert_eq!(replay["data"]["historical"], true);
    let (_, messages) = fixture
        .command(json!({"action":"read","manager_id":manager,"query":{"view":"messages"}}))
        .await;
    assert_eq!(messages["data"]["data"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn web_static_assets_have_csp_and_never_contain_the_owner_key() {
    let fixture = Fixture::new();
    for path in ["/", "/style.css", "/app.js", "/model.js"] {
        let response = router(fixture.host.clone())
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header("host", AUTHORITY)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response.headers()["content-security-policy"]
                .to_str()
                .unwrap()
                .contains("frame-ancestors 'none'")
        );
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains(TOKEN));
    }
}

#[test]
fn web_cli_rejects_mixed_scope_and_remote_bind_options() {
    for args in [
        vec!["--listen", "0.0.0.0:80"],
        vec!["--port", "65536"],
        vec!["--registry", "relative"],
        vec!["--port", "1", "--port", "2"],
    ] {
        assert!(crate::Options::parse(args.into_iter().map(Into::into).collect()).is_err());
    }
}

#[tokio::test]
async fn web_catalog_selection_is_frozen_and_add_projects_uses_cas() {
    let fixture = Fixture::new();
    let manager = fixture.create().await;
    let (_, old_boot) = fixture.command(json!({"action":"bootstrap"})).await;
    let source = fixture.root.path().join("projects.toml");
    let mut catalog = std::fs::read_to_string(&source).unwrap();
    catalog.push_str("\n[[project]]\nid='second'\nname='Second project'\ntarget='local'\npath='/fixture/second'\n");
    std::fs::write(&source, catalog).unwrap();
    let mut command = json!({"action":"add_projects","manager_id":manager,"expected_configuration_revision":0,
        "project_ids":["second"],"catalog_ticket":old_boot["data"]["catalog_ticket"]});
    let (_, changed) = fixture.command(command.clone()).await;
    assert_eq!(changed["error"], "catalog_changed");
    let (_, boot) = fixture.command(json!({"action":"bootstrap"})).await;
    command["catalog_ticket"] = boot["data"]["catalog_ticket"].clone();
    let (_, saved) = fixture.command(command.clone()).await;
    assert_eq!(saved["data"]["configuration_revision"], 1);
    let (_, stale) = fixture.command(command).await;
    assert_eq!(stale["error"], "stale_configuration");
    let workspace = fixture
        .host
        .api
        .store
        .load(&ManagerId::new(manager).unwrap())
        .unwrap();
    assert_eq!(workspace.projects().len(), 2);
    assert!(workspace.ledger().runs().is_empty());
}

#[tokio::test]
async fn web_home_question_answer_is_atomic_replayable_and_never_sent() {
    use muxdock_core::manager::{Change, DecisionRequest, EventId, OperationId, TaskId};
    use muxdock_core::manager_messages::{
        MessageAttribution, MessageDirection, MessageDraft, MessageEvent, MessageId, MessageKind,
    };
    let fixture = Fixture::new();
    let manager = fixture.create().await;
    fixture.command(goal_plan(&manager, 0)).await;
    let id = ManagerId::new(manager.clone()).unwrap();
    let saved = fixture.host.api.store.load(&id).unwrap();
    fixture
        .host
        .api
        .store
        .transact(
            &id,
            saved.revision(),
            DecisionRequest {
                source_event: EventId("fixture-question".into()),
                operation_id: OperationId("fixture-question".into()),
                expected_revision: saved.ledger().revision(),
                rationale: "owned test question".into(),
                changes: vec![Change::Message(MessageEvent::Append(MessageDraft {
                    id: MessageId("question-1".into()),
                    attribution: MessageAttribution {
                        task_id: TaskId("web-task".into()),
                        task_revision: 1,
                        run: None,
                    },
                    direction: MessageDirection::Inbox,
                    kind: MessageKind::Question,
                    body: "Which branch?".into(),
                }))],
            },
        )
        .unwrap();
    let (_, read) = fixture.command(json!({"action":"read","manager_id":manager,"query":{"view":"message","message_id":"question-1"}})).await;
    let message = &read["data"]["data"];
    let command = json!({"action":"resolve","manager_id":manager,"request":{
        "processing_id":"answer-question-1","expected_configuration_revision":0,"expected_ledger_revision":read["data"]["ledger_revision"],
        "messages":[{"id":message["id"],"sequence":message["sequence"],"attribution":message["attribution"]}],
        "answers":[{"question_id":"question-1","reply_id":"answer-1","body":"Use the owned branch"}]}});
    let (_, answer) = fixture.command(command.clone()).await;
    assert_eq!(answer["ok"], true, "{answer}");
    let (_, replay) = fixture.command(command).await;
    assert_eq!(replay["data"]["historical"], true);
    let current = fixture.host.api.store.load(&id).unwrap();
    assert_eq!(current.ledger().messages().messages().len(), 2);
    let saved_answer = &current.ledger().messages().messages()[&MessageId("answer-1".into())];
    assert!(!saved_answer.received);
    assert_eq!(saved_answer.draft.body, "Use the owned branch");
    assert_eq!(current.local_native_launch_attempts(), 0);
    assert!(current.ledger().runs().is_empty());
}

#[tokio::test]
async fn home_limited_services_refuse_missing_original_record_without_recreating_it() {
    use muxdock_platform::manager_decisions::ManagerDecisions;
    use muxdock_platform::manager_planning::ManagerPlanning;
    use muxdock_platform::manager_requests::ManagerRequests;
    let fixture = Fixture::new();
    let manager = fixture.create().await;
    let id = ManagerId::new(manager.clone()).unwrap();
    let planner = ManagerPlanning::new(&fixture.host.api.store, id.clone()).unwrap();
    let decisions = ManagerDecisions::new(&fixture.host.api.store, id.clone()).unwrap();
    let requests = ManagerRequests::new(&fixture.host.api.store, id).unwrap();
    let record = fixture.root.path().join("manager/.muxdock/manager.json");
    std::fs::remove_file(&record).unwrap();
    let plan = serde_json::from_value(goal_plan(&manager, 0)["request"].clone()).unwrap();
    assert!(planner.plan(plan).is_err());
    let decision = serde_json::from_value(json!({"processing_id":"missing","expected_configuration_revision":0,"expected_ledger_revision":0,"messages":[]})).unwrap();
    assert!(decisions.resolve(decision).is_err());
    let request = serde_json::from_value(json!({"request_id":"missing","expected_configuration_revision":0,"expected_ledger_revision":0,
        "message":{"kind":"follow_up","task_id":"web-task","task_revision":1,"run":null,"previous":null,"body":"no write"}})).unwrap();
    assert!(requests.request(request).is_err());
    assert!(!record.exists());
}

#[tokio::test]
async fn web_context_import_search_refresh_and_replay_use_original_project_scope() {
    let fixture = Fixture::new();
    let project = fixture.root.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let memory = project.join("MEMORY.md");
    std::fs::write(&memory, "original_memory_value\n").unwrap();
    let catalog = fixture.root.path().join("projects.toml");
    std::fs::write(&catalog,format!("version=2\n[[project]]\nid='web-project'\nname='Web project'\ntarget='local'\npath={}\n",serde_json::to_string(&project).unwrap())).unwrap();
    let manager = fixture.create().await;
    let record = fixture.root.path().join("manager/.muxdock/manager.json");
    let original = std::fs::read(&record).unwrap();
    let (_, boot) = fixture.command(json!({"action":"bootstrap"})).await;
    let discovery = json!({"action":"context_discover","manager_id":manager,"project_id":"web-project","expected_configuration_revision":0,"catalog_ticket":boot["data"]["catalog_ticket"]});
    let (status, preview) = fixture.command(discovery.clone()).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let source_id = preview["data"]["sources"][0]["id"].clone();
    let command = json!({"action":"context_import","manager_id":manager,"project_id":"web-project","request_id":"web-context-first","expected_context_revision":0,"ticket":preview["data"]["ticket"],"source_ids":[source_id]});
    let (_, saved) = fixture.command(command.clone()).await;
    assert_eq!(saved["data"]["imported"], 1, "{saved}");
    assert_eq!(
        std::fs::read_to_string(&memory).unwrap(),
        "original_memory_value\n"
    );
    std::fs::write(&memory, "updated_memory_value\n").unwrap();
    let (_, preview) = fixture.command(discovery).await;
    assert_eq!(preview["data"]["sources"][0]["change"], "changed");
    let (_,updated)=fixture.command(json!({"action":"context_import","manager_id":manager,"project_id":"web-project","request_id":"web-context-second","expected_context_revision":1,"ticket":preview["data"]["ticket"],"source_ids":[source_id]})).await;
    assert_eq!(updated["data"]["context_revision"], 2, "{updated}");
    let reopened = Arc::new(Host::new(
        Api::new(fixture.host.api.store.clone(), None, Some(catalog)),
        AUTHORITY.to_owned(),
        TOKEN,
    ));
    let (_, historical) = request(
        reopened.clone(),
        &command.to_string(),
        Some(TOKEN),
        None,
        AUTHORITY,
    )
    .await;
    assert_eq!(historical["data"]["historical"], true);
    let query = json!({"action":"read","manager_id":manager,"query":{"view":"project_context","project_id":"web-project","query":{"kind":"search","revision":1,"query":"original_memory","limit":16}}});
    let (_, found) = request(reopened, &query.to_string(), Some(TOKEN), None, AUTHORITY).await;
    assert_eq!(found["data"]["data"]["total_matches"], 1, "{found}");
    assert_eq!(std::fs::read(record).unwrap(), original);
}

#[tokio::test]
async fn web_execution_ports_reject_injected_input_and_caller_native_evidence() {
    let fixture = Fixture::new();
    for command in [
        json!({"action":"execution_launch", "manager_id":"manager", "ready":true}),
        json!({"action":"execution_prepare", "manager_id":"manager", "request_id":"request", "ticket":"ticket", "input":"caller input"}),
        json!({"action":"execution_preview", "manager_id":"manager", "catalog_ticket":"ticket", "request":{"task_id":"task", "task_revision":1, "expected_configuration_revision":0, "expected_ledger_revision":0, "agent":"ClaudeCode", "consumed":true}}),
    ] {
        let (status, _) = fixture.command(command).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    assert!(!fixture.root.path().join("registry").exists());
}

#[tokio::test]
async fn web_claude_tasks_prepare_interactive_sessions_and_replay_without_launching() {
    web_interactive_task_preparation("ClaudeCode", 3).await;
}

#[tokio::test]
async fn web_codex_tasks_prepare_interactive_sessions_and_replay_without_launching() {
    web_interactive_task_preparation("Codex", 4).await;
}

async fn web_interactive_task_preparation(agent: &str, protocol: u32) {
    let fixture = Fixture::new();
    let project = fixture.root.path().join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(fixture.root.path().join("projects.toml"), format!(
        "version=2\n[[project]]\nid='web-project'\nname='Web project'\ntarget='local'\npath={}\n",
        serde_json::to_string(&project).unwrap(),
    )).unwrap();
    let manager = fixture.create().await;
    let (status, plan) = fixture.command(goal_plan(&manager, 0)).await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    let id = ManagerId::new(manager.clone()).unwrap();
    let saved = fixture.host.api.store.load(&id).unwrap();
    let (_, boot) = fixture.command(json!({"action":"bootstrap"})).await;
    let (status, preview) = fixture.command(json!({
        "action":"execution_preview", "manager_id":manager, "catalog_ticket":boot["data"]["catalog_ticket"],
        "request":{ "transport":"native_command", "agent":agent, "task_id":"web-task", "task_revision":1,
            "expected_configuration_revision":saved.revision(), "expected_ledger_revision":saved.ledger().revision() }
    })).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["data"]["transport"], "interactive");
    let (status, prepared) = fixture
        .command(json!({
            "action":"execution_prepare", "manager_id":manager,
            "request_id":preview["data"]["request_id"], "ticket":preview["data"]["ticket"]
        }))
        .await;
    assert_eq!(status, StatusCode::OK, "{prepared}");
    // Only a historical request reaches execution_run here: this test cannot
    // contact a real desktop host or start an Agent in the user's environment.
    let (status, replayed) = fixture
        .command(json!({
            "action":"execution_run", "manager_id":manager,
            "request_id":preview["data"]["request_id"], "ticket":preview["data"]["ticket"]
        }))
        .await;
    assert_eq!(status, StatusCode::OK, "{replayed}");
    assert_eq!(replayed["data"]["historical"], true);
    assert_eq!(replayed["data"]["launch_requested"], false);
    let saved = fixture.host.api.store.load(&id).unwrap();
    assert_eq!(saved.local_native_launch_attempts(), 0);
    let run = saved.ledger().runs().values().next().unwrap();
    assert_eq!(run.worker_protocol.as_ref().unwrap().version, protocol);
    assert!(run.input.contains("Implement login"));
}
