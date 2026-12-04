//! Pastas que `list_changes` não acompanha (o conteúdo de um atalho do
//! OneDrive para a pasta de um grupo) só ficam atualizadas porque o núcleo
//! as relista quando a última listagem fica velha.

use nexofs_api_governor::ProviderApiGovernor;
use nexofs_content_cache::ContentCache;
use nexofs_domain::{AccountId, ItemId, NamespaceId, ProviderId, RemoteItemId, SecretToken};
use nexofs_metadata_store::MetadataStore;
use nexofs_provider_api::{
    CloudProvider, CreateDirectoryRequest, DeleteItemRequest, ProviderAccountContext, UploadRequest,
};
use nexofs_provider_fake::{FakeProvider, FaultInjectingProvider};
use nexofs_sync_core::{IndexedItem, SyncCore, SyncCoreContext};
use std::sync::Arc;

fn account_ctx() -> ProviderAccountContext {
    ProviderAccountContext {
        account_id: AccountId::new(),
        provider_account_id: "fake-account".to_string(),
        tenant_id: None,
        access_token: SecretToken::new("token"),
    }
}

fn names(items: Vec<IndexedItem>) -> Vec<String> {
    items.into_iter().map(|i| i.name).collect()
}

async fn create_folder(provider: &dyn CloudProvider, namespace: &str, name: &str) -> RemoteItemId {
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

async fn upload(provider: &dyn CloudProvider, namespace: &str, parent: &RemoteItemId, name: &str) -> RemoteItemId {
    provider
        .upload(UploadRequest {
            account: account_ctx(),
            namespace_remote_id: namespace.to_string(),
            parent_remote_item_id: Some(parent.clone()),
            name: name.to_string(),
            size_bytes: 2,
            base_remote_version: None,
            content: Box::pin(b"oi".as_slice()),
            resumable_session_token: None, remote_item_id: None,
        })
        .await
        .unwrap()
        .item
        .remote_item_id
}

struct Harness {
    _dir: tempfile::TempDir,
    store: Arc<MetadataStore>,
    core: SyncCore,
}

impl Harness {
    async fn new(provider: Arc<dyn CloudProvider>, namespace_remote_id: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(MetadataStore::open(dir.path().join("nexofs.sqlite3")).unwrap());
        let account_id = AccountId::new();
        let namespace_id = NamespaceId::new();
        let namespace_remote_id_row = namespace_remote_id.to_string();
        store
            .write(move |tx| {
                tx.execute("INSERT INTO providers (provider_id, display_name, capabilities_json, created_at, updated_at) VALUES ('fake', 'Fake', '{}', 0, 0)", [])?;
                tx.execute(
                    "INSERT INTO accounts (account_id, provider_id, provider_account_id, account_type, display_name, auth_state, created_at, updated_at) VALUES (?1, 'fake', 'fake-account', 'PERSONAL', 'Conta Fake', 'VALID', 0, 0)",
                    rusqlite::params![account_id.to_string()],
                )?;
                tx.execute(
                    "INSERT INTO namespaces (namespace_id, account_id, remote_namespace_id, display_name, namespace_type, mount_path, mount_state, created_at, updated_at) VALUES (?1, ?2, ?3, 'Fake', 'PERSONAL', '/tmp/fake-mount', 'MOUNTED', 0, 0)",
                    rusqlite::params![namespace_id.to_string(), account_id.to_string(), namespace_remote_id_row],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        let ctx = SyncCoreContext { provider_id: ProviderId::from("fake"), account_id, namespace_id, namespace_remote_id: namespace_remote_id.to_string() };
        let cache = ContentCache::new(dir.path().join("cache/clean"), dir.path().join("cache/partial"), dir.path().join("cache/dirty"));
        let overlay = nexofs_overlay::LocalOnlyOverlay::new(dir.path().join("overlay"));
        let core = SyncCore::new(store.clone(), provider, Arc::new(ProviderApiGovernor::new()), cache, overlay, account_ctx(), ctx);
        Self { _dir: dir, store, core }
    }

    async fn folder(&self, name: &str) -> ItemId {
        let root = self.core.bootstrap_root().await.unwrap();
        self.core.lookup_child(root, name).await.unwrap().unwrap().item_id
    }

    async fn age_listing(&self, folder: ItemId, seconds: i64) {
        let folder = folder.to_string();
        self.store
            .write(move |tx| tx.execute("UPDATE items SET children_listed_at = children_listed_at - ?2 WHERE item_id = ?1", rusqlite::params![folder, seconds]))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_folder_without_change_tracking_is_relisted_once_its_listing_expires() {
    let fake = Arc::new(FakeProvider::new());
    let namespace = fake.list_namespaces(&account_ctx()).await.unwrap()[0].remote_namespace_id.clone();
    let shared = create_folder(fake.as_ref(), &namespace, "Pasta do grupo").await;
    fake.exclude_from_changes(&namespace, shared.as_ref());
    let removed_later = upload(fake.as_ref(), &namespace, &shared, "antigo.txt").await;

    let h = Harness::new(fake.clone(), &namespace).await;
    let folder = h.folder("Pasta do grupo").await;
    assert_eq!(names(h.core.list_children(folder).await.unwrap()), ["antigo.txt"]);

    // Alguém do grupo troca o conteúdo da pasta; nenhum delta avisa.
    fake.delete_item(DeleteItemRequest {
        account: account_ctx(),
        namespace_remote_id: namespace.clone(),
        remote_item_id: removed_later,
        base_remote_version: None,
    })
    .await
    .unwrap();
    upload(fake.as_ref(), &namespace, &shared, "novo.txt").await;

    assert_eq!(
        names(h.core.list_children(folder).await.unwrap()),
        ["antigo.txt"],
        "dentro do prazo, a listagem anterior ainda vale (sem chamada de rede a cada acesso)"
    );

    h.age_listing(folder, 3600).await;
    assert_eq!(names(h.core.list_children(folder).await.unwrap()), ["novo.txt"]);

    // Rename local ainda na fila (sem dispatcher, como offline): a releitura
    // traz o nome antigo da nuvem e não pode desfazer o rename nem esconder o item.
    h.core.rename_local_item(folder, "novo.txt", folder, "renomeado.txt", true).await.unwrap();
    h.age_listing(folder, 3600).await;
    assert_eq!(names(h.core.list_children(folder).await.unwrap()), ["renomeado.txt"]);
}

#[tokio::test]
async fn an_expired_listing_still_serves_the_folder_while_offline() {
    let fake = Arc::new(FakeProvider::new());
    let namespace = fake.list_namespaces(&account_ctx()).await.unwrap()[0].remote_namespace_id.clone();
    let shared = create_folder(fake.as_ref(), &namespace, "Pasta do grupo").await;
    fake.exclude_from_changes(&namespace, shared.as_ref());
    upload(fake.as_ref(), &namespace, &shared, "a.txt").await;
    let faulty = Arc::new(FaultInjectingProvider::new(fake.clone() as Arc<dyn CloudProvider>));

    let h = Harness::new(faulty.clone(), &namespace).await;
    let folder = h.folder("Pasta do grupo").await;
    assert_eq!(names(h.core.list_children(folder).await.unwrap()), ["a.txt"]);

    h.age_listing(folder, 3600).await;
    faulty.queue_network_failures(1);
    assert_eq!(names(h.core.list_children(folder).await.unwrap()), ["a.txt"]);

    // O prazo foi renovado: o próximo acesso não volta à rede, então um
    // arquivo novo na nuvem só aparece depois do novo prazo.
    upload(fake.as_ref(), &namespace, &shared, "b.txt").await;
    assert_eq!(names(h.core.list_children(folder).await.unwrap()), ["a.txt"]);
}

#[tokio::test]
async fn a_folder_covered_by_change_tracking_is_listed_only_once() {
    let fake = Arc::new(FakeProvider::new());
    let namespace = fake.list_namespaces(&account_ctx()).await.unwrap()[0].remote_namespace_id.clone();
    let folder_remote = create_folder(fake.as_ref(), &namespace, "Minha pasta").await;
    upload(fake.as_ref(), &namespace, &folder_remote, "a.txt").await;

    let h = Harness::new(fake.clone(), &namespace).await;
    let folder = h.folder("Minha pasta").await;
    assert_eq!(h.core.list_children(folder).await.unwrap().len(), 1);

    h.age_listing(folder, 86400).await;
    upload(fake.as_ref(), &namespace, &folder_remote, "b.txt").await;

    assert_eq!(
        h.core.list_children(folder).await.unwrap().len(),
        1,
        "pastas acompanhadas pelo delta não são relistadas por idade — a mudança chega pelo delta"
    );
}
