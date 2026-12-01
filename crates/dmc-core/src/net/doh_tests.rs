//! Simulate an answer arriving after a resolver generation switch.

use super::*;

#[test]
fn old_generation_reply_cannot_repopulate_reconfigured_cache() {
    let doh = DohResolverState::default();
    let old = doh.lock().generation;
    doh.reconfigure(
        DohConfig {
            endpoint_url: "https://second.test/dns".into(),
            ..Default::default()
        },
        Client::new(),
        None,
    );
    let answer = CachedDohEntry {
        addrs: vec![Ipv4Addr::LOCALHOST],
        expires_at: Instant::now() + Duration::from_secs(30),
    };
    let mut state = doh.lock();
    state.cache_answer(old, "example.test", answer.clone());
    assert!(state.cache.is_empty());
    let generation = state.generation;
    state.cache_answer(generation, "example.test", answer);
    assert!(state.cache.contains_key("example.test"));
}
