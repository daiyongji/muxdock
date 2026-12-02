//! Transactional, comment-preserving storage for `projects.toml`.

use std::collections::HashSet;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use muxdock_core::project_catalog::{
    CatalogError, CatalogSource, ProjectCatalog, ProjectSpec, ProjectTargetSpec, SshConnectionSpec,
    SshHostSpec, parse_catalog,
};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};

#[derive(Debug, Clone)]
pub struct CatalogSnapshot {
    pub catalog: ProjectCatalog,
    original: Vec<u8>,
}

#[derive(Debug, Clone)]
pub enum CatalogMutation {
    AddHost(SshHostSpec),
    UpdateHost(SshHostSpec),
    RemoveHost { id: String, cascade: bool },
    AddProject(ProjectSpec),
    UpdateProject(ProjectSpec),
    RemoveProject { id: String },
    Batch(Vec<Self>),
}

#[derive(Debug, Clone)]
pub struct CatalogCommit {
    pub catalog: ProjectCatalog,
    pub upgraded_from_v1: bool,
}

#[derive(Debug)]
pub enum CatalogStoreError {
    Io(String),
    Backup(String),
    Malformed(String),
    Conflict,
    NotFound { kind: &'static str, id: String },
    AlreadyExists { kind: &'static str, id: String },
    HostHasProjects { id: String, count: usize },
    Catalog(CatalogError),
}

impl fmt::Display for CatalogStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(message) => write!(f, "Could not write projects.toml: {message}"),
            Self::Backup(message) => write!(f, "Could not back up projects.toml: {message}"),
            Self::Malformed(message) => write!(f, "Existing projects.toml is malformed: {message}"),
            Self::Conflict => write!(f, "projects.toml changed on disk; reload before saving"),
            Self::NotFound { kind, id } => write!(f, "{kind} '{id}' no longer exists"),
            Self::AlreadyExists { kind, id } => write!(f, "{kind} '{id}' already exists"),
            Self::HostHasProjects { id, count } => write!(
                f,
                "SSH host '{id}' still contains {count} project(s); confirm cascade removal"
            ),
            Self::Catalog(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for CatalogStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Catalog(error) => Some(error),
            _ => None,
        }
    }
}

impl From<CatalogError> for CatalogStoreError {
    fn from(value: CatalogError) -> Self {
        Self::Catalog(value)
    }
}

#[derive(Debug, Clone)]
pub struct FileProjectCatalog {
    path: PathBuf,
}

impl FileProjectCatalog {
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<CatalogSnapshot, CatalogStoreError> {
        let original = read_or_empty(&self.path)?;
        let text = std::str::from_utf8(&original)
            .map_err(|error| CatalogStoreError::Malformed(error.to_string()))?;
        let catalog = parse_catalog(text)?;
        Ok(CatalogSnapshot { catalog, original })
    }

    pub fn mutate(
        &self,
        snapshot: &CatalogSnapshot,
        mutation: CatalogMutation,
    ) -> Result<CatalogCommit, CatalogStoreError> {
        let current = read_or_empty(&self.path)?;
        if current != snapshot.original {
            return Err(CatalogStoreError::Conflict);
        }

        let current_text = std::str::from_utf8(&current)
            .map_err(|error| CatalogStoreError::Malformed(error.to_string()))?;
        let mut catalog = parse_catalog(current_text)?;
        let upgraded_from_v1 = catalog.source == CatalogSource::V1Projected;
        let mut doc = if current_text.trim().is_empty() {
            DocumentMut::new()
        } else {
            current_text
                .parse::<DocumentMut>()
                .map_err(|error| CatalogStoreError::Malformed(error.to_string()))?
        };

        if upgraded_from_v1 {
            seed_v1_document(&mut doc, &catalog)?;
        }
        apply_mutation(&mut catalog, mutation)?;
        catalog.source = CatalogSource::V2;
        catalog.validate()?;
        sync_document(&mut doc, &catalog)?;

        let rendered = doc.to_string();
        let reparsed = parse_catalog(&rendered)?;
        if reparsed.projects != catalog.projects || reparsed.ssh_hosts != catalog.ssh_hosts {
            return Err(CatalogStoreError::Malformed(
                "rendered catalog did not round-trip".to_string(),
            ));
        }

        ensure_parent(&self.path)?;
        if upgraded_from_v1 && !current.is_empty() {
            write_v1_backup(&self.path, &current)?;
        }
        write_atomic(&self.path, rendered.as_bytes())?;

        Ok(CatalogCommit {
            catalog: reparsed,
            upgraded_from_v1,
        })
    }
}

