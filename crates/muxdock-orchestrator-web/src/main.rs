//! Compatibility command-line entry point for the embedded web host library.
use muxdock_orchestrator_web::{Options, server};

#[tokio::main(worker_threads = 2)]
async fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() == 1 && args[0] == "--help" {
        println!(
            "MuxDock Orchestrator Web\nUsage: muxdock-orchestrator-web [--orchestrator-directory <existing Orchestrator directory> | --registry <application index directory>] [--projects-file <existing v2 projects.toml>] [--port <local port>]\nOpen the printed local URL. Ctrl+C stops only this web host. No Agent is started."
        );
        return;
    }
    let result = match Options::parse(args) {
        Ok(options) => server::run(options).await,
        Err(error) => Err(error.to_owned()),
    };
    if let Err(error) = result {
        eprintln!("Orchestrator Web: {error}");
        std::process::exit(2);
    }
}
