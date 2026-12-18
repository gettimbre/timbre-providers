//! Per-request authenticated view of the TIDAL API: credential through
//! [`TokenManager`], `countryCode` on every call, one forced refresh on `401`.

use crate::client::{Method, Reply, TidalClient};
use crate::codes;
use crate::meta::Art;
use crate::token::{Credential, CredentialSink, TokenManager};
use serde_json::{Value, json};
use timbre_provider_sdk::{AccountContext, PluginError};

pub(crate) fn auth_required() -> PluginError {
    PluginError::new(
        codes::AUTH_REQUIRED,
        "link a TIDAL account (device code) first",
        false,
    )
    .with_status(401)
}

pub(crate) struct Api<'a> {
    pub(crate) client: &'a TidalClient,
    pub(crate) tokens: &'a TokenManager,
    pub(crate) acct: Option<&'a AccountContext>,
    pub(crate) sink: &'a dyn CredentialSink,
    pub(crate) art: Art<'a>,
}

impl Api<'_> {
    pub(crate) fn cred(&self, force: bool) -> Result<Credential, PluginError> {
        self.client.client_id()?;
        let acct = self.acct.ok_or_else(auth_required)?;
        self.tokens.credential(acct, self.client, self.sink, force)
    }

    pub(crate) fn user_id(&self) -> Result<String, PluginError> {
        let uid = self.cred(false)?.user_id;
        if uid.is_empty() {
            return Err(auth_required());
        }
        Ok(uid)
    }

    fn country(&self, cred: &Credential) -> String {
        cred.country
            .clone()
            .unwrap_or_else(|| self.client.cfg.country.clone())
    }

    pub(crate) fn send(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        form: &[(&str, String)],
        headers: &[(&str, String)],
    ) -> Result<Reply, PluginError> {
        let attempt = |force: bool| {
            let cred = self.cred(force)?;
            let mut q: Vec<(&str, String)> = query.to_vec();
            q.push(("countryCode", self.country(&cred)));
            self.client
                .call(method, path, &q, form, headers, &cred.access)
        };
        match attempt(false) {
            Err(e) if e.status == 401 => attempt(true),
            other => other,
        }
    }

    pub(crate) fn get(&self, path: &str, query: &[(&str, String)]) -> Result<Value, PluginError> {
        Ok(self.send(Method::Get, path, query, &[], &[])?.body)
    }

    pub(crate) fn page(
        &self,
        path: &str,
        offset: u64,
        limit: u64,
        extra: &[(&str, String)],
    ) -> Result<Value, PluginError> {
        let mut q = vec![("limit", limit.to_string()), ("offset", offset.to_string())];
        q.extend_from_slice(extra);
        self.get(path, &q)
    }
}

pub(crate) fn page_args(params: &Value, default: u64, max: u64) -> (u64, u64) {
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(default)
        .clamp(1, max);
    let offset = params
        .get("offset")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(10_000);
    (offset, limit)
}

/// `items` of a TIDAL page; wrapped entries (`{item: {...}}`) are unwrapped.
pub(crate) fn raw_items(block: &Value) -> Vec<Value> {
    block
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|e| {
            e.get("item").is_none()
                || e.get("type")
                    .and_then(Value::as_str)
                    .is_none_or(|t| t.eq_ignore_ascii_case("track"))
        })
        .map(|e| e.get("item").cloned().unwrap_or_else(|| e.clone()))
        .collect()
}

pub(crate) fn paged(block: &Value, offset: u64, items: &[Value]) -> Value {
    let raw_len = block
        .get("items")
        .and_then(Value::as_array)
        .map_or(0, Vec::len) as u64;
    let total = block.get("totalNumberOfItems").and_then(Value::as_u64);
    let has_more = raw_len > 0 && total.is_some_and(|t| offset + raw_len < t);
    json!({ "items": items, "total": total, "has_more": has_more })
}

/// Optional sections: a missing or refused endpoint is an empty list.
pub(crate) fn optional(r: Result<Value, PluginError>) -> Result<Value, PluginError> {
    match r {
        Ok(v) => Ok(v),
        Err(e) if matches!(e.status, 400 | 403 | 404) => Ok(Value::Null),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwraps_items_and_pages() {
        let block = json!({ "items": [
            { "type": "track", "item": { "id": 1 } },
            { "type": "video", "item": { "id": 2 } },
            { "id": 3 }
        ], "totalNumberOfItems": 5 });
        let ids: Vec<Value> = raw_items(&block)
            .iter()
            .filter_map(|i| i.get("id").cloned())
            .collect();
        assert_eq!(ids, vec![json!(1), json!(3)]);
        assert_eq!(paged(&block, 0, &[]).get("has_more"), Some(&json!(true)));
        assert_eq!(page_args(&json!({ "limit": 0 }), 20, 50), (0, 1));
    }
}