fn apply_mutation(
    catalog: &mut ProjectCatalog,
    mutation: CatalogMutation,
) -> Result<(), CatalogStoreError> {
    match mutation {
        CatalogMutation::AddHost(host) => {
            if catalog.ssh_hosts.iter().any(|entry| entry.id == host.id) {
                return Err(CatalogStoreError::AlreadyExists {
                    kind: "SSH host",
                    id: host.id,
                });
            }
            catalog.ssh_hosts.push(host);
        }
        CatalogMutation::UpdateHost(host) => {
            let Some(existing) = catalog
                .ssh_hosts
                .iter_mut()
                .find(|entry| entry.id == host.id)
            else {
                return Err(CatalogStoreError::NotFound {
                    kind: "SSH host",
                    id: host.id,
                });
            };
            *existing = host;
        }
        CatalogMutation::RemoveHost { id, cascade } => {
            if !catalog.ssh_hosts.iter().any(|host| host.id == id) {
                return Err(CatalogStoreError::NotFound {
                    kind: "SSH host",
                    id,
                });
            }
            let child_count = catalog
                .projects
                .iter()
                .filter(|project| {
                    matches!(&project.target, ProjectTargetSpec::Ssh { host_id } if host_id == &id)
                })
                .count();
            if child_count > 0 && !cascade {
                return Err(CatalogStoreError::HostHasProjects {
                    id,
                    count: child_count,
                });
            }
            catalog.ssh_hosts.retain(|host| host.id != id);
            if cascade {
                catalog.projects.retain(|project| {
                    !matches!(&project.target, ProjectTargetSpec::Ssh { host_id } if host_id == &id)
                });
            }
        }
        CatalogMutation::AddProject(project) => {
            if catalog.projects.iter().any(|entry| entry.id == project.id) {
                return Err(CatalogStoreError::AlreadyExists {
                    kind: "project",
                    id: project.id,
                });
            }
            catalog.projects.push(project);
        }
        CatalogMutation::UpdateProject(project) => {
            let Some(existing) = catalog
                .projects
                .iter_mut()
                .find(|entry| entry.id == project.id)
            else {
                return Err(CatalogStoreError::NotFound {
                    kind: "project",
                    id: project.id,
                });
            };
            *existing = project;
        }
        CatalogMutation::RemoveProject { id } => {
            let before = catalog.projects.len();
            catalog.projects.retain(|project| project.id != id);
            if catalog.projects.len() == before {
                return Err(CatalogStoreError::NotFound {
                    kind: "project",
                    id,
                });
            }
        }
        CatalogMutation::Batch(mutations) => {
            for mutation in mutations {
                apply_mutation(catalog, mutation)?;
            }
        }
    }
    Ok(())
}

