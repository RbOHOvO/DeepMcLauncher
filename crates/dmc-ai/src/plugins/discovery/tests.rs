//! Verify that a completed handshake and slow continuation share the session deadline.

use super::*;
use std::time::Duration;

struct Slow {
    deadline: Instant,
    requests: usize,
}

#[async_trait::async_trait]
impl ListTransport for Slow {
    fn deadline(&self) -> Instant {
        self.deadline
    }
    async fn page(&mut self, request: Value, id: u64, _: &mut WireBudget) -> DmcResult<Value> {
        self.requests += 1;
        if id == 2 {
            return Ok(json!({"tools":[{"name":"first"}],"nextCursor":"later"}));
        }
        assert_eq!(request["params"]["cursor"], "later");
        // Model an I/O layer reporting its own deadline before the outer timer.
        tokio::time::sleep_until(self.deadline).await;
        Err(DmcError::internal("MCP transport deadline"))
    }
}

#[tokio::test]
async fn slow_continuation_returns_partial_catalog_at_total_deadline() {
    let mut server = Slow {
        deadline: Instant::now() + Duration::from_millis(40),
        requests: 0,
    };
    let catalog = collect(&mut server).await.unwrap();
    assert_eq!(server.requests, 2);
    assert_eq!(catalog.tools[0].name, "first");
    assert!(catalog.truncated);
}

#[tokio::test]
async fn expired_initialize_deadline_sends_no_discovery_request() {
    let mut server = Slow {
        deadline: Instant::now(),
        requests: 0,
    };
    let catalog = collect(&mut server).await.unwrap();
    assert_eq!(server.requests, 0);
    assert!(catalog.tools.is_empty() && catalog.truncated);
}
