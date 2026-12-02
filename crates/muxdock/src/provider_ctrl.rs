use iced::Task;
use muxdock_platform::paths::config_dir;
use muxdock_ui::{ProviderEditState, ProviderViewEntry};

use crate::{Message, MuxDockApp};

pub fn preset_defaults(mode: muxdock_core::provider::ApiMode) -> ProviderEditState {
    use muxdock_core::provider::ApiMode;
    match mode {
        ApiMode::Anthropic => ProviderEditState {
            api_mode: ApiMode::Anthropic,
            base_url: "https://api.anthropic.com/v1".into(),
            website: "https://anthropic.com".into(),
            models: vec!["claude-sonnet-4-6".into(), "claude-haiku-4-5".into()],
            default_model_index: Some(0),
            ..Default::default()
        },
        ApiMode::OpenAiCompatible => ProviderEditState {
            api_mode: ApiMode::OpenAiCompatible,
            base_url: "https://api.openai.com/v1".into(),
            website: "https://openai.com".into(),
            models: vec!["gpt-4o".into(), "gpt-4o-mini".into()],
            default_model_index: Some(0),
            ..Default::default()
        },
        ApiMode::Bedrock => ProviderEditState {
            api_mode: ApiMode::Bedrock,
            website: "https://aws.amazon.com/bedrock".into(),
            ..Default::default()
        },
        ApiMode::Vertex => ProviderEditState {
            api_mode: ApiMode::Vertex,
            website: "https://cloud.google.com/vertex-ai".into(),
            ..Default::default()
        },
        ApiMode::GitHubCopilot => ProviderEditState {
            api_mode: ApiMode::GitHubCopilot,
            base_url: "https://api.githubcopilot.com".into(),
            website: "https://github.com/features/copilot".into(),
            models: vec![],
            default_model_index: None,
            ..Default::default()
        },
        ApiMode::Custom => ProviderEditState::default(),
    }
}

impl MuxDockApp {
    pub(crate) fn handle_save_provider(&mut self) -> Task<Message> {
        let Some(state) = self.editing_provider.clone() else {
            return Task::none();
        };
        if state.name.trim().is_empty() {
            if let Some(ref mut s) = self.editing_provider {
                s.error = Some("Name is required".to_string());
            }
            return Task::none();
        }
        let api_mode = state.api_mode;
        let models: Vec<String> = state.models.clone();
        let default_model = state
            .default_model_index
            .and_then(|i| state.models.get(i))
            .cloned()
            .unwrap_or_default();

        let id = if state.api_mode == muxdock_core::provider::ApiMode::GitHubCopilot {
            "github-copilot".to_string()
        } else if let Some(ref existing_id) = state.provider_id {
            existing_id.clone()
        } else {
            muxdock_core::profile::loader::slugify(state.name.trim())
        };

        // Reject duplicate Copilot adds (singleton constraint)
        if state.api_mode == muxdock_core::provider::ApiMode::GitHubCopilot
            && state.provider_id.is_none()
            && self.provider_pool.find(&id).is_some()
        {
            if let Some(ref mut s) = self.editing_provider {
                s.error = Some("A GitHub Copilot provider already exists.".to_string());
            }
            return Task::none();
        }

        let provider = muxdock_core::provider::Provider {
            id: id.clone(),
            name: state.name.trim().to_string(),
            notes: state.notes.trim().to_string(),
            website: state.website.trim().to_string(),
            api_mode,
            base_url: state.base_url.trim().to_string(),
            models,
            default_model,
            balance_unit: state.balance_unit.trim().to_string(),
            balance_endpoint: state.balance_endpoint.trim().to_string(),
            extra: {
                let mut extra = if let Some(ref existing_id) = state.provider_id {
                    self.provider_pool
                        .find(existing_id)
                        .map_or_default(|p| p.extra.clone())
                } else {
                    std::collections::HashMap::new()
                };
                if let Some(login) = state.github_login.as_ref()
                    && !login.is_empty()
                {
                    extra.insert("github_login".to_string(), login.clone());
                } else {
                    extra.remove("github_login");
                }
                extra
            },
        };

        if state.provider_id.is_some() {
            if let Some(existing) = self.provider_pool.find_mut(&id) {
                *existing = provider;
            }
        } else {
            self.provider_pool.providers.push(provider);
        }

        let key_name = format!("provider:{id}");
        if !state.api_key.is_empty()
            && let Err(e) = self.secret_store.set(&key_name, &state.api_key)
        {
            eprintln!("[muxdock] failed to save API key: {e}");
        }

        let toml_text = muxdock_core::provider::serialize_providers(&self.provider_pool.providers);
        if let Some(dir) = config_dir() {
            let path = dir.join("providers.toml");
            if let Err(e) = std::fs::create_dir_all(&dir) {
                eprintln!("[muxdock] failed to create config dir: {e}");
            }
            if let Err(e) = std::fs::write(&path, &toml_text) {
                eprintln!("[muxdock] failed to write providers.toml: {e}");
                if let Some(ref mut s) = self.editing_provider {
                    s.error = Some(format!("Write failed: {e}"));
                }
                return Task::none();
            }
            eprintln!("[muxdock] saved providers.toml to {}", path.display());
        }

        self.rebuild_provider_entries();

        let should_refresh = !state.api_key.is_empty();
        self.editing_provider = None;

        if should_refresh {
            return Task::done(Message::RefreshBalance(id));
        }
        Task::none()
    }

