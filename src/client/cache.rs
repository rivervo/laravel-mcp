//! Caching cacheable results by the server's hints: `Laravel\Mcp\Client\ResponseCache`.

use std::time::Duration;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::methods::Method;
use crate::enums::CacheScope;
use crate::server::CACHEABLE_METHODS;

type Object = Map<String, Value>;

/// Caches results the server marks cacheable, for as long as its `ttlMs` says: `ResponseCache`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ResponseCache {
    /// The cache store, or the default one.
    pub store: Option<String>,
    /// Whose private results these are, such as a user's ID.
    pub for_: Option<String>,
}

/// The longest a result is cached: `MAX_TTL_MS`.
pub const MAX_TTL_MS: u64 = 86_400_000;

/// The private and shared keys of a cacheable request.
pub(crate) struct Keys {
    shared: String,
    private: String,
}

impl ResponseCache {
    /// A cache in `store`, private results kept apart by `for_`.
    pub fn new(store: Option<String>, for_: Option<String>) -> Self {
        Self { store, for_ }
    }

    fn repository(&self) -> laravel::Result<laravel::cache::Repository> {
        match &self.store {
            Some(store) => laravel::cache::store(store),
            None => laravel::cache::manager().default_store(),
        }
    }

    /// The keys of a cacheable request and what's cached under them, or `None` for a request
    /// that isn't cacheable.
    pub(crate) async fn lookup(
        &self,
        method: &dyn Method,
        recipe: &Object,
    ) -> laravel::Result<Option<(Keys, Option<Object>)>> {
        let mut params: Vec<(String, Value)> = method.params().into_iter().collect();
        params.sort_by(|(a, _), (b, _)| a.cmp(b));
        let params: Object = params.into_iter().collect();
        if !cacheable(&method.method(), &params) {
            return Ok(None);
        }
        let keys = Keys {
            shared: self.key(recipe, &method.method(), &params, CacheScope::Public),
            private: self.key(recipe, &method.method(), &params, CacheScope::Private),
        };
        let repository = self.repository()?;
        let cached = match repository.get::<Object>(&keys.private).await? {
            Some(cached) => Some(cached),
            None => repository.get::<Object>(&keys.shared).await?,
        };
        Ok(Some((keys, cached)))
    }

    /// Caches a complete result for its `ttlMs`, under its scope's key.
    pub(crate) async fn store(&self, keys: &Keys, result: &Object) -> laravel::Result<()> {
        let complete = result.get("resultType").and_then(Value::as_str).unwrap_or("complete") == "complete";
        let paged = result.get("nextCursor").is_some_and(|cursor| match cursor {
            Value::Null => false,
            Value::String(cursor) => !cursor.trim().is_empty(),
            _ => true,
        });
        if !complete || paged {
            return Ok(());
        }
        let ttl_ms = result.get("ttlMs").and_then(Value::as_u64).unwrap_or(0).min(MAX_TTL_MS);
        if ttl_ms == 0 {
            return Ok(());
        }
        let key = if result.get("cacheScope").and_then(Value::as_str) == Some(CacheScope::Public.value()) {
            &keys.shared
        } else {
            &keys.private
        };
        self.repository()?.put(key, result, Duration::from_millis(ttl_ms)).await
    }

    fn key(&self, recipe: &Object, method: &str, params: &Object, scope: CacheScope) -> String {
        let shared: Object = recipe
            .iter()
            .filter(|(key, _)| ["driver", "url", "command", "args", "headers"].contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let owner = if scope == CacheScope::Public {
            "public".to_owned()
        } else {
            let private: Object = recipe
                .iter()
                .filter(|(key, _)| key.as_str() != "timeoutSeconds")
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            hash(&json!([self.for_, private]))
        };
        [
            "mcp".to_owned(),
            hash(&Value::Object(shared)),
            owner,
            method.to_owned(),
            hash(&Value::Object(params.clone())),
        ]
        .join(":")
    }
}

fn cacheable(method: &str, params: &Object) -> bool {
    CACHEABLE_METHODS.contains(&method)
        && !params.contains_key("cursor")
        && !params.contains_key("inputResponses")
        && !params.contains_key("requestState")
}

fn hash(value: &Value) -> String {
    hex::encode(Sha256::digest(value.to_string().as_bytes()))
}
