//! Harness compartilhado: monta o sistema de arquivos de verdade com o
//! provedor fake por trás.

#![allow(dead_code)]

use nexofs_api_governor::ProviderApiGovernor;
use nexofs_content_cache::ContentCache;
use nexofs_domain::{AccountId, NamespaceId, ProviderId, RemoteItemId, SecretToken};
use nexofs_metadata_store::MetadataStore;
use nexofs_provider_api::{CloudProvider, CreateDirectoryRequest, ProviderAccountContext, UploadRequest};
use nexofs_sync_core::{SyncCore, SyncCoreContext};
use std::sync::Arc;

pub fn account_ctx() -> ProviderAccountContext {
    ProviderAccountContext {
        account_id: AccountId::new(),
        provider_account_id: "fake-account".to_string(),
        tenant_id: None,
        access_token: SecretToken::new("token"),
    }
}

pub async fn create_folder(provider: &dyn CloudProvider, namespace: &str, name: &str) -> RemoteItemId {
    provider
        .create_directory(CreateDirectoryRequest {
            account: account_ctx(),
            namespace_remote_id: namespace.to_string(),
            parent_remote_item_id: None,
            name: name.to_string(),
        })
        .await
        .unwrap()
        .remote_item_id
}

pub async fn upload(provider: &dyn CloudProvider, namespace: &str, parent: &RemoteItemId, name: &str, content: &'static [u8]) -> RemoteItemId {
    provider
        .upload(UploadRequest {
            account: account_ctx(),
            namespace_remote_id: namespace.to_string(),
            parent_remote_item_id: Some(parent.clone()),
            name: name.to_string(),
            size_bytes: content.len() as u64,
            base_remote_version: None,
            content: Box::pin(content),
            resumable_session_token: None, remote_item_id: None,
        })
        .await
        .unwrap()
        .item
        .remote_item_id
}

pub struct Mounted {
    pub mountpoint: std::path::PathBuf,
    pub thumbnail_cache_dir: std::path::PathBuf,
    pub core: Arc<SyncCore>,
    _session: nexofs_fuse::BackgroundSession,
    _dir: tempfile::TempDir,
}

pub async fn mount(provider: Arc<dyn CloudProvider>, namespace_remote_id: &str) -> Mounted {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(MetadataStore::open(dir.path().join("nexofs.sqlite3")).unwrap());
    let account_id = AccountId::new();
    let namespace_id = NamespaceId::new();
    let namespace_row = namespace_remote_id.to_string();
    store
        .write(move |tx| {
            tx.execute("INSERT INTO providers (provider_id, display_name, capabilities_json, created_at, updated_at) VALUES ('fake', 'Fake', '{}', 0, 0)", [])?;
            tx.execute(
                "INSERT INTO accounts (account_id, provider_id, provider_account_id, account_type, display_name, auth_state, created_at, updated_at) VALUES (?1, 'fake', 'fake-account', 'PERSONAL', 'Conta Fake', 'VALID', 0, 0)",
                rusqlite::params![account_id.to_string()],
            )?;
            tx.execute(
                "INSERT INTO namespaces (namespace_id, account_id, remote_namespace_id, display_name, namespace_type, mount_path, mount_state, created_at, updated_at) VALUES (?1, ?2, ?3, 'Fake', 'PERSONAL', '/tmp/fake-mount', 'MOUNTED', 0, 0)",
                rusqlite::params![namespace_id.to_string(), account_id.to_string(), namespace_row],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let provider_id = ProviderId::from("fake");
    let ctx = SyncCoreContext { provider_id: provider_id.clone(), account_id, namespace_id, namespace_remote_id: namespace_remote_id.to_string() };
    let cache = ContentCache::new(dir.path().join("cache/clean"), dir.path().join("cache/partial"), dir.path().join("cache/dirty"));
    let overlay = nexofs_overlay::LocalOnlyOverlay::new(dir.path().join("overlay"));
    let core = Arc::new(SyncCore::new(store, provider, Arc::new(ProviderApiGovernor::new()), cache, overlay, account_ctx(), ctx));
    let root = core.bootstrap_root().await.unwrap();

    let mountpoint = dir.path().join("mnt");
    std::fs::create_dir(&mountpoint).unwrap();
    let thumbnail_cache_dir = dir.path().join("thumbnails");
    let session = nexofs_fuse::mount(core.clone(), root, &mountpoint, provider_id, account_id, namespace_id, thumbnail_cache_dir.clone()).unwrap();
    Mounted { mountpoint, thumbnail_cache_dir, core, _session: session, _dir: dir }
}