    pub(crate) fn handle_delete_provider(&mut self, provider_id: &str) -> Task<Message> {
        self.provider_pool
            .providers
            .retain(|p| p.id != *provider_id);

        let key_name = format!("provider:{provider_id}");
        if let Err(e) = self.secret_store.delete(&key_name) {
            eprintln!("[muxdock] failed to delete keyring entry: {e}");
        }

        let toml_text = muxdock_core::provider::serialize_providers(&self.provider_pool.providers);
        if let Some(dir) = config_dir() {
            let path = dir.join("providers.toml");
            if let Err(e) = std::fs::write(&path, &toml_text) {
                eprintln!("[muxdock] failed to write providers.toml: {e}");
            }
        }

        self.rebuild_provider_entries();
        self.editing_provider = None;
        Task::none()
    }

    pub(crate) fn rebuild_provider_entries(&mut self) {
        self.provider_entries = self
            .provider_pool
            .providers
            .iter()
            .map(|p| {
                let has_key = self
                    .secret_store
                    .get(&format!("provider:{}", p.id))
                    .ok()
                    .flatten()
                    .is_some_and(|k| !k.is_empty());
                ProviderViewEntry {
                    provider: p.clone(),
                    has_key,
                    balance: None,
                    fetching: false,
                }
            })
            .collect();
    }
}

// ---------------------------------------------------------------------------
// GitHub Copilot device-flow handlers
// ---------------------------------------------------------------------------

use muxdock_core::provider::{CopilotSession, DeviceCode, PollOutcome};
use muxdock_ui::DeviceFlowState;
use std::time::Instant;

