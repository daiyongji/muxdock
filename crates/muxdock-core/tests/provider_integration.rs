#![allow(clippy::unwrap_used)]

use muxdock_core::agent::{AgentAdapter, ProviderEnv};
use muxdock_core::profile::{Agent, AgentKind, LocalTarget, Profile, Target};
use muxdock_core::provider::{ApiMode, ProviderPool, balance_endpoint};

#[test]
fn full_provider_flow_load_resolve_inject() {
    // 1. Load providers from TOML.
    let mut pool = ProviderPool::new();
    pool.load_from_toml(
        r#"
[[provider]]
id = "test-relay"
name = "Test Relay"
kind = "openai-compatible"
base_url = "https://api.test.com/v1"
models = ["claude-sonnet-4-6"]
default_model = "claude-sonnet-4-6"
balance_unit = "points"
balance_endpoint = "https://api.test.com/v1/balance"
"#,
    );
    assert_eq!(pool.providers.len(), 1);

    // 2. Resolve provider from a profile's reference.
    let provider = pool.find("test-relay").unwrap();
    assert_eq!(provider.name, "Test Relay");
    assert_eq!(provider.api_mode, ApiMode::OpenAiCompatible);

    // 3. Build a launch and inject provider env.
    let profile = Profile {
        id: "test-profile".into(),
        name: "Test".into(),
        target: Target::Local(LocalTarget { cwd: String::new() }),
        agent: Agent {
            kind: AgentKind::ClaudeCode,
            provider: Some("test-relay".into()),
            model: Some("claude-opus-4-7".into()),
            ..Agent::default()
        },
        ..Profile::default()
    };

    let adapter = AgentAdapter::for_kind(profile.agent.kind);
    let mut launch = adapter.build_launch(&profile);

    let penv = ProviderEnv {
        api_key: "sk-test-key".into(),
        base_url: provider.base_url.clone(),
        model: profile.agent.model.clone().unwrap_or_default(),
    };
    AgentAdapter::inject_provider(&mut launch, profile.agent.kind, &penv);

    // 4. Verify env was injected.
    assert_eq!(launch.env.get("ANTHROPIC_API_KEY").unwrap(), "sk-test-key");
    assert_eq!(
        launch.env.get("ANTHROPIC_BASE_URL").unwrap(),
        "https://api.test.com/v1"
    );
    assert!(launch.args.contains(&"--model".to_string()));
    assert!(launch.args.contains(&"claude-opus-4-7".to_string()));

    // 5. Verify balance endpoint resolution.
    assert_eq!(
        balance_endpoint(provider),
        Some("https://api.test.com/v1/balance".to_string())
    );
}

#[test]
fn provider_injection_respects_explicit_env_override() {
    let mut pool = ProviderPool::new();
    pool.load_from_toml(
        r#"
[[provider]]
id = "relay"
name = "Relay"
kind = "anthropic"
base_url = "https://relay.example.com"
models = ["claude-sonnet-4-6"]
default_model = "claude-sonnet-4-6"
"#,
    );

    let profile = Profile {
        id: "override-test".into(),
        name: "Override".into(),
        target: Target::Local(LocalTarget { cwd: String::new() }),
        agent: Agent {
            kind: AgentKind::ClaudeCode,
            provider: Some("relay".into()),
            env: std::iter::once((
                "ANTHROPIC_API_KEY".to_string(),
                "user-explicit-key".to_string(),
            ))
            .collect(),
            ..Agent::default()
        },
        ..Profile::default()
    };

    let adapter = AgentAdapter::for_kind(profile.agent.kind);
    let mut launch = adapter.build_launch(&profile);

    let provider = pool.find("relay").unwrap();
    let penv = ProviderEnv {
        api_key: "provider-key".into(),
        base_url: provider.base_url.clone(),
        model: provider.default_model.clone(),
    };
    AgentAdapter::inject_provider(&mut launch, profile.agent.kind, &penv);

    // User's explicit env wins over provider injection.
    assert_eq!(
        launch.env.get("ANTHROPIC_API_KEY").unwrap(),
        "user-explicit-key"
    );
    // base_url still gets injected (user didn't override it).
    assert_eq!(
        launch.env.get("ANTHROPIC_BASE_URL").unwrap(),
        "https://relay.example.com"
    );
}
