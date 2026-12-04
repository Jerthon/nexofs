//! Comportamentos do Google Drive que o OneDrive não tem, reproduzidos pelo
//! provedor fake: nomes repetidos na mesma pasta, documentos que só abrem no
//! editor online e a API desativada no projeto do app.

use nexofs_api_governor::ProviderApiGovernor;
use nexofs_content_cache::ContentCache;
use nexofs_domain::{AccountId, ItemId, NamespaceId, ProviderId, SecretToken};
use nexofs_metadata_store::MetadataStore;
use nexofs_provider_api::{CloudProvider, CreateDirectoryRequest, ProviderAccountContext, ProviderErrorKind};
use nexofs_provider_fake::{FakeProvider, FaultInjectingProvider, NATIVE_DOCUMENT_MIME_TYPE};
use nexofs_sync_core::{SyncCore, SyncCoreContext, SyncError, SyncEvent};
use std::sync::Arc;

fn account_ctx() -> ProviderAccountContext {
    ProviderAccountContext { account_id: AccountId::new(), provider_account_id: "fake-account".to_string(), tenant_id: None, access_token: SecretToken::new("token") }
}

struct Harness {
    _dir: tempfile::TempDir,
    store: Arc<MetadataStore>,
    core: SyncCore,
    root: ItemId,
}

async fn harness(provider: Arc<dyn CloudProvider>) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(MetadataStore::open(dir.path().join("nexofs.sqlite3")).unwrap());
    let namespace_remote_id = provider.list_namespaces(&account_ctx()).await.unwrap()[0].remote_namespace_id.clone();
    let (account_id, namespace_id) = (AccountId::new(), NamespaceId::new());
    let namespace_row = namespace_remote_id.clone();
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
    let ctx = SyncCoreContext { provider_id: ProviderId::from("fake"), account_id, namespace_id, namespace_remote_id };
    let cache = ContentCache::new(dir.path().join("cache/clean"), dir.path().join("cache/partial"), dir.path().join("cache/dirty"));
    let overlay = nexofs_overlay::LocalOnlyOverlay::new(dir.path().join("overlay"));
    let core = SyncCore::new(store.clone(), provider, Arc::new(ProviderApiGovernor::new()), cache, overlay, account_ctx(), ctx);
    let root = core.bootstrap_root().await.unwrap();
    Harness { _dir: dir, store, core, root }
}

async fn names_in(core: &SyncCore, folder: ItemId) -> Vec<String> {
    let mut names: Vec<String> = core.list_children(folder).await.unwrap().into_iter().map(|item| item.name).collect();
    names.sort();
    names
}

async fn open_conflicts(store: &MetadataStore) -> i64 {
    store.read(|conn| conn.query_row("SELECT COUNT(*) FROM conflicts WHERE state = 'OPEN'", [], |row| row.get(0))).await.unwrap()
}

#[tokio::test]
async fn files_with_the_same_name_all_show_up_numbered_instead_of_becoming_conflicts() {
    let fake = Arc::new(FakeProvider::new());
    let h = harness(fake.clone()).await;
    let ns = fake.list_namespaces(&account_ctx()).await.unwrap()[0].remote_namespace_id.clone();
    fake.add_file(&ns, None, "Ata.pdf", None, b"primeira");
    fake.add_file(&ns, None, "Ata.pdf", None, b"segunda");
    fake.add_file(&ns, None, "ata.PDF", None, b"terceira");
    fake.add_file(&ns, None, "Notas", None, b"sem extensao");
    fake.add_file(&ns, None, "Notas", None, b"sem extensao, de novo");

    // Quem fica com o nome original depende da ordem em que a nuvem lista.
    let names = names_in(&h.core, h.root).await;
    let mut originals: Vec<String> = names.iter().map(|name| without_number(name)).collect();
    originals.sort();
    assert_eq!(originals, ["Ata.pdf", "Ata.pdf", "Notas", "Notas", "ata.PDF"]);
    let distinct: std::collections::HashSet<String> = names.iter().map(|name| name.to_lowercase()).collect();
    assert_eq!(distinct.len(), 5);
    assert_eq!(open_conflicts(&h.store).await, 0);

    // Na ordem em que a nuvem listar de novo, cada arquivo fica com o nome
    // que já tinha: trocar nomes embaixo de quem está com a pasta aberta
    // faria um programa abrir o arquivo errado.
    let before = names_and_ids(&h.core, h.root).await;
    h.store.write(|tx| tx.execute("UPDATE items SET children_state = 'UNKNOWN' WHERE parent_item_id IS NULL", [])).await.unwrap();
    assert_eq!(names_and_ids(&h.core, h.root).await, before);

    let mut contents = Vec::new();
    for name in &names {
        let item = h.core.lookup_child(h.root, name).await.unwrap().unwrap();
        contents.push(tokio::fs::read(h.core.open_and_hydrate(item.item_id).await.unwrap()).await.unwrap());
    }
    contents.sort();
    contents.dedup();
    assert_eq!(contents.len(), 5, "cada nome abre um arquivo diferente da nuvem");
}

/// "Ata (2).pdf" → "Ata.pdf"; "Notas (2)" → "Notas".
fn without_number(name: &str) -> String {
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) => (stem, Some(extension)),
        None => (name, None),
    };
    let stem = match stem.rsplit_once(" (") {
        Some((base, number)) if number.strip_suffix(')').is_some_and(|n| n.parse::<u32>().is_ok()) => base,
        _ => stem,
    };
    match extension {
        Some(extension) => format!("{stem}.{extension}"),
        None => stem.to_string(),
    }
}

