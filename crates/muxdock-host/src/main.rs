use muxdock_host::{
    config::{HostConfig, ToolConfig},
    service::HostService,
    store::Store,
};
use muxdock_platform::host_service::write_private_atomic;
use muxdock_project_proto::{PROJECT_PROTOCOL_VERSION, api::Tool, invite::ProjectInvite};
use std::{
    collections::HashMap,
    env,
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
};

// musl's allocator keeps freed memory; the Host allocates through mimalloc on
// Linux so a long-running process returns it (ADR-0272).
#[global_allocator]
static ALLOCATOR: muxdock_platform::host_allocator::HostAllocator =
    muxdock_platform::host_allocator::HostAllocator;

#[tokio::main]
async fn main() -> io::Result<()> {
    muxdock_host::install_tls_crypto_provider();
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!(
            "MuxDock Linux Server Host\n\n  muxdock-host init --state-dir <absolute-dir> --broker <wss://relay/projects/v1/ws> --root <project-root> --runner <absolute-runner> [--web-url <https://relay/projects>] [--development-runner]\n  muxdock-host serve --state-dir <absolute-dir>\n  muxdock-host reset-admin --state-dir <absolute-dir>\n\ninit prints a private Host management invitation. It records claude, codex and opencode from --claude/--codex/--opencode or PATH and leaves out any it cannot find; edit config.toml to change them. Closing clients or restarting this controller leaves independent runners alive."
        );
        return Ok(());
    }
    let state_dir = PathBuf::from(
        option(&args, "--state-dir").ok_or_else(|| io::Error::other("--state-dir is required"))?,
    );
    if !state_dir.is_absolute() {
        return Err(io::Error::other("--state-dir must be absolute"));
    }
    match args[0].as_str() {
        "init" => initialize(&args, &state_dir),
        "serve" => HostService::open(&state_dir)?.serve().await,
        "reset-admin" => reset_admin(&state_dir),
        _ => Err(io::Error::other("unknown command; use --help")),
    }
}

fn reset_admin(state_dir: &Path) -> io::Result<()> {
    let config = HostConfig::load(state_dir)?;
    // The same exclusive lock requires the control service to be stopped first.
    let mut store = Store::open(state_dir)?;
    let key = muxdock_project_proto::crypto::KeyPair::from_secret_bytes(&store.state.host_secret)
        .map_err(io::Error::other)?;
    let secret = muxdock_project_proto::crypto::random_secret().map_err(io::Error::other)?;
    store.state.admin_digest = muxdock_host::store::digest(&secret);
    store.audit("local-operator", "admin_capability_rotated", "host");
    store.save()?;
    let invite = ProjectInvite {
        version: PROJECT_PROTOCOL_VERSION,
        broker_url: config.broker_url,
        host_public_key: key.public_key_hex(),
        project_id: "admin".into(),
        invite_secret: secret,
    };
    println!(
        "New Host management invitation (old management capability revoked):\n{}",
        invite.to_url(&config.web_url).map_err(io::Error::other)?
    );
    Ok(())
}

fn option(args: &[String], key: &str) -> Option<String> {
    args.windows(2)
        .find(|pair| pair[0] == key)
        .map(|pair| pair[1].clone())
}