fn seed_v1_document(
    doc: &mut DocumentMut,
    catalog: &ProjectCatalog,
) -> Result<(), CatalogStoreError> {
    let projects = array_mut(doc, "project")?;
    for index in (0..projects.len()).rev() {
        let projected_id = format!("project-v1-{:04}", index + 1);
        let Some(project) = catalog
            .projects
            .iter()
            .find(|project| project.id == projected_id)
        else {
            // v1 allowed redundant target/path rows. The pure projection keeps
            // the first; remove later tables while their original bytes remain
            // protected by the pre-migration backup.
            projects.remove(index);
            continue;
        };
        let table = projects.get_mut(index).ok_or_else(|| {
            CatalogStoreError::Malformed("legacy project disappeared during migration".into())
        })?;
        table.insert("id", value(project.id.as_str()));
        if let ProjectTargetSpec::Ssh { host_id } = &project.target {
            table.remove("host");
            table.remove("user");
            table.remove("port");
            table.insert("host_id", value(host_id.as_str()));
        }
    }
    let mut hosts = ArrayOfTables::new();
    for host in &catalog.ssh_hosts {
        hosts.push(host_table(host));
    }
    doc.as_table_mut()
        .insert("ssh_host", Item::ArrayOfTables(hosts));
    Ok(())
}

fn sync_document(doc: &mut DocumentMut, catalog: &ProjectCatalog) -> Result<(), CatalogStoreError> {
    doc.as_table_mut()
        .insert("version", value(i64::from(catalog.version)));

    let hosts = array_mut(doc, "ssh_host")?;
    sync_tables(
        hosts,
        catalog
            .ssh_hosts
            .iter()
            .map(|host| (host.id.as_str(), host)),
        update_host_table,
    );

    let projects = array_mut(doc, "project")?;
    sync_tables(
        projects,
        catalog
            .projects
            .iter()
            .map(|project| (project.id.as_str(), project)),
        update_project_table,
    );
    Ok(())
}

fn sync_tables<'a, T: 'a>(
    tables: &mut ArrayOfTables,
    desired: impl Iterator<Item = (&'a str, &'a T)>,
    update: fn(&mut Table, &T),
) {
    let desired: Vec<(&str, &T)> = desired.collect();
    let ids: HashSet<&str> = desired.iter().map(|(id, _)| *id).collect();
    for index in (0..tables.len()).rev() {
        let keep = tables
            .get(index)
            .and_then(|table| table.get("id"))
            .and_then(Item::as_str)
            .is_some_and(|id| ids.contains(id));
        if !keep {
            tables.remove(index);
        }
    }
    for (id, item) in desired {
        if let Some(table) = tables.iter_mut().find(|table| {
            table
                .get("id")
                .and_then(Item::as_str)
                .is_some_and(|existing| existing == id)
        }) {
            update(table, item);
        } else {
            let mut table = Table::new();
            update(&mut table, item);
            tables.push(table);
        }
    }
}

fn update_host_table(table: &mut Table, host: &SshHostSpec) {
    table.insert("id", value(host.id.as_str()));
    table.insert("name", value(host.name.as_str()));
    table.remove("ssh_alias");
    table.remove("hostname");
    table.remove("user");
    table.remove("port");
    match &host.connection {
        SshConnectionSpec::ConfigAlias { alias, port } => {
            table.insert("ssh_alias", value(alias.as_str()));
            if let Some(port) = port {
                table.insert("port", value(i64::from(*port)));
            }
        }
        SshConnectionSpec::Manual {
            hostname,
            user,
            port,
        } => {
            table.insert("hostname", value(hostname.as_str()));
            table.insert("user", value(user.as_str()));
            if let Some(port) = port {
                table.insert("port", value(i64::from(*port)));
            }
        }
    }
}

fn host_table(host: &SshHostSpec) -> Table {
    let mut table = Table::new();
    update_host_table(&mut table, host);
    table
}

fn update_project_table(table: &mut Table, project: &ProjectSpec) {
    table.insert("id", value(project.id.as_str()));
    table.insert("name", value(project.name.as_str()));
    table.insert("path", value(project.path.as_str()));
    table.remove("distro");
    table.remove("host_id");
    table.remove("host");
    table.remove("user");
    table.remove("port");
    match &project.target {
        ProjectTargetSpec::Local => {
            table.insert("target", value("local"));
        }
        ProjectTargetSpec::Wsl { distro } => {
            table.insert("target", value("wsl"));
            table.insert("distro", value(distro.as_str()));
        }
        ProjectTargetSpec::Ssh { host_id } => {
            table.insert("target", value("ssh"));
            table.insert("host_id", value(host_id.as_str()));
        }
    }
}

