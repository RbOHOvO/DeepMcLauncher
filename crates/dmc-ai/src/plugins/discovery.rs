//! Follow tools/list cursors within one session-wide deadline and byte/count budget.

use dmc_core::{DmcError, DmcResult};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use tokio::time::Instant;

use super::{
    mcp_proto::{parse_tools_list, MAX_MCP_BODY_BYTES},
    McpToolSpec,
};

const MAX_TOOLS: usize = 128;

pub(super) struct WireBudget {
    pub remaining: usize,
    pub exceeded: bool,
}

impl Default for WireBudget {
    fn default() -> Self {
        Self {
            remaining: MAX_MCP_BODY_BYTES,
            exceeded: false,
        }
    }
}

impl WireBudget {
    pub fn charge(&mut self, count: usize) -> DmcResult<()> {
        if count > self.remaining {
            self.exceeded = true;
            return Err(DmcError::internal("MCP 响应超过 2 MiB 安全上限。"));
        }
        self.remaining -= count;
        Ok(())
    }
}

pub(super) struct Catalog {
    pub tools: Vec<McpToolSpec>,
    pub truncated: bool,
}

pub(super) type Probe = (Option<String>, Option<String>, Catalog);

pub(super) fn report(init: Value, catalog: Catalog) -> Probe {
    (
        init.pointer("/serverInfo/name")
            .and_then(Value::as_str)
            .map(str::to_owned),
        init["protocolVersion"].as_str().map(str::to_owned),
        catalog,
    )
}

#[async_trait::async_trait]
pub(super) trait ListTransport: Send {
    fn deadline(&self) -> Instant;
    async fn page(&mut self, request: Value, id: u64, budget: &mut WireBudget) -> DmcResult<Value>;
}

pub(super) async fn collect(transport: &mut impl ListTransport) -> DmcResult<Catalog> {
    let deadline = transport.deadline();
    let mut budget = WireBudget::default();
    let mut tools = Vec::new();
    let mut cursors = BTreeSet::new();
    let mut cursor = None;
    let mut id = 2;
    let mut slots = MAX_TOOLS;
    let truncated = loop {
        if Instant::now() >= deadline {
            break true;
        }
        let mut request = super::mcp_proto::tools_list_payload(id);
        if let Some(token) = cursor.take() {
            request["params"]["cursor"] = json!(token);
        }
        let page = match tokio::time::timeout_at(deadline, transport.page(request, id, &mut budget))
            .await
        {
            Err(_) => break true,
            Ok(Err(error)) if error.code == dmc_core::ErrorCode::Cancelled => return Err(error),
            // The transport can observe the same deadline first while reading the page.
            Ok(Err(_)) if budget.exceeded || Instant::now() >= deadline => break true,
            Ok(other) => other?,
        };
        let count = page["tools"]
            .as_array()
            .ok_or_else(|| DmcError::internal("MCP tools/list 缺少工具列表。"))?
            .len();
        tools.extend(parse_tools_list(&page, slots));
        if count > slots {
            break true;
        }
        slots -= count;
        let next = match &page["nextCursor"] {
            Value::Null => break false,
            Value::String(cursor) => cursor,
            _ => return Err(DmcError::internal("MCP tools/list 游标格式无效。")),
        };
        if slots == 0 || budget.remaining == 0 || !cursors.insert(next.to_owned()) {
            break true;
        }
        cursor = Some(next.to_owned());
        id += 1;
    };
    tools.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Catalog { tools, truncated })
}

#[cfg(test)]
mod tests;
