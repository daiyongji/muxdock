use super::schema::Provider;
use crate::profile::loader::LoadError;

#[derive(Default)]
pub struct ProviderPool {
    pub providers: Vec<Provider>,
    pub errors: Vec<LoadError>,
}

impl ProviderPool {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn load_from_toml(&mut self, toml_text: &str) {
        let result = super::loader::parse_providers(toml_text);
        self.providers = result.providers;
        self.errors = result.errors;
    }

    #[must_use]
    pub fn find(&self, id: &str) -> Option<&Provider> {
        self.providers.iter().find(|p| p.id == id)
    }

    #[must_use]
    pub fn find_mut(&mut self, id: &str) -> Option<&mut Provider> {
        self.providers.iter_mut().find(|p| p.id == id)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn pool_load_and_find() {
        let mut pool = ProviderPool::new();
        pool.load_from_toml(
            r#"
[[provider]]
id = "alpha"
name = "Alpha"
kind = "anthropic"

[[provider]]
id = "beta"
name = "Beta"
kind = "openai-compatible"
"#,
        );
        assert_eq!(pool.providers.len(), 2);
        assert!(pool.errors.is_empty());
        assert_eq!(pool.find("alpha").unwrap().name, "Alpha");
        assert_eq!(pool.find("beta").unwrap().name, "Beta");
        assert!(pool.find("ghost").is_none());
    }

    #[test]
    fn pool_find_mut_updates_in_place() {
        let mut pool = ProviderPool::new();
        pool.load_from_toml(
            r#"
[[provider]]
id = "x"
name = "X"
kind = "anthropic"
"#,
        );
        pool.find_mut("x").unwrap().name = "Updated".to_string();
        assert_eq!(pool.find("x").unwrap().name, "Updated");
    }
}
