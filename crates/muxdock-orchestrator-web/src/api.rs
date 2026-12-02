//! Narrow host operations reuse the original storage and revision checks.
use muxdock_core::project_catalog::generate_catalog_id;
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use muxdock_core::manager::{Agent, RunRef};
use muxdock_core::manager_workspace::{CreationProject, ManagerId, ManagerSettings};
use muxdock_platform::manager_decisions::{ManagerDecisions, ResolveRequest};
use muxdock_platform::manager_execution::{
    ConfirmStoppedRequest, ExecutionPreviewRequest, ExecutionTransport, ManagerExecution,
    PreparedExecution, RetirePreparationRequest,
};
use muxdock_platform::manager_planning::{ManagerPlanning, PlanRequest};
use muxdock_platform::manager_project_context::{self, PreparedContextImport};
use muxdock_platform::manager_read::{ManagerReader, ReadQuery};
use muxdock_platform::manager_requests::{ManagerRequests, OutboxRequest};
use muxdock_platform::manager_setup::{self, PreparedCreateIntent, VerifiedProjectCatalog};
use muxdock_platform::manager_workspace_store::{FileManagerWorkspaces, ManagerSummary};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub struct Api {
    pub store: FileManagerWorkspaces,
    pub fixed_manager: Option<ManagerId>,
    catalog: Option<PathBuf>,
    context_previews: Mutex<VecDeque<Arc<PreparedContextImport>>>,
    execution_previews: Mutex<VecDeque<Arc<PreparedExecution>>>,
    // Tickets are frozen server-side and retained for retries during this host's
    // lifetime. A restart cannot recreate a missing ticket or authorize a retry.
    creations: Mutex<BTreeMap<String, PreparedCreateIntent>>,
    catalogs: Mutex<VecDeque<(String, VerifiedProjectCatalog)>>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    ExecutionRun {
        manager_id: ManagerId,
        request_id: String,
        ticket: String,
    },
    ExecutionLog {
        manager_id: ManagerId,
        run: RunRef,
    },
    ExecutionPreview {
        manager_id: ManagerId,
        request: ExecutionPreviewRequest,
        catalog_ticket: String,
    },
    ExecutionPrepare {
        manager_id: ManagerId,
        request_id: String,
        ticket: String,
    },
    ExecutionRetire {
        manager_id: ManagerId,
        request: RetirePreparationRequest,
    },
    ExecutionConfirmStopped {
        manager_id: ManagerId,
        request: ConfirmStoppedRequest,
    },
    ExecutionCollect {
        manager_id: ManagerId,
        run: RunRef,
    },
    ContextDiscover {
        manager_id: ManagerId,
        project_id: String,
        expected_configuration_revision: u64,
        catalog_ticket: String,
        additional_roots: Option<Vec<PathBuf>>,
        include_project_sources: Option<bool>,
    },
    ContextImport {
        manager_id: ManagerId,
        project_id: String,
        request_id: String,
        expected_context_revision: u64,
        ticket: String,
        source_ids: Vec<String>,
    },
    Bootstrap {},
    Read {
        manager_id: ManagerId,
        query: ReadQuery,
    },
    PrepareCreate {
        name: String,
        directory: PathBuf,
        agent: Agent,
        project_ids: Vec<String>,
        catalog_ticket: Option<String>,
    },
    Create {
        ticket: String,
    },
    AddProjects {
        manager_id: ManagerId,
        expected_configuration_revision: u64,
        project_ids: Vec<String>,
        catalog_ticket: String,
    },
    Plan {
        manager_id: ManagerId,
        request: PlanRequest,
    },
    Resolve {
        manager_id: ManagerId,
        request: ResolveRequest,
    },
    Request {
        manager_id: ManagerId,
        request: OutboxRequest,
    },
    Snapshot {
        manager_id: ManagerId,
        expected_configuration_revision: u64,
        expected_ledger_revision: u64,
    },
}

