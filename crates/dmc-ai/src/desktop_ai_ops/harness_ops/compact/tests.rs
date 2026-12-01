//! Verify that manual compaction can only send history to the chosen provider.

use super::*;
use dmc_core::{AppConfig, ReasoningReplayPolicy};

#[tokio::test]
async fn recorded_secondary_profile_or_local_compaction_never_substitutes_primary() {
    let mut a = crate::tests::profile(ReasoningReplayPolicy::default());
    a.id = "a".into();
    a.cred_key.clear();
    let mut b = a.clone();
    b.id = "b".into();
    b.base_url = "https://secondary.invalid".into();
    b.role = "secondary".into();
    b.is_active = false;
    let temp = tempfile::tempdir().unwrap();
    let core_with_diary = Arc::new(
        AppCore::open(dmc_core::storage::FsPaths::from_roots(
            temp.path().join("app"),
            temp.path().join("data"),
        ))
        .unwrap(),
    );
    core_with_diary
        .mutate_config(|cfg| {
            cfg.ai_enabled = true;
            cfg.ai_profiles = vec![a.clone(), b.clone()];
            Ok(())
        })
        .await
        .unwrap();
    let wb = AiWorkbench::new(core_with_diary.clone());
    let scope = crate::diary::SessionScope::Global;
    let cancel = CancellationToken::new();
    cancel.cancel();
    // Exercise real provider selection and durable journaling, stopping before any network I/O.
    wb.run_user_turn(
        crate::runtime::RunTurnRequest {
            session_id: "choice".into(),
            scope: scope.clone(),
            profile_id: Some(b.id.clone()),
            text: "private turn".into(),
            images: vec![],
            attached_run_id: None,
            host_summary: None,
            mode: Default::default(),
            effort: Default::default(),
        },
        cancel,
    )
    .await
    .unwrap();
    let mut events = wb.open_session(&scope, "choice").unwrap().events;
    events.push(DiaryEvent::TurnProfileSelected {
        profile_id: "a".into(),
        turn_id: "torn-turn".into(),
    });
    let core = |profiles| {
        AppCore::new(AppConfig {
            ai_enabled: true,
            ai_profiles: profiles,
            ..Default::default()
        })
    };
    let both = core(vec![a.clone(), b.clone()]);
    assert_eq!(checkpoint_profile(&both, &events, None).await.unwrap().0, b);
    assert_eq!(
        checkpoint_profile(&both, &events, Some("a"))
            .await
            .unwrap()
            .0,
        a
    );
    let deleted = core(vec![a.clone()]);
    assert!(checkpoint_profile(&deleted, &events, None).await.is_none());
    assert!(checkpoint_profile(&deleted, &[], Some("missing"))
        .await
        .is_none());
    assert_eq!(checkpoint_profile(&deleted, &[], None).await.unwrap().0, a);
    b.cred_key = "missing-bound-key".into();
    assert!(checkpoint_profile(&core(vec![a, b]), &events, None)
        .await
        .is_none());
}
