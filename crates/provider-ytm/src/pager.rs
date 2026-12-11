//! Offset paging over `InnerTube` continuation tokens. The host pages by
//! numeric offset; the token reaching each served offset is remembered so
//! sequential pages cost one request each.

use crate::parse::{Item, continuation, items};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use timbre_provider_sdk::PluginError;

const MAX_PAGES_PER_CALL: usize = 60;
const MAX_CURSORS: usize = 1024;

/// `(list key, item offset)` -> `(continuation token or first page, skip)`.
type Cursors = HashMap<(String, usize), (Option<String>, usize)>;

#[derive(Default)]
pub(crate) struct Pager {
    map: Mutex<Cursors>,
}

pub(crate) struct Page {
    pub(crate) items: Vec<Item>,
    pub(crate) has_more: bool,
}

impl Pager {
    fn nearest(&self, key: &str, offset: usize) -> Option<(usize, Option<String>, usize)> {
        let map = self.map.lock().ok()?;
        map.iter()
            .filter(|((k, o), _)| k == key && *o <= offset)
            .max_by_key(|((_, o), _)| *o)
            .map(|((_, o), (tok, skip))| (*o, tok.clone(), *skip))
    }

    fn remember(&self, key: &str, offset: usize, token: Option<&str>, skip: usize) {
        if let Ok(mut map) = self.map.lock() {
            if map.len() >= MAX_CURSORS {
                map.clear();
            }
            map.insert((key.to_owned(), offset), (token.map(str::to_owned), skip));
        }
    }

    /// `load(None)` fetches the first page, `load(Some(token))` a continuation.
    pub(crate) fn page(
        &self,
        key: &str,
        offset: usize,
        limit: usize,
        keep: &dyn Fn(&Item) -> bool,
        load: &dyn Fn(Option<&str>) -> Result<Value, PluginError>,
    ) -> Result<Page, PluginError> {
        let (mut pos, mut token, mut skip) = self.nearest(key, offset).unwrap_or((0, None, 0));
        let mut out = Vec::with_capacity(limit);
        for _ in 0..MAX_PAGES_PER_CALL {
            let resp = load(token.as_deref())?;
            let page: Vec<Item> = items(&resp).into_iter().filter(|i| keep(i)).collect();
            let next = continuation(&resp);
            for (i, item) in page.into_iter().enumerate().skip(skip) {
                if pos >= offset {
                    if out.len() == limit {
                        self.remember(key, pos, token.as_deref(), i);
                        return Ok(Page {
                            items: out,
                            has_more: true,
                        });
                    }
                    out.push(item);
                }
                pos += 1;
            }
            let Some(next) = next.filter(|n| token.as_deref() != Some(n.as_str())) else {
                return Ok(Page {
                    items: out,
                    has_more: false,
                });
            };
            self.remember(key, pos, Some(&next), 0);
            token = Some(next);
            skip = 0;
        }
        Err(
            PluginError::new("upstream.cursor_loop", "continuation chain too long", true)
                .with_status(502),
        )
    }
}