fn initialize(args: &[String], state: &Path) -> io::Result<()> {
    if state.join("state.json").exists() || state.join("config.toml").exists() {
        return Err(io::Error::other(
            "Host directory is already initialized; existing files were kept",
        ));
    }
    let broker_url =
        option(args, "--broker").ok_or_else(|| io::Error::other("--broker is required"))?;
    let root = PathBuf::from(
        option(args, "--root").ok_or_else(|| io::Error::other("--root is required"))?,
    );
    let runner = PathBuf::from(
        option(args, "--runner").ok_or_else(|| io::Error::other("--runner is required"))?,
    );
    let web_url = if let Some(url) = option(args, "--web-url") {
        url
    } else {
        let mut url = url::Url::parse(&broker_url).map_err(io::Error::other)?;
        let scheme = if url.scheme() == "wss" {
            "https"
        } else {
            "http"
        };
        url.set_scheme(scheme)
            .map_err(|()| io::Error::other("invalid broker URL"))?;
        url.set_path("/projects");
        url.to_string()
    };
    let (tools, missing) = tool_configs(args, env::var_os("PATH").as_deref());
    let mut config = HostConfig {
        broker_url,
        web_url,
        allowed_roots: vec![root],
        runner_executable: runner,
        development_runner: args.iter().any(|arg| arg == "--development-runner"),
        tools,
    };
    config.validate()?;
    let (public, admin) = Store::initialize(state)?;
    let bytes = toml::to_string_pretty(&config).map_err(io::Error::other)?;
    write_private_atomic(&state.join("config.toml"), bytes.as_bytes())?;
    let invite = ProjectInvite {
        version: PROJECT_PROTOCOL_VERSION,
        broker_url: config.broker_url,
        host_public_key: public,
        project_id: "admin".into(),
        invite_secret: admin,
    };
    let url = invite.to_url(&config.web_url).map_err(io::Error::other)?;
    println!(
        "Host initialized at {}\nHost management invitation (administrator access):\n{url}",
        state.display()
    );
    if !missing.is_empty() {
        println!(
            "Not found on PATH and left out of config.toml: {}. Install them for this account, then add a [[tools]] entry with the absolute launcher path.",
            missing.join(", ")
        );
    }
    Ok(())
}

/// Tools named explicitly (`--claude` …) are kept as given; the rest come
/// from `path`. A tool that is not found is left out and reported, never
/// written as a guessed path: a missing program only fails later, when a
/// member starts a session.
fn tool_configs(args: &[String], path: Option<&OsStr>) -> (Vec<ToolConfig>, Vec<&'static str>) {
    let mut missing = Vec::new();
    let tools = [
        (Tool::Claude, "claude"),
        (Tool::Codex, "codex"),
        (Tool::OpenCode, "opencode"),
    ]
    .into_iter()
    .filter_map(|(tool, name)| {
        let program = option(args, &format!("--{name}"))
            .map(PathBuf::from)
            .or_else(|| find_on_path(name, path));
        if program.is_none() {
            missing.push(name);
        }
        Some(ToolConfig {
            tool,
            program: program?,
            args: Vec::new(),
            env: HashMap::new(),
        })
    })
    .collect();
    (tools, missing)
}

/// Keep the launcher path found on PATH. Claude Code, Codex and npm update a
/// tool by moving its link to a new version and later delete the old one, so
/// resolving the link would pin the Host to a binary that disappears.
fn find_on_path(name: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    env::split_paths(path?)
        .filter(|directory| directory.is_absolute())
        .flat_map(|directory| [directory.join(name), directory.join(format!("{name}.exe"))])
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::{find_on_path, tool_configs};
    use muxdock_project_proto::api::Tool;
    use std::{env, fs, path::PathBuf};

    #[test]
    fn tools_missing_from_path_are_left_out_instead_of_guessed() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("claude"), b"").unwrap();
        let path = env::join_paths([root.path()]).unwrap();
        let args = vec![
            "init".to_owned(),
            "--codex".to_owned(),
            "/opt/codex".to_owned(),
        ];
        let (tools, missing) = tool_configs(&args, Some(&path));
        let found: Vec<_> = tools
            .iter()
            .map(|tool| (tool.tool, tool.program.clone()))
            .collect();
        assert_eq!(
            found,
            [
                (Tool::Claude, root.path().join("claude")),
                (Tool::Codex, PathBuf::from("/opt/codex")),
            ]
        );
        assert_eq!(missing, ["opencode"]);
    }

    #[test]
    fn path_lookup_keeps_the_launcher_path_instead_of_resolving_it() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("bin")).unwrap();
        fs::create_dir(root.path().join("other")).unwrap();
        fs::write(root.path().join("bin/claude"), b"").unwrap();
        let unresolved = root.path().join("other/../bin");
        let path = env::join_paths([unresolved.clone()]).unwrap();
        assert_eq!(
            find_on_path("claude", Some(&path)),
            Some(unresolved.join("claude"))
        );
    }

    #[test]
    fn path_lookup_skips_relative_directories() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("codex"), b"").unwrap();
        let path = env::join_paths([".", "bin"]).unwrap();
        assert_eq!(find_on_path("codex", Some(&path)), None);
        let path = env::join_paths([root.path()]).unwrap();
        assert_eq!(
            find_on_path("codex", Some(&path)),
            Some(root.path().join("codex"))
        );
    }
}
