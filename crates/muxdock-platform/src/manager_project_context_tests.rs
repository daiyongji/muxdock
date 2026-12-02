use super::*;
use crate::manager_read::{ManagerReader, ReadQuery};
use crate::manager_setup::{create_manager_in_directory, prepare_create};
use muxdock_core::manager::Agent;
use muxdock_core::manager_workspace::{CreationProject, ManagerSettings, WorkspaceChange};
use std::fs;

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;
struct Fixture {
    root: tempfile::TempDir,
    store: FileManagerWorkspaces,
    id: ManagerId,
    catalog: VerifiedProjectCatalog,
}
impl Fixture {
    fn new() -> std::result::Result<Self, Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let mut text = "version=2\n".to_owned();
        for project in ["alpha", "beta"] {
            let directory = root.path().join(project);
            fs::create_dir(&directory)?;
            fs::write(
                directory.join("MEMORY.md"),
                format!("# {project}\n{project} unique_decision\nExact UTF-8 中文🙂\n"),
            )?;
            writeln!(
                text,
                "[[project]]\nid='{project}'\nname='{project}'\ntarget='local'\npath={}",
                serde_json::to_string(&directory)?
            )?;
        }
        let path = root.path().join("projects.toml");
        fs::write(&path, text)?;
        let catalog = VerifiedProjectCatalog::load(&path)?;
        let store = FileManagerWorkspaces::at(root.path().join("registry"));
        let intent = prepare_create(
            ManagerSettings {
                name: "Context test".into(),
                workspace: root.path().join("orchestrator"),
                agent: Agent::ClaudeCode,
            },
            ["alpha", "beta"]
                .into_iter()
                .map(|id| CreationProject {
                    project_id: id.into(),
                    agent: None,
                })
                .collect(),
            Some(&catalog),
        )?;
        let id = create_manager_in_directory(&store, &intent)?.manager_id;
        Ok(Self {
            root,
            store,
            id,
            catalog,
        })
    }
    fn preview(&self, project: &str) -> Result<PreparedContextImport> {
        discover(&self.store, &self.id, project, 0, &self.catalog, None, None)
    }
    fn save(
        &self,
        project: &str,
        request: &str,
        prepared: &PreparedContextImport,
    ) -> Result<ImportOutcome> {
        let ids: Vec<_> = prepared
            .preview
            .sources
            .iter()
            .map(|s| s.source.id.clone())
            .collect();
        import(
            &self.store,
            &self.id,
            project,
            request,
            prepared.preview.context_revision,
            Some(prepared),
            &ids,
        )
    }
    fn read(
        &self,
        project: &str,
        query: ContextQuery,
    ) -> std::result::Result<Value, Box<dyn std::error::Error>> {
        Ok(ManagerReader::new(self.store.clone(), self.id.clone())
            .read(ReadQuery::ProjectContext {
                project_id: project.into(),
                query,
            })?
            .data)
    }
}

