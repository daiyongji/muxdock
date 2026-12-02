use std::collections::HashMap;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum ApiMode {
    #[default]
    Anthropic,
    OpenAiCompatible,
    Bedrock,
    Vertex,
    GitHubCopilot,
    Custom,
}

impl std::fmt::Display for ApiMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Self::Anthropic => "Anthropic",
            Self::OpenAiCompatible => "OpenAI",
            Self::Bedrock => "Bedrock",
            Self::Vertex => "Vertex",
            Self::GitHubCopilot => "GitHub Copilot",
            Self::Custom => "Custom",
        };
        f.write_str(s)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub notes: String,
    pub website: String,
    pub api_mode: ApiMode,
    pub base_url: String,
    pub models: Vec<String>,
    pub default_model: String,
    pub balance_unit: String,
    pub balance_endpoint: String,
    pub extra: HashMap<String, String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_github_copilot() {
        assert_eq!(format!("{}", ApiMode::GitHubCopilot), "GitHub Copilot");
    }
}