fn array_mut<'a>(
    doc: &'a mut DocumentMut,
    key: &str,
) -> Result<&'a mut ArrayOfTables, CatalogStoreError> {
    if !doc.as_table().contains_key(key) {
        doc.as_table_mut()
            .insert(key, Item::ArrayOfTables(ArrayOfTables::new()));
    }
    doc.as_table_mut()
        .get_mut(key)
        .and_then(Item::as_array_of_tables_mut)
        .ok_or_else(|| CatalogStoreError::Malformed(format!("'{key}' must be an array of tables")))
}

fn read_or_empty(path: &Path) -> Result<Vec<u8>, CatalogStoreError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(CatalogStoreError::Io(error.to_string())),
    }
}

fn ensure_parent(path: &Path) -> Result<(), CatalogStoreError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| CatalogStoreError::Io(error.to_string()))?;
    }
    Ok(())
}

fn backup_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("projects.toml");
    path.with_file_name(format!("{name}.v1.bak"))
}

fn write_v1_backup(path: &Path, bytes: &[u8]) -> Result<(), CatalogStoreError> {
    let backup = backup_path(path);
    if backup.exists() {
        if backup.is_file() {
            return Ok(());
        }
        return Err(CatalogStoreError::Backup(format!(
            "{} exists but is not a file",
            backup.display()
        )));
    }
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&backup)
        .map_err(|error| CatalogStoreError::Backup(error.to_string()))?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| CatalogStoreError::Backup(error.to_string()))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), CatalogStoreError> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("projects.toml");
    let tmp = path.with_file_name(format!("{name}.tmp"));
    {
        let mut file =
            File::create(&tmp).map_err(|error| CatalogStoreError::Io(error.to_string()))?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|error| CatalogStoreError::Io(error.to_string()))?;
    }
    std::fs::rename(&tmp, path).map_err(|error| CatalogStoreError::Io(error.to_string()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use muxdock_core::project_catalog::{SshConnectionSpec, generate_catalog_id};

    fn temp_path(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "muxdock-project-catalog-{tag}-{}",
            generate_catalog_id("test")
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("projects.toml")
    }

    fn host(id: &str) -> SshHostSpec {
        SshHostSpec {
            id: id.into(),
            name: id.into(),
            connection: SshConnectionSpec::ConfigAlias {
                alias: id.into(),
                port: None,
            },
        }
    }

    fn project(id: &str, target: ProjectTargetSpec, path: &str) -> ProjectSpec {
        ProjectSpec {
            id: id.into(),
            name: id.into(),
            path: path.into(),
            target,
        }
    }

    fn empty_store(tag: &str) -> (FileProjectCatalog, CatalogSnapshot) {
        let store = FileProjectCatalog::new(temp_path(tag));
        let snapshot = store.load().unwrap();
        (store, snapshot)
    }

    #[test]
    fn add_host_and_project_round_trip() {
        let (store, snapshot) = empty_store("add");
        let commit = store
            .mutate(
                &snapshot,
                CatalogMutation::Batch(vec![
                    CatalogMutation::AddHost(host("nova")),
                    CatalogMutation::AddProject(project(
                        "app",
                        ProjectTargetSpec::Ssh {
                            host_id: "nova".into(),
                        },
                        "/git/app",
                    )),
                ]),
            )
            .unwrap();
        assert_eq!(commit.catalog.ssh_hosts.len(), 1);
        assert_eq!(store.load().unwrap().catalog.projects.len(), 1);
    }

    #[test]
    fn update_host_keeps_id_and_children() {
        let (store, snapshot) = empty_store("update-host");
        let first = store
            .mutate(
                &snapshot,
                CatalogMutation::Batch(vec![
                    CatalogMutation::AddHost(host("nova")),
                    CatalogMutation::AddProject(project(
                        "app",
                        ProjectTargetSpec::Ssh {
                            host_id: "nova".into(),
                        },
                        "/git/app",
                    )),
                ]),
            )
            .unwrap();
        let mut changed = host("nova");
        changed.name = "renamed".into();
        let second = store
            .mutate(&store.load().unwrap(), CatalogMutation::UpdateHost(changed))
            .unwrap();
        assert_eq!(second.catalog.ssh_hosts[0].id, "nova");
        assert_eq!(second.catalog.projects, first.catalog.projects);
    }

    #[test]
    fn remove_empty_host_succeeds() {
        let (store, snapshot) = empty_store("remove-empty");
        store
            .mutate(&snapshot, CatalogMutation::AddHost(host("nova")))
            .unwrap();
        let commit = store
            .mutate(
                &store.load().unwrap(),
                CatalogMutation::RemoveHost {
                    id: "nova".into(),
                    cascade: false,
                },
            )
            .unwrap();
        assert!(commit.catalog.ssh_hosts.is_empty());
    }

    #[test]
    fn remove_nonempty_host_without_cascade_rejects() {
        let (store, snapshot) = empty_store("remove-reject");
        store
            .mutate(
                &snapshot,
                CatalogMutation::Batch(vec![
                    CatalogMutation::AddHost(host("nova")),
                    CatalogMutation::AddProject(project(
                        "app",
                        ProjectTargetSpec::Ssh {
                            host_id: "nova".into(),
                        },
                        "/git/app",
                    )),
                ]),
            )
            .unwrap();
        let snapshot = store.load().unwrap();
        let error = store
            .mutate(
                &snapshot,
                CatalogMutation::RemoveHost {
                    id: "nova".into(),
                    cascade: false,
                },
            )
            .unwrap_err();
        assert!(matches!(
            error,
            CatalogStoreError::HostHasProjects { count: 1, .. }
        ));
        assert_eq!(store.load().unwrap().catalog.projects.len(), 1);
    }

    #[test]
    fn remove_nonempty_host_with_cascade_removes_exact_children() {
        let (store, snapshot) = empty_store("remove-cascade");
        store
            .mutate(
                &snapshot,
                CatalogMutation::Batch(vec![
                    CatalogMutation::AddHost(host("nova")),
                    CatalogMutation::AddHost(host("other")),
                    CatalogMutation::AddProject(project(
                        "app",
                        ProjectTargetSpec::Ssh {
                            host_id: "nova".into(),
                        },
                        "/git/app",
                    )),
                    CatalogMutation::AddProject(project(
                        "keep",
                        ProjectTargetSpec::Ssh {
                            host_id: "other".into(),
                        },
                        "/git/app",
                    )),
                ]),
            )
            .unwrap();
        let commit = store
            .mutate(
                &store.load().unwrap(),
                CatalogMutation::RemoveHost {
                    id: "nova".into(),
                    cascade: true,
                },
            )
            .unwrap();
        assert_eq!(commit.catalog.projects.len(), 1);
        assert_eq!(commit.catalog.projects[0].id, "keep");
    }

    #[test]
    fn update_project_rejects_duplicate_location() {
        let (store, snapshot) = empty_store("duplicate");
        store
            .mutate(
                &snapshot,
                CatalogMutation::Batch(vec![
                    CatalogMutation::AddProject(project(
                        "one",
                        ProjectTargetSpec::Local,
                        "D:\\one",
                    )),
                    CatalogMutation::AddProject(project(
                        "two",
                        ProjectTargetSpec::Local,
                        "D:\\two",
                    )),
                ]),
            )
            .unwrap();
        let error = store
            .mutate(
                &store.load().unwrap(),
                CatalogMutation::UpdateProject(project("two", ProjectTargetSpec::Local, "d:/ONE/")),
            )
            .unwrap_err();
        assert!(matches!(
            error,
            CatalogStoreError::Catalog(CatalogError::DuplicateLocation { .. })
        ));
    }

    #[test]
    fn generated_id_collision_rejects_the_whole_batch() {
        let (store, snapshot) = empty_store("id-collision");
        let error = store
            .mutate(
                &snapshot,
                CatalogMutation::Batch(vec![
                    CatalogMutation::AddProject(project(
                        "same",
                        ProjectTargetSpec::Local,
                        "D:\\one",
                    )),
                    CatalogMutation::AddProject(project(
                        "same",
                        ProjectTargetSpec::Local,
                        "D:\\two",
                    )),
                ]),
            )
            .unwrap_err();
        assert!(matches!(
            error,
            CatalogStoreError::AlreadyExists {
                kind: "project",
                ..
            }
        ));
        assert!(store.load().unwrap().catalog.projects.is_empty());
    }

    #[test]
    fn malformed_file_is_never_overwritten() {
        let path = temp_path("malformed");
        std::fs::write(&path, "this is = not [[valid]").unwrap();
        let before = std::fs::read(&path).unwrap();
        let store = FileProjectCatalog::new(path.clone());
        assert!(store.load().is_err());
        assert_eq!(std::fs::read(path).unwrap(), before);
    }

    #[test]
    fn external_edit_conflict_is_never_overwritten() {
        let (store, snapshot) = empty_store("conflict");
        std::fs::write(store.path(), "# external edit\n").unwrap();
        let error = store
            .mutate(
                &snapshot,
                CatalogMutation::AddProject(project("app", ProjectTargetSpec::Local, "D:\\app")),
            )
            .unwrap_err();
        assert!(matches!(error, CatalogStoreError::Conflict));
        assert_eq!(
            std::fs::read_to_string(store.path()).unwrap(),
            "# external edit\n"
        );
    }

    #[test]
    fn first_v1_mutation_creates_backup_before_commit() {
        let path = temp_path("v1-backup");
        let v1 =
            "# keep me\n[[project]]\nname = \"app\"\npath = \"D:\\\\app\"\ntarget = \"local\"\n";
        std::fs::write(&path, v1).unwrap();
        let store = FileProjectCatalog::new(path.clone());
        let commit = store
            .mutate(
                &store.load().unwrap(),
                CatalogMutation::AddProject(project("two", ProjectTargetSpec::Local, "D:\\two")),
            )
            .unwrap();
        assert!(commit.upgraded_from_v1);
        assert_eq!(std::fs::read_to_string(backup_path(&path)).unwrap(), v1);
        assert_eq!(store.load().unwrap().catalog.source, CatalogSource::V2);
    }

    #[test]
    fn v1_duplicate_location_is_deduped_during_first_mutation() {
        let path = temp_path("v1-duplicate-location");
        let v1 = "[[project]]\nname = \"first\"\npath = \"D:\\\\app\"\ntarget = \"local\"\n\n[[project]]\nname = \"duplicate\"\npath = \"d:/APP/\"\ntarget = \"local\"\n";
        std::fs::write(&path, v1).unwrap();
        let store = FileProjectCatalog::new(path.clone());
        let commit = store
            .mutate(
                &store.load().unwrap(),
                CatalogMutation::AddHost(host("nova")),
            )
            .unwrap();
        assert!(commit.upgraded_from_v1);
        assert_eq!(commit.catalog.projects.len(), 1);
        assert_eq!(commit.catalog.projects[0].name, "first");
        assert_eq!(std::fs::read_to_string(backup_path(&path)).unwrap(), v1);
        assert_eq!(store.load().unwrap().catalog.projects.len(), 1);
    }

    #[test]
    fn existing_backup_is_not_overwritten() {
        let path = temp_path("existing-backup");
        std::fs::write(
            &path,
            "[[project]]\nname = \"app\"\npath = \"D:\\\\app\"\ntarget = \"local\"\n",
        )
        .unwrap();
        std::fs::write(backup_path(&path), "original backup").unwrap();
        let store = FileProjectCatalog::new(path.clone());
        store
            .mutate(
                &store.load().unwrap(),
                CatalogMutation::AddProject(project("two", ProjectTargetSpec::Local, "D:\\two")),
            )
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(backup_path(&path)).unwrap(),
            "original backup"
        );
    }

    #[test]
    fn backup_failure_aborts_original_write() {
        let path = temp_path("backup-failure");
        let v1 = "[[project]]\nname = \"app\"\npath = \"D:\\\\app\"\ntarget = \"local\"\n";
        std::fs::write(&path, v1).unwrap();
        std::fs::create_dir(backup_path(&path)).unwrap();
        let store = FileProjectCatalog::new(path.clone());
        let error = store
            .mutate(
                &store.load().unwrap(),
                CatalogMutation::AddProject(project("two", ProjectTargetSpec::Local, "D:\\two")),
            )
            .unwrap_err();
        assert!(matches!(error, CatalogStoreError::Backup(_)));
        assert_eq!(std::fs::read_to_string(path).unwrap(), v1);
    }

    #[test]
    fn v1_comments_and_unrelated_order_survive_upgrade() {
        let path = temp_path("comments");
        let v1 = "# header\nowner = \"me\"\n\n# project comment\n[[project]]\nname = \"app\"\npath = \"D:\\\\app\"\ntarget = \"local\"\n";
        std::fs::write(&path, v1).unwrap();
        let store = FileProjectCatalog::new(path.clone());
        store
            .mutate(
                &store.load().unwrap(),
                CatalogMutation::AddProject(project("two", ProjectTargetSpec::Local, "D:\\two")),
            )
            .unwrap();
        let after = std::fs::read_to_string(path).unwrap();
        assert!(after.contains("# header"));
        assert!(after.contains("owner = \"me\""));
        assert!(after.contains("# project comment"));
        assert!(after.find("owner").unwrap() < after.find("project comment").unwrap());
    }

    #[test]
    fn second_v2_mutation_does_not_create_another_backup() {
        let path = temp_path("one-backup");
        std::fs::write(
            &path,
            "[[project]]\nname = \"app\"\npath = \"D:\\\\app\"\ntarget = \"local\"\n",
        )
        .unwrap();
        let store = FileProjectCatalog::new(path.clone());
        store
            .mutate(
                &store.load().unwrap(),
                CatalogMutation::AddProject(project("two", ProjectTargetSpec::Local, "D:\\two")),
            )
            .unwrap();
        let backup = std::fs::read(backup_path(&path)).unwrap();
        store
            .mutate(
                &store.load().unwrap(),
                CatalogMutation::AddProject(project(
                    "three",
                    ProjectTargetSpec::Local,
                    "D:\\three",
                )),
            )
            .unwrap();
        assert_eq!(std::fs::read(backup_path(&path)).unwrap(), backup);
    }

    #[test]
    fn failed_atomic_write_leaves_original_parseable() {
        let (store, snapshot) = empty_store("atomic-failure");
        store
            .mutate(
                &snapshot,
                CatalogMutation::AddProject(project("one", ProjectTargetSpec::Local, "D:\\one")),
            )
            .unwrap();
        let before = std::fs::read_to_string(store.path()).unwrap();
        let tmp = store.path().with_file_name("projects.toml.tmp");
        std::fs::create_dir(&tmp).unwrap();

        let error = store
            .mutate(
                &store.load().unwrap(),
                CatalogMutation::AddProject(project("two", ProjectTargetSpec::Local, "D:\\two")),
            )
            .unwrap_err();
        assert!(matches!(error, CatalogStoreError::Io(_)));
        let after = std::fs::read_to_string(store.path()).unwrap();
        assert_eq!(after, before);
        assert!(parse_catalog(&after).is_ok());
    }
}