#[derive(Debug)]
pub struct Error(pub &'static str);
type Result<T> = std::result::Result<T, Error>;

impl Api {
    pub fn new(
        store: FileManagerWorkspaces,
        fixed_manager: Option<ManagerId>,
        catalog: Option<PathBuf>,
    ) -> Self {
        Self {
            store,
            fixed_manager,
            catalog,
            context_previews: Mutex::new(VecDeque::new()),
            execution_previews: Mutex::new(VecDeque::new()),
            creations: Mutex::new(BTreeMap::new()),
            catalogs: Mutex::new(VecDeque::new()),
        }
    }

    pub fn execute(&self, command: Command) -> Result<Value> {
        match command {
            Command::ExecutionRun {
                manager_id,
                request_id,
                ticket,
            } => self.run_execution(&manager_id, &request_id, &ticket),
            Command::ExecutionLog { manager_id, run } => {
                self.check_scope(&manager_id)?;
                let mut log = muxdock_platform::manager_native_command::read_log(
                    &self.store,
                    &manager_id,
                    &run,
                )
                .map_err(|_| Error("unavailable"))?;
                let truncated = log.len() > 512 * 1024;
                if truncated {
                    let mut start = log.len() - 512 * 1024;
                    while !log.is_char_boundary(start) {
                        start += 1;
                    }
                    log = log[start..].to_owned();
                }
                Ok(json!({"text":log,"truncated":truncated}))
            }
            Command::ExecutionPreview {
                manager_id,
                request,
                catalog_ticket,
            } => self.preview_execution(&manager_id, request, &catalog_ticket),
            Command::ExecutionPrepare {
                manager_id,
                request_id,
                ticket,
            } => self.prepare_execution(&manager_id, &request_id, &ticket),
            Command::ExecutionRetire {
                manager_id,
                request,
            } => {
                self.check_scope(&manager_id)?;
                value(
                    ManagerExecution::new(&self.store, manager_id)
                        .map_err(|e| Error(e.code()))?
                        .retire(request)
                        .map_err(|e| Error(e.code()))?,
                )
            }
            Command::ExecutionConfirmStopped {
                manager_id,
                request,
            } => {
                self.check_scope(&manager_id)?;
                value(
                    ManagerExecution::new(&self.store, manager_id)
                        .map_err(|e| Error(e.code()))?
                        .confirm_stopped(request)
                        .map_err(|e| Error(e.code()))?,
                )
            }
            Command::ExecutionCollect { manager_id, run } => {
                self.check_scope(&manager_id)?;
                value(
                    ManagerExecution::new(&self.store, manager_id)
                        .map_err(|e| Error(e.code()))?
                        .collect(&run)
                        .map_err(|e| Error(e.code()))?,
                )
            }
            Command::ContextDiscover {
                manager_id,
                project_id,
                expected_configuration_revision,
                catalog_ticket,
                additional_roots,
                include_project_sources,
            } => self.discover_context(
                &manager_id,
                &project_id,
                expected_configuration_revision,
                &catalog_ticket,
                additional_roots,
                include_project_sources,
            ),
            Command::ContextImport {
                manager_id,
                project_id,
                request_id,
                expected_context_revision,
                ticket,
                source_ids,
            } => self.import_context(
                &manager_id,
                &project_id,
                &request_id,
                expected_context_revision,
                &ticket,
                &source_ids,
            ),
            command => self.execute_saved(command),
        }
    }

    fn execute_saved(&self, command: Command) -> Result<Value> {
        match command {
            Command::ExecutionRun { .. }
            | Command::ExecutionLog { .. }
            | Command::ExecutionPreview { .. }
            | Command::ExecutionPrepare { .. }
            | Command::ExecutionRetire { .. }
            | Command::ExecutionConfirmStopped { .. }
            | Command::ExecutionCollect { .. }
            | Command::ContextDiscover { .. }
            | Command::ContextImport { .. } => Err(Error("context_invalid_request")),
            Command::Bootstrap {} => self.bootstrap(),
            Command::Read { manager_id, query } => self.read_saved(manager_id, query),
            Command::PrepareCreate {
                name,
                directory,
                agent,
                project_ids,
                catalog_ticket,
            } => self.prepare(
                name,
                directory,
                agent,
                project_ids,
                catalog_ticket.as_deref(),
            ),
            Command::Create { ticket } => self.create(&ticket),
            Command::AddProjects {
                manager_id,
                expected_configuration_revision,
                project_ids,
                catalog_ticket,
            } => {
                self.check_scope(&manager_id)?;
                let saved = manager_setup::add_projects(
                    &self.store,
                    &manager_id,
                    expected_configuration_revision,
                    &project_ids,
                    &self.selected_catalog(&catalog_ticket)?,
                )
                .map_err(|e| Error(e.code()))?;
                Ok(json!({"configuration_revision": saved.revision(), "saved": true}))
            }
            Command::Plan {
                manager_id,
                request,
            } => {
                self.check_scope(&manager_id)?;
                value(
                    ManagerPlanning::new(&self.store, manager_id)
                        .map_err(|e| Error(e.code()))?
                        .plan(request)
                        .map_err(|e| Error(e.code()))?,
                )
            }
            Command::Resolve {
                manager_id,
                request,
            } => {
                self.check_scope(&manager_id)?;
                value(
                    ManagerDecisions::new(&self.store, manager_id)
                        .map_err(|e| Error(e.code()))?
                        .resolve(request)
                        .map_err(|e| Error(e.code()))?,
                )
            }
            Command::Request {
                manager_id,
                request,
            } => {
                self.check_scope(&manager_id)?;
                value(
                    ManagerRequests::new(&self.store, manager_id)
                        .map_err(|e| Error(e.code()))?
                        .request(request)
                        .map_err(|e| Error(e.code()))?,
                )
            }
            Command::Snapshot {
                manager_id,
                expected_configuration_revision,
                expected_ledger_revision,
            } => {
                self.check_scope(&manager_id)?;
                let saved = self
                    .store
                    .load(&manager_id)
                    .map_err(|_| Error("unavailable"))?;
                if saved.revision() != expected_configuration_revision
                    || saved.ledger().revision() != expected_ledger_revision
                {
                    return Err(Error("stale_revision"));
                }
                crate::snapshot::export(&saved)
            }
        }
    }

    fn discover_context(
        &self,
        manager_id: &ManagerId,
        project_id: &str,
        configuration: u64,
        catalog_ticket: &str,
        roots: Option<Vec<PathBuf>>,
        include_project: Option<bool>,
    ) -> Result<Value> {
        self.check_scope(manager_id)?;
        let prepared = manager_project_context::discover(
            &self.store,
            manager_id,
            project_id,
            configuration,
            &self.selected_catalog(catalog_ticket)?,
            roots,
            include_project,
        )
        .map_err(|e| Error(e.code()))?;
        let response = value(prepared.preview())?;
        let mut previews = self
            .context_previews
            .lock()
            .map_err(|_| Error("unavailable"))?;
        if previews.len() == 8 {
            previews.pop_front();
        }
        previews.push_back(Arc::new(prepared));
        drop(previews);
        Ok(response)
    }
    fn import_context(
        &self,
        manager_id: &ManagerId,
        project_id: &str,
        request_id: &str,
        revision: u64,
        ticket: &str,
        source_ids: &[String],
    ) -> Result<Value> {
        self.check_scope(manager_id)?;
        let prepared = self
            .context_previews
            .lock()
            .map_err(|_| Error("unavailable"))?
            .iter()
            .find(|p| p.preview().ticket == ticket)
            .cloned();
        value(
            manager_project_context::import(
                &self.store,
                manager_id,
                project_id,
                request_id,
                revision,
                prepared.as_deref(),
                source_ids,
            )
            .map_err(|e| Error(e.code()))?,
        )
    }

    fn read_saved(&self, manager_id: ManagerId, query: ReadQuery) -> Result<Value> {
        self.check_scope(&manager_id)?;
        value(
            ManagerReader::new(self.store.clone(), manager_id)
                .read(query)
                .map_err(|e| Error(e.code()))?,
        )
    }

    fn preview_execution(
        &self,
        id: &ManagerId,
        request: ExecutionPreviewRequest,
        catalog_ticket: &str,
    ) -> Result<Value> {
        self.check_scope(id)?;
        let prepared = Arc::new(
            ManagerExecution::new(&self.store, id.clone())
                .map_err(|e| Error(e.code()))?
                .preview(request, &self.selected_catalog(catalog_ticket)?)
                .map_err(|e| Error(e.code()))?,
        );
        let result = value(prepared.preview())?;
        let mut previews = self
            .execution_previews
            .lock()
            .map_err(|_| Error("unavailable"))?;
        if previews.len() == 8 {
            previews.pop_front();
        }
        previews.push_back(prepared);
        drop(previews);
        Ok(result)
    }
    fn prepare_execution(&self, id: &ManagerId, request_id: &str, ticket: &str) -> Result<Value> {
        self.check_scope(id)?;
        let prepared = self
            .execution_previews
            .lock()
            .map_err(|_| Error("unavailable"))?
            .iter()
            .find(|p| p.preview().ticket == ticket)
            .cloned();
        value(
            ManagerExecution::new(&self.store, id.clone())
                .map_err(|e| Error(e.code()))?
                .prepare(request_id, prepared.as_deref())
                .map_err(|e| Error(e.code()))?,
        )
    }
    fn run_execution(&self, id: &ManagerId, request_id: &str, ticket: &str) -> Result<Value> {
        self.check_scope(id)?;
        let prepared = self
            .execution_previews
            .lock()
            .map_err(|_| Error("unavailable"))?
            .iter()
            .find(|item| item.preview().ticket == ticket)
            .cloned();
        if prepared.as_ref().is_some_and(|item| {
            !matches!(
                item.preview().transport,
                ExecutionTransport::NativeCommand | ExecutionTransport::Interactive
            )
        }) {
            return Err(Error("invalid_request"));
        }
        let service =
            ManagerExecution::new(&self.store, id.clone()).map_err(|e| Error(e.code()))?;
        let result = service
            .prepare(request_id, prepared.as_deref())
            .map_err(|e| Error(e.code()))?;
        let mut response = value(&result)?;
        if result.historical {
            response["launch_requested"] = json!(false);
            return Ok(response);
        }
        let host = muxdock_platform::manager_session_host::request(
            muxdock_platform::manager_session_host::SessionHostRequest {
                manager_id: id.clone(),
                run: result.run.clone(),
                registry_root: self.store.root().to_path_buf(),
                catalog_path: self.catalog.clone(),
            },
        );
        match host {
            Ok(host) if host.accepted => {
                response["launch_requested"] = json!(true);
                response["muxdock_session_id"] = json!(host.session_id);
                if let Some(error) = host.error {
                    response["launch_error"] = json!(error);
                }
            }
            Ok(host) => {
                response["launch_requested"] = json!(false);
                response["launch_error"] = json!(
                    host.error
                        .unwrap_or_else(|| "session_host_unavailable".into())
                );
                // The desktop explicitly rejected the request before creating
                // a session. Retire this exact unattempted Run so a failed
                // automatic arrangement returns the Task to Ready. A socket
                // timeout takes the separate Err branch and remains pending,
                // because a child may already exist there.
                let expected_configuration_revision =
                    self.store.load(id).map_or_default(|saved| saved.revision());
                let _ = service.retire(RetirePreparationRequest {
                    request_id: format!("{request_id}-rejected"),
                    expected_configuration_revision,
                    expected_ledger_revision: result.ledger_revision,
                    run: result.run,
                });
            }
            Err(error) => {
                response["launch_requested"] = json!(false);
                response["launch_error"] = json!(error);
            }
        }
        Ok(response)
    }
    fn check_scope(&self, id: &ManagerId) -> Result<()> {
        if self.fixed_manager.as_ref().is_some_and(|fixed| fixed != id) {
            return Err(Error("scope_changed"));
        }
        Ok(())
    }

    fn catalog(&self) -> Result<VerifiedProjectCatalog> {
        VerifiedProjectCatalog::load(self.catalog.as_ref().ok_or(Error("catalog_unavailable"))?)
            .map_err(|e| Error(e.code()))
    }

    fn bootstrap(&self) -> Result<Value> {
        let summaries = if let Some(id) = &self.fixed_manager {
            let saved = self.store.load(id).map_err(|_| Error("unavailable"))?;
            vec![ManagerSummary {
                id: id.clone(),
                settings: saved.settings().clone(),
                revision: saved.revision(),
                project_count: saved.projects().len(),
            }]
        } else {
            self.store.list().map_err(|_| Error("unavailable"))?
        };
        if summaries.len() > 4096 {
            return Err(Error("too_large"));
        }
        let managers: Vec<_> = summaries.into_iter()
            .filter(|m| self.fixed_manager.as_ref().is_none_or(|id| id == &m.id))
            .map(|m| json!({"id": m.id, "name": m.settings.name, "agent": m.settings.agent, "directory": m.settings.workspace, "project_count": m.project_count}))
            .collect();
        let (projects, catalog_error, catalog_ticket) = match self.catalog() {
            Ok(catalog) => {
                let projects = catalog
                    .catalog()
                    .projects
                    .iter()
                    .map(|p| json!({"id": p.id, "name": p.name}))
                    .collect::<Vec<_>>();
                let ticket = generate_catalog_id("web-catalog");
                let mut catalogs = self.catalogs.lock().map_err(|_| Error("unavailable"))?;
                if catalogs.len() == 64 {
                    catalogs.pop_front();
                }
                catalogs.push_back((ticket.clone(), catalog));
                drop(catalogs);
                (projects, None, Some(ticket))
            }
            Err(error) => (Vec::new(), Some(error.0), None),
        };
        Ok(
            json!({"managers": managers, "projects": projects, "catalog_error": catalog_error,
            "catalog_ticket": catalog_ticket, "can_create": self.fixed_manager.is_none(), "native_execution_available": true, "native_execution_transport": "muxdock_session", "native_execution_agents": ["ClaudeCode", "Codex"],
            "sharing": "offline_snapshot"}),
        )
    }

    fn selected_catalog(&self, ticket: &str) -> Result<VerifiedProjectCatalog> {
        self.catalogs
            .lock()
            .map_err(|_| Error("unavailable"))?
            .iter()
            .find(|(id, _)| id == ticket)
            .map(|(_, catalog)| catalog.clone())
            .ok_or(Error("catalog_changed"))
    }

    fn prepare(
        &self,
        name: String,
        directory: PathBuf,
        agent: Agent,
        project_ids: Vec<String>,
        catalog_ticket: Option<&str>,
    ) -> Result<Value> {
        if self.fixed_manager.is_some() {
            return Err(Error("scope_changed"));
        }
        let catalog = if project_ids.is_empty() {
            None
        } else {
            Some(self.selected_catalog(catalog_ticket.ok_or(Error("catalog_changed"))?)?)
        };
        let intent = manager_setup::prepare_create(
            ManagerSettings {
                name,
                workspace: directory,
                agent,
            },
            project_ids
                .into_iter()
                .map(|project_id| CreationProject {
                    project_id,
                    agent: None,
                })
                .collect(),
            catalog.as_ref(),
        )
        .map_err(|e| Error(e.code()))?;
        let mut creations = self.creations.lock().map_err(|_| Error("unavailable"))?;
        if creations.len() >= 64 {
            return Err(Error("too_many_creations"));
        }
        let ticket = intent.request_id().to_owned();
        creations.insert(ticket.clone(), intent);
        drop(creations);
        Ok(json!({"ticket": ticket}))
    }

    fn create(&self, ticket: &str) -> Result<Value> {
        if self.fixed_manager.is_some() {
            return Err(Error("scope_changed"));
        }
        let intent = self
            .creations
            .lock()
            .map_err(|_| Error("unavailable"))?
            .get(ticket)
            .cloned()
            .ok_or(Error("creation_ticket_expired"))?;
        let result = manager_setup::create_manager_in_directory(&self.store, &intent)
            .map_err(|e| Error(e.code()))?;
        Ok(json!({"manager_id": result.manager_id, "historical": result.historical, "saved": true}))
    }
}

fn value(value: impl Serialize) -> Result<Value> {
    serde_json::to_value(value).map_err(|_| Error("unavailable"))
}
