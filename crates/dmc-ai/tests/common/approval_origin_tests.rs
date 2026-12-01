//! 从工具批次一路验证正式与副本 L3 事件的会话来源及人工拒绝。

use super::*;
use dmc_ai::{DesktopBridge, TOPIC_DESKTOP_L3_APPROVAL_REQUESTED};
use dmc_core::L3Decision;

#[tokio::test]
async fn scheduler_l3_events_bind_the_session_and_turn_for_formal_and_clone_launches() {
    let f = Fixture::new();
    f.instance(INSTANCE).await;
    let mut config = f.core.load_instance(INSTANCE).unwrap();
    config.runtime.extra_jvm_args.push("-Dflag=1".into());
    f.core.save_instance(&mut config).await.unwrap();
    let bridge = DesktopBridge::new(Arc::clone(&f.core));
    let scheduler = scheduler(&f.core).with_l3_approval_handler(bridge.approval_hub().clone());
    let id = "origin_session";
    let turn = "origin_turn";
    let mut diary = session(&f.core, id);
    let clone = common::owned_clone(&scheduler, &mut diary.diary, INSTANCE).await;
    for args in [json!({"instance_id": INSTANCE}), json!({"clone_id":clone})] {
        let mut rx = f.core.events().subscribe();
        let resolve = async {
            loop {
                let event = rx.recv().await.unwrap();
                if event.topic != TOPIC_DESKTOP_L3_APPROVAL_REQUESTED {
                    continue;
                }
                let payload = &event.payload;
                assert_eq!(payload["channel"], "ai_agent");
                assert_eq!(payload["origin_session_id"], id);
                assert_eq!(payload["origin_turn_id"], turn);
                assert_eq!(payload["require_typed_confirmation"], false);
                assert_eq!(payload["fixed_timeout_secs"], 60);
                assert!(bridge
                    .resolve_l3_approval(
                        payload["request_id"].as_str().unwrap(),
                        L3Decision::Denied
                    )
                    .unwrap());
                break;
            }
        };
        let calls = [call(0, "mc.launch", args)];
        let mut tracker = TurnUndoTracker::new(turn);
        let run = batch(
            &scheduler,
            &mut diary,
            id,
            turn,
            &calls,
            &mut tracker,
            CancellationToken::new(),
        );
        let (outcome, ()) =
            tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(run, resolve) })
                .await
                .unwrap();
        assert_eq!(
            tool(&outcome.results[0]).1,
            ToolResultStatus::ApprovalDenied
        );
    }
}