async fn names_and_ids(core: &SyncCore, folder: ItemId) -> Vec<(String, Option<String>)> {
    let mut entries: Vec<_> = core.list_children(folder).await.unwrap().into_iter().map(|item| (item.name, item.remote_item_id)).collect();
    entries.sort();
    entries
}

#[tokio::test]
async fn a_duplicate_that_arrives_through_the_change_feed_is_numbered_too() {
    let fake = Arc::new(FakeProvider::new());
    let h = harness(fake.clone()).await;
    let ns = fake.list_namespaces(&account_ctx()).await.unwrap()[0].remote_namespace_id.clone();
    fake.add_file(&ns, None, "Foto.jpg", None, b"original");
    assert_eq!(names_in(&h.core, h.root).await, ["Foto.jpg"]);
    h.core.refresh_changes().await.unwrap();

    fake.add_file(&ns, None, "Foto.jpg", None, b"enviada de novo pelo celular");
    h.core.refresh_changes().await.unwrap();

    assert_eq!(names_in(&h.core, h.root).await, ["Foto (2).jpg", "Foto.jpg"]);
    assert_eq!(open_conflicts(&h.store).await, 0, "só navegar não pode criar conflito");
}

#[tokio::test]
async fn editing_one_of_two_files_with_the_same_name_changes_only_that_one_in_the_cloud() {
    let fake = Arc::new(FakeProvider::new());
    let h = harness(fake.clone()).await;
    let ns = fake.list_namespaces(&account_ctx()).await.unwrap()[0].remote_namespace_id.clone();
    let folder = fake
        .create_directory(CreateDirectoryRequest { account: account_ctx(), namespace_remote_id: ns.clone(), parent_remote_item_id: None, name: "Atas".to_string() })
        .await
        .unwrap()
        .remote_item_id
        .0;
    fake.add_file(&ns, Some(&folder), "Ata.pdf", None, b"primeira");
    fake.add_file(&ns, Some(&folder), "Ata.pdf", None, b"segunda");

    let folder_item = h.core.lookup_child(h.root, "Atas").await.unwrap().unwrap();
    let numbered = h.core.lookup_child(folder_item.item_id, "Ata (2).pdf").await.unwrap().unwrap();
    let before = tokio::fs::read(h.core.open_and_hydrate(numbered.item_id).await.unwrap()).await.unwrap();
    let untouched: &[u8] = if before == b"primeira" { b"segunda" } else { b"primeira" };

    let path = h.core.begin_write(numbered.item_id).await.unwrap();
    tokio::fs::write(&path, b"editada").await.unwrap();
    h.core.update_local_size(numbered.item_id, 7).await.unwrap();
    h.core.stabilize_upload(numbered.item_id).await.unwrap();
    h.core.dispatch_pending_operations().await.unwrap();

    let mut cloud: Vec<(String, Vec<u8>)> = fake.children_of(&ns, &folder).into_iter().map(|(name, _, content)| (name, content)).collect();
    cloud.sort();
    let mut expected = vec![("Ata.pdf".to_string(), b"editada".to_vec()), ("Ata.pdf".to_string(), untouched.to_vec())];
    expected.sort();
    assert_eq!(cloud, expected, "a edição foi para o arquivo certo, sem criar outro nem renomear");
    assert_eq!(open_conflicts(&h.store).await, 0);
}

#[tokio::test]
async fn a_document_that_only_opens_online_is_refused_without_going_to_the_network() {
    let fake = Arc::new(FakeProvider::new());
    let h = harness(fake.clone()).await;
    let ns = fake.list_namespaces(&account_ctx()).await.unwrap()[0].remote_namespace_id.clone();
    fake.add_file(&ns, None, "Planejamento", Some(NATIVE_DOCUMENT_MIME_TYPE), b"");
    fake.add_file(&ns, None, "Planejamento.docx", None, b"bytes de verdade");

    let native = h.core.lookup_child(h.root, "Planejamento").await.unwrap().unwrap();
    for _ in 0..3 {
        assert!(matches!(h.core.open_and_hydrate(native.item_id).await, Err(SyncError::NotDownloadable)));
    }
    assert_eq!(fake.download_count(), 0);

    let docx = h.core.lookup_child(h.root, "Planejamento.docx").await.unwrap().unwrap();
    h.core.open_and_hydrate(docx.item_id).await.unwrap();
    assert_eq!(fake.download_count(), 1);
}

#[tokio::test]
async fn the_account_reports_a_disabled_api_until_a_call_works_again() {
    let faulty = Arc::new(FaultInjectingProvider::new(Arc::new(FakeProvider::new())));
    let h = harness(faulty.clone()).await;
    let mut events = h.core.subscribe_events();
    assert_eq!(h.core.provider_problem(), None);

    faulty.queue_failure(ProviderErrorKind::ServiceDisabled);
    assert!(h.core.list_children(h.root).await.is_err());
    assert!(h.core.provider_problem().is_some());
    assert!(matches!(events.try_recv(), Ok(SyncEvent::ProviderProblemChanged { .. })));

    // Uma falha de rede não diz nada sobre a API: o aviso continua.
    faulty.queue_failure(ProviderErrorKind::Network);
    assert!(h.core.list_children(h.root).await.is_err());
    assert!(h.core.provider_problem().is_some());

    h.core.list_children(h.root).await.unwrap();
    assert_eq!(h.core.provider_problem(), None);
    assert!(matches!(events.try_recv(), Ok(SyncEvent::ProviderProblemChanged { .. })));
}