impl MuxDockApp {
    pub(crate) fn handle_copilot_sign_in(&mut self) -> Task<Message> {
        if let Some(ref mut state) = self.editing_provider {
            state.device_flow = Some(DeviceFlowState::Requesting);
            state.error = None;
        }
        Task::perform(
            async {
                tokio::task::spawn_blocking(muxdock_core::provider::oauth::request_device_code)
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())
            },
            Message::CopilotDeviceCodeReceived,
        )
    }

    pub(crate) fn handle_copilot_device_code_received(
        &mut self,
        result: Result<DeviceCode, String>,
    ) -> Task<Message> {
        let Some(ref mut state) = self.editing_provider else {
            return Task::none();
        };
        match result {
            Ok(code) => {
                let expires_at = Instant::now() + code.expires_in;
                let next_poll = Instant::now() + code.interval;
                // Auto-open browser before transitioning to polling state
                let _ = muxdock_platform::open_url(&code.verification_uri);
                state.device_flow = Some(DeviceFlowState::Polling {
                    device_code: code.device_code.clone(),
                    user_code: code.user_code.clone(),
                    verification_uri: code.verification_uri.clone(),
                    interval: code.interval,
                    expires_at,
                    next_poll,
                });
            }
            Err(e) => {
                state.device_flow = Some(DeviceFlowState::Error(e));
            }
        }
        Task::none()
    }

    pub(crate) fn handle_copilot_device_flow_poll(&mut self) -> Task<Message> {
        let Some(ref mut state) = self.editing_provider else {
            return Task::none();
        };
        let Some(DeviceFlowState::Polling {
            device_code,
            expires_at,
            next_poll,
            interval,
            ..
        }) = state.device_flow.as_mut()
        else {
            return Task::none();
        };
        let now = Instant::now();
        if now >= *expires_at {
            state.device_flow = Some(DeviceFlowState::Error("Device code expired".into()));
            return Task::none();
        }
        if now < *next_poll {
            return Task::none();
        }
        let device_code = device_code.clone();
        *next_poll = now + *interval;
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    muxdock_core::provider::oauth::poll_for_token(&device_code)
                })
                .await
                .unwrap_or_else(|e| PollOutcome::Error(e.to_string()))
            },
            Message::CopilotDeviceFlowPolled,
        )
    }

    pub(crate) fn handle_copilot_device_flow_polled(
        &mut self,
        outcome: PollOutcome,
    ) -> Task<Message> {
        let Some(ref mut state) = self.editing_provider else {
            return Task::none();
        };
        match outcome {
            PollOutcome::Pending => Task::none(),
            PollOutcome::SlowDown(new_interval) => {
                if let Some(DeviceFlowState::Polling {
                    interval,
                    next_poll,
                    ..
                }) = state.device_flow.as_mut()
                {
                    *interval = new_interval;
                    *next_poll = Instant::now() + new_interval;
                }
                Task::none()
            }
            PollOutcome::Authorized(oauth_token) => {
                state.device_flow = Some(DeviceFlowState::Exchanging);
                Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || {
                            let session =
                                muxdock_core::provider::oauth::exchange_copilot_token(&oauth_token)
                                    .map_err(|e| e.to_string())?;
                            let login =
                                muxdock_core::provider::oauth::fetch_user_login(&oauth_token)
                                    .map_err(|e| e.to_string())?;
                            let models =
                                muxdock_core::provider::oauth::fetch_copilot_models(&session)
                                    .map_err(|e| e.to_string())?;
                            Ok::<_, String>((oauth_token, login, session, models))
                        })
                        .await
                        .map_err(|e| e.to_string())?
                    },
                    |result: Result<(String, String, CopilotSession, Vec<String>), String>| {
                        Message::CopilotSessionFetched(result)
                    },
                )
            }
            PollOutcome::Denied => {
                state.device_flow = Some(DeviceFlowState::Error("Access denied".into()));
                Task::none()
            }
            PollOutcome::Expired => {
                state.device_flow = Some(DeviceFlowState::Error("Device code expired".into()));
                Task::none()
            }
            PollOutcome::Error(e) => {
                state.device_flow = Some(DeviceFlowState::Error(e));
                Task::none()
            }
        }
    }

    pub(crate) fn handle_copilot_session_fetched(
        &mut self,
        result: Result<(String, String, CopilotSession, Vec<String>), String>,
    ) -> Task<Message> {
        let Some(ref mut state) = self.editing_provider else {
            return Task::none();
        };
        match result {
            Ok((oauth_token, login, session, models)) => {
                let id = state
                    .provider_id
                    .clone()
                    .unwrap_or_else(|| "github-copilot".to_string());
                if let Err(e) = self
                    .secret_store
                    .set(&format!("provider:{id}"), &oauth_token)
                {
                    eprintln!("[muxdock] failed to save copilot oauth token: {e}");
                }
                self.copilot_sessions.insert(id, session);
                state.github_login = Some(login);
                state.models = models;
                state.default_model_index = if state.models.is_empty() {
                    None
                } else {
                    Some(0)
                };
                state.device_flow = Some(DeviceFlowState::Done);
                state.error = None;
            }
            Err(e) => {
                state.device_flow = Some(DeviceFlowState::Error(e));
            }
        }
        Task::none()
    }

    pub(crate) fn handle_copilot_cancel_flow(&mut self) -> Task<Message> {
        if let Some(ref mut state) = self.editing_provider {
            state.device_flow = None;
        }
        Task::none()
    }

    pub(crate) fn handle_copilot_sign_out(&mut self) -> Task<Message> {
        let Some(ref mut state) = self.editing_provider else {
            return Task::none();
        };
        let id = state
            .provider_id
            .clone()
            .unwrap_or_else(|| "github-copilot".to_string());
        let _ = self.secret_store.delete(&format!("provider:{id}"));
        self.copilot_sessions.remove(&id);
        state.github_login = None;
        state.models.clear();
        state.default_model_index = None;
        state.device_flow = None;
        Task::none()
    }

    pub(crate) fn handle_copilot_refresh_models(&self) -> Task<Message> {
        let Some(state) = self.editing_provider.as_ref() else {
            return Task::none();
        };
        let id = state
            .provider_id
            .clone()
            .unwrap_or_else(|| "github-copilot".to_string());
        let Ok(Some(oauth_token)) = self.secret_store.get(&format!("provider:{id}")) else {
            return Task::none();
        };
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let session =
                        muxdock_core::provider::oauth::exchange_copilot_token(&oauth_token)
                            .map_err(|e| e.to_string())?;
                    muxdock_core::provider::oauth::fetch_copilot_models(&session)
                        .map_err(|e| e.to_string())
                })
                .await
                .map_err(|e| e.to_string())?
            },
            Message::CopilotModelsFetched,
        )
    }

    pub(crate) fn handle_copilot_models_fetched(
        &mut self,
        result: Result<Vec<String>, String>,
    ) -> Task<Message> {
        if let Some(ref mut state) = self.editing_provider {
            match result {
                Ok(models) => {
                    state.models = models;
                    if state.default_model_index.is_none() && !state.models.is_empty() {
                        state.default_model_index = Some(0);
                    }
                }
                Err(e) => {
                    state.error = Some(format!("Failed to fetch models: {e}"));
                }
            }
        }
        Task::none()
    }

    pub(crate) fn handle_copilot_copy_code(&self) -> Task<Message> {
        let Some(state) = self.editing_provider.as_ref() else {
            return Task::none();
        };
        let Some(DeviceFlowState::Polling { user_code, .. }) = state.device_flow.as_ref() else {
            return Task::none();
        };
        iced::clipboard::write(user_code.clone())
    }

    pub(crate) fn handle_copilot_open_browser(&self) -> Task<Message> {
        let Some(state) = self.editing_provider.as_ref() else {
            return Task::none();
        };
        let Some(DeviceFlowState::Polling {
            verification_uri, ..
        }) = state.device_flow.as_ref()
        else {
            return Task::none();
        };
        let _ = muxdock_platform::open_url(verification_uri);
        Task::none()
    }
}
