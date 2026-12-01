//! Verify clone launch can resolve locally installed loader profiles with all mirrors disabled.

use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::tools::FrozenTools;

#[tokio::test]
async fn offline_clone_uses_cached_profile_for_matching_loader_only() {
    let dir = tempfile::tempdir().unwrap();
    let pool = SharedPool::from_data_root(dir.path());
    let core = Arc::new(dmc_core::AppCore::with_defaults());
    for id in ["bmclapi", "mojang"] {
        assert!(core.mirrors().set_mirror_enabled(id, false));
    }
    let scheduler = ToolBatchScheduler::new(core, FrozenTools::build_default());
    let cancel = CancellationToken::new();
    let java = Path::new("java");
    for loader in [LoaderKind::Fabric, LoaderKind::Quilt] {
        let game = GameSpec {
            mc_version: "1.21.1".into(),
            loader,
            loader_version: "1.0".into(),
        };
        let patch: LoaderProfilePatch = serde_json::from_value(json!({
            "loader": loader, "loader_version": "1.0", "main_class": "example.Cached"
        }))
        .unwrap();
        patch_cache::write(&pool, &game.mc_version, &patch)
            .await
            .unwrap();
        assert_eq!(
            scheduler
                .resolve_clone_loader_patch(&game, &pool, java, &cancel)
                .await
                .unwrap(),
            Some(patch)
        );
        let missing = GameSpec {
            loader_version: "2.0".into(),
            ..game
        };
        assert_eq!(
            scheduler
                .resolve_clone_loader_patch(&missing, &pool, java, &cancel)
                .await
                .unwrap_err()
                .code,
            ErrorCode::PausedNoMirror
        );
    }
}