#[test]
fn context_import_two_projects_survives_reopen_without_touching_sources_or_ledger() -> TestResult {
    let f = Fixture::new()?;
    let record = f.store.read_record_path(&f.id)?;
    let original = fs::read(&record)?;
    let source = fs::read(f.root.path().join("alpha/MEMORY.md"))?;
    for project in ["alpha", "beta"] {
        let preview = f.preview(project)?;
        assert_eq!(
            f.save(project, &format!("import-{project}"), &preview)?
                .imported,
            1
        );
    }
    let reader = ManagerReader::new(FileManagerWorkspaces::at(f.store.root()), f.id.clone());
    let query = |project: &str, word: &str| ReadQuery::ProjectContext {
        project_id: project.into(),
        query: ContextQuery::Search {
            revision: 1,
            query: word.into(),
            limit: 16,
        },
    };
    assert_eq!(
        reader.read(query("alpha", "alpha"))?.data["total_matches"],
        1
    );
    assert_eq!(
        reader.read(query("beta", "alpha"))?.data["total_matches"],
        0
    );
    assert_eq!(reader.read(query("beta", "beta"))?.data["total_matches"], 1);
    assert_eq!(fs::read(record)?, original);
    assert_eq!(fs::read(f.root.path().join("alpha/MEMORY.md"))?, source);
    let saved = f.store.load(&f.id)?;
    assert!(saved.ledger().runs().is_empty());
    assert_eq!(saved.local_native_launch_attempts(), 0);
    Ok(())
}
#[test]
fn context_refresh_keeps_old_versions_and_records_deleted_sources() -> TestResult {
    let f = Fixture::new()?;
    let first = f.preview("alpha")?;
    let id = first.preview.sources[0].source.id.clone();
    f.save("alpha", "first", &first)?;
    fs::write(f.root.path().join("alpha/MEMORY.md"), "Updated decision\n")?;
    let second = f.preview("alpha")?;
    assert_eq!(second.preview.sources[0].change, "changed");
    f.save("alpha", "second", &second)?;
    let original = f.read(
        "alpha",
        ContextQuery::Source {
            revision: 1,
            source_id: id.clone(),
        },
    )?;
    assert!(
        original["content"]
            .as_str()
            .ok_or("missing content")?
            .ends_with("中文🙂\n")
    );
    assert_eq!(
        f.read(
            "alpha",
            ContextQuery::Source {
                revision: 2,
                source_id: id.clone()
            }
        )?["content"],
        "Updated decision\n"
    );
    fs::remove_file(f.root.path().join("alpha/MEMORY.md"))?;
    let third = f.preview("alpha")?;
    assert_eq!(third.preview.sources[0].source.state, SourceState::Missing);
    assert_eq!(f.save("alpha", "third", &third)?.unavailable, 1);
    assert!(
        f.read(
            "alpha",
            ContextQuery::Source {
                revision: 3,
                source_id: id.clone()
            }
        )?["content"]
            .is_null()
    );
    assert_eq!(
        f.read(
            "alpha",
            ContextQuery::Source {
                revision: 2,
                source_id: id
            }
        )?["content"],
        "Updated decision\n"
    );
    Ok(())
}
#[test]
fn context_changed_after_preview_rejects_before_any_context_registration() -> TestResult {
    let f = Fixture::new()?;
    let preview = f.preview("alpha")?;
    fs::write(f.root.path().join("alpha/MEMORY.md"), "different")?;
    assert_eq!(
        f.save("alpha", "changed", &preview),
        Err(ContextError::SourceChanged)
    );
    assert_eq!(
        f.read("alpha", ContextQuery::Sources { revision: None })?["context_revision"],
        0
    );
    assert!(
        !f.root
            .path()
            .join("orchestrator/.muxdock/project-context-v1")
            .exists()
    );
    Ok(())
}
#[test]
fn context_rebuilt_root_with_identical_content_rejects_old_preview() -> TestResult {
    let f = Fixture::new()?;
    let preview = f.preview("alpha")?;
    let original = f.root.path().join("alpha");
    let moved = f.root.path().join("alpha-original");
    assert!(original.starts_with(f.root.path()) && moved.starts_with(f.root.path()));
    fs::rename(&original, &moved)?;
    fs::create_dir(&original)?;
    fs::copy(moved.join("MEMORY.md"), original.join("MEMORY.md"))?;
    assert_eq!(
        f.save("alpha", "replacement", &preview),
        Err(ContextError::SourceChanged)
    );
    Ok(())
}
#[test]
fn context_committed_request_recovers_without_preview_or_sources() -> TestResult {
    let f = Fixture::new()?;
    let preview = f.preview("alpha")?;
    let saved = f.save("alpha", "stable-request", &preview)?;
    fs::remove_file(f.root.path().join("alpha/MEMORY.md"))?;
    let replay = import(&f.store, &f.id, "alpha", "stable-request", 999, None, &[])?;
    assert!(replay.historical);
    assert_eq!(replay.context_revision, saved.context_revision);
    assert_eq!(
        f.read("alpha", ContextQuery::Sources { revision: None })?["versions"]
            .as_array()
            .ok_or("missing versions")?
            .len(),
        1
    );
    assert_eq!(
        import(&f.store, &f.id, "alpha", "new-request", 1, None, &[]),
        Err(ContextError::TicketExpired)
    );
    Ok(())
}
#[test]
fn context_preview_scope_catalog_and_revision_cannot_be_substituted() -> TestResult {
    let f = Fixture::new()?;
    let preview = f.preview("alpha")?;
    assert_eq!(
        f.save("beta", "wrong-project", &preview),
        Err(ContextError::ScopeChanged)
    );
    f.save("alpha", "first", &preview)?;
    assert_eq!(
        f.save("alpha", "stale", &preview),
        Err(ContextError::StaleContext)
    );
    let next = f.preview("alpha")?;
    let mut bytes = fs::read(f.catalog.path())?;
    bytes.extend_from_slice(b"\n# changed\n");
    fs::write(f.catalog.path(), bytes)?;
    assert_eq!(
        f.save("alpha", "catalog-changed", &next),
        Err(ContextError::CatalogChanged)
    );
    Ok(())
}
#[test]
fn context_read_missing_is_side_effect_free_and_unlinked_project_is_hidden() -> TestResult {
    let f = Fixture::new()?;
    let before: Vec<_> = fs::read_dir(f.root.path().join("orchestrator/.muxdock"))?
        .map(|p| p.map(|e| e.file_name()))
        .collect::<std::io::Result<_>>()?;
    assert_eq!(
        f.read("alpha", ContextQuery::Sources { revision: None })?["context_revision"],
        0
    );
    let after: Vec<_> = fs::read_dir(f.root.path().join("orchestrator/.muxdock"))?
        .map(|p| p.map(|e| e.file_name()))
        .collect::<std::io::Result<_>>()?;
    assert_eq!(before, after);
    let preview = f.preview("alpha")?;
    f.save("alpha", "import", &preview)?;
    f.store.revise(
        &f.id,
        0,
        &[WorkspaceChange::UnlinkProject {
            project_id: "alpha".into(),
        }],
        f.catalog.catalog(),
    )?;
    assert!(
        f.read("alpha", ContextQuery::Sources { revision: None })
            .is_err()
    );
    Ok(())
}
#[test]
fn context_failed_initial_document_write_leaves_marker_and_refuses_reconstruction() -> TestResult {
    let f = Fixture::new()?;
    let preview = f.preview("alpha")?;
    let locked = f.store.locked(&f.id)?;
    let storage = Storage::open(&f.store, locked.snapshot(), "alpha")?;
    let contents = preview
        .discovery
        .files
        .iter()
        .filter_map(|s| Some((s.record.hash.clone()?, s.content.clone()?)))
        .collect();
    let document = ContextDocument {
        binding: storage.binding.clone(),
        contents,
        versions: vec![ImportVersion {
            revision: 1,
            request_id: "failure-fixture".into(),
            imported_at_ms: 0,
            roots: preview.discovery.roots.clone(),
            sources: preview
                .discovery
                .files
                .iter()
                .map(|s| s.record.clone())
                .collect(),
            discovery_limited: false,
            include_project_sources: true,
        }],
    };
    assert!(storage.load()?.is_none());
    assert!(matches!(
        storage.save_with(&document, true, &locked, |_, _| Err(
            ContextError::Unavailable
        )),
        Err(ContextError::Unavailable)
    ));
    assert!(
        storage
            .record_directory
            .path()
            .join(&storage.marker)
            .is_file()
    );
    assert!(matches!(storage.load(), Err(ContextError::Unavailable)));
    drop(locked);
    assert!(f.preview("alpha").is_err());
    Ok(())
}

