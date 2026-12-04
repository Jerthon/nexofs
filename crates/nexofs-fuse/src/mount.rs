use crate::filesystem::NexoFsFilesystem;
use crate::thumbnails::Thumbnails;
use fuser::{BackgroundSession, MountOption};
use nexofs_domain::{AccountId, ItemId, NamespaceId, ProviderId};
use nexofs_sync_core::SyncCore;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Monta o namespace em `mountpoint`, em uma thread dedicada gerenciada
/// internamente pelo `fuser` — retorna imediatamente. Desmontar acontece ao
/// dropar o `BackgroundSession` retornado (SPEC §8.1, FR-FS-001: sem daemon
/// privilegiado, montagem no contexto do próprio usuário).
/// `thumbnail_cache_dir`: o cache de miniaturas do freedesktop, onde entram
/// as miniaturas pedidas ao provedor.
pub fn mount(
    core: Arc<SyncCore>,
    root_item_id: ItemId,
    mountpoint: &Path,
    provider_id: ProviderId,
    account_id: AccountId,
    namespace_id: NamespaceId,
    thumbnail_cache_dir: PathBuf,
) -> std::io::Result<BackgroundSession> {
    let rt = tokio::runtime::Handle::current();
    let forget = (thumbnail_cache_dir.clone(), mountpoint.to_path_buf());
    rt.spawn_blocking(move || crate::thumbnails::forget_failures_under(&forget.0, &forget.1));
    let thumbnails = Arc::new(Thumbnails::new(thumbnail_cache_dir, mountpoint.to_path_buf()));
    let fs = NexoFsFilesystem::new(core, rt, root_item_id, provider_id, account_id, namespace_id, thumbnails);

    let options = [
        MountOption::FSName("nexofs".to_string()),
        MountOption::Subtype("nexofs".to_string()),
    ];

    fuser::spawn_mount2(fs, mountpoint, &options)
}