#[test]
fn context_explicit_additional_directory_and_text_failures_are_visible() -> TestResult {
    let f = Fixture::new()?;
    let extra = f.root.path().join("selected-memory");
    fs::create_dir(&extra)?;
    fs::write(extra.join("notes.md"), "external permitted knowledge")?;
    fs::write(extra.join("broken.md"), [0xff, 0xfe])?;
    fs::write(
        extra.join("large.md"),
        vec![b'a'; sources::MAX_SOURCE_BYTES + 1],
    )?;
    let preview = discover(
        &f.store,
        &f.id,
        "alpha",
        0,
        &f.catalog,
        Some(vec![extra.clone()]),
        None,
    )?;
    assert_eq!(
        preview
            .preview
            .sources
            .iter()
            .filter(|s| s.source.state == SourceState::NotText)
            .count(),
        1
    );
    assert_eq!(
        preview
            .preview
            .sources
            .iter()
            .filter(|s| s.source.state == SourceState::TooLarge)
            .count(),
        1
    );
    let saved = f.save("alpha", "extra", &preview)?;
    assert_eq!(saved.imported, 2);
    assert_eq!(saved.unavailable, 2);
    assert_eq!(
        f.read(
            "alpha",
            ContextQuery::Search {
                revision: 1,
                query: "permitted".into(),
                limit: 16
            }
        )?["total_matches"],
        1
    );
    assert_eq!(
        fs::read_to_string(extra.join("notes.md"))?,
        "external permitted knowledge"
    );
    Ok(())
}
#[test]
fn context_saved_data_tampering_and_cross_project_copy_are_rejected() -> TestResult {
    let f = Fixture::new()?;
    for project in ["alpha", "beta"] {
        let preview = f.preview(project)?;
        f.save(project, &format!("import-{project}"), &preview)?;
    }
    let saved = f.store.load(&f.id)?;
    let alpha = Storage::open(&f.store, &saved, "alpha")?;
    let beta = Storage::open(&f.store, &saved, "beta")?;
    let folder = alpha.folder(false)?.ok_or("missing folder")?;
    fs::copy(
        folder.path().join(alpha.name()),
        folder.path().join(beta.name()),
    )?;
    assert!(
        f.read("beta", ContextQuery::Sources { revision: None })
            .is_err()
    );
    let path = folder.path().join(alpha.name());
    let mut doc: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let contents = doc["contents"].as_object_mut().ok_or("missing contents")?;
    let key = contents.keys().next().cloned().ok_or("missing hash")?;
    contents.insert(key, json!("forged"));
    fs::write(path, serde_json::to_vec(&doc)?)?;
    assert!(
        f.read("alpha", ContextQuery::Sources { revision: None })
            .is_err()
    );
    Ok(())
}

#[test]
fn context_selected_only_scope_and_import_byte_limit_are_explicit() -> TestResult {
    let f = Fixture::new()?;
    let extra = f.root.path().join("selected");
    fs::create_dir(&extra)?;
    fs::write(extra.join("notes.md"), "only selected root")?;
    let selected = discover(
        &f.store,
        &f.id,
        "alpha",
        0,
        &f.catalog,
        Some(vec![extra]),
        Some(false),
    )?;
    assert_eq!(selected.preview.sources.len(), 1);
    assert_eq!(selected.preview.sources[0].source.root, 1);
    f.save("alpha", "selected-only", &selected)?;
    let public = f.read("alpha", ContextQuery::Sources { revision: None })?;
    assert!(public["roots"][0].get("identity").is_none());
    for number in 0..5 {
        fs::write(
            f.root
                .path()
                .join("beta")
                .join(format!("large-{number}.md")),
            vec![b'a'; sources::MAX_SOURCE_BYTES],
        )?;
    }
    // Additional roots are explicit, so this scans all Markdown in that folder.
    let large = discover(
        &f.store,
        &f.id,
        "alpha",
        0,
        &f.catalog,
        Some(vec![f.root.path().join("beta")]),
        Some(false),
    )?;
    assert_eq!(
        f.save("alpha", "too-large", &large),
        Err(ContextError::TooLarge)
    );
    assert_eq!(
        f.read("alpha", ContextQuery::Sources { revision: None })?["context_revision"],
        1
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn context_source_import_coexists_with_an_open_memory_writer() -> TestResult {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let f = Fixture::new()?;
    let _writer = fs::OpenOptions::new()
        .write(true)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .open(f.root.path().join("alpha/MEMORY.md"))?;
    let preview = f.preview("alpha")?;
    assert_eq!(
        preview.preview.sources[0].source.state,
        SourceState::Imported
    );
    assert_eq!(f.save("alpha", "with-writer", &preview)?.imported, 1);
    Ok(())
}
