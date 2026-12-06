//! T7-03 — bug real de produção: só o despacho de uploads renovava o access
//! token. Listagem de pastas, hidratação e verificação de mudanças seguiam
//! com o token vencido pelo resto da vida do daemon: ~1h depois do mount,
//! pastas ainda não abertas ficavam vazias e "Atualizar" respondia 502.

use async_trait::async_trait;
use nexofs_api_governor::ProviderApiGovernor;
use nexofs_content_cache::ContentCache;
use nexofs_domain::{AccountId, NamespaceId, ProviderId, SecretToken};
use nexofs_provider_api::*;
use nexofs_provider_fake::FakeProvider;
use nexofs_sync_core::{RefreshTokenStore, SyncCore, SyncCoreContext};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Aceita só o último access token emitido, como os provedores reais
/// depois que o anterior expira. Com `rotate_refresh_token`, troca também o
/// refresh token a cada renovação, como a Microsoft; sem, devolve o mesmo,
/// como o Google.
struct ExpiringTokenProvider {
    inner: FakeProvider,
    valid_access_token: Mutex<String>,
    refreshes: AtomicUsize,
    refuse_refresh: AtomicBool,
    rotate_refresh_token: AtomicBool,
    access_token_lifetime_secs: AtomicI64,
    received_refresh_tokens: Mutex<Vec<String>>,
}

impl ExpiringTokenProvider {
    fn new(valid_access_token: &str) -> Self {
        Self {
            inner: FakeProvider::new(),
            valid_access_token: Mutex::new(valid_access_token.to_string()),
            refreshes: AtomicUsize::new(0),
            refuse_refresh: AtomicBool::new(false),
            rotate_refresh_token: AtomicBool::new(false),
            access_token_lifetime_secs: AtomicI64::new(3600),
            received_refresh_tokens: Mutex::new(Vec::new()),
        }
    }

    fn check(&self, account: &ProviderAccountContext) -> ProviderResult<()> {
        if account.access_token.expose() == self.valid_access_token.lock().unwrap().as_str() {
            Ok(())
        } else {
            Err(ProviderError::new(ProviderErrorKind::AuthenticationRequired, "InvalidAuthenticationToken: Invalid token lifetime."))
        }
    }

    fn refreshes(&self) -> usize {
        self.refreshes.load(Ordering::SeqCst)
    }

    fn received_refresh_tokens(&self) -> Vec<String> {
        self.received_refresh_tokens.lock().unwrap().clone()
    }
}

#[async_trait]
impl CloudProvider for ExpiringTokenProvider {
    fn descriptor(&self) -> ProviderDescriptor {
        self.inner.descriptor()
    }

    fn build_authorization_url(&self, redirect_uri: &str, state: &str, pkce_challenge: &str) -> String {
        self.inner.build_authorization_url(redirect_uri, state, pkce_challenge)
    }

    async fn authenticate(&self, request: AuthenticationRequest) -> ProviderResult<AuthenticatedAccount> {
        self.inner.authenticate(request).await
    }

    async fn refresh_authentication(&self, account: &ProviderAccountContext) -> ProviderResult<AuthenticationState> {
        self.inner.refresh_authentication(account).await
    }

    async fn refresh_via_refresh_token(&self, refresh_token: &SecretToken) -> ProviderResult<AuthenticatedAccount> {
        let n = self.refreshes.fetch_add(1, Ordering::SeqCst) + 1;
        self.received_refresh_tokens.lock().unwrap().push(refresh_token.expose().to_string());
        if self.refuse_refresh.load(Ordering::SeqCst) {
            return Err(ProviderError::new(ProviderErrorKind::AuthenticationRequired, "invalid_grant: refresh token revogado"));
        }
        let access_token = format!("access-{n}");
        *self.valid_access_token.lock().unwrap() = access_token.clone();
        let refresh_token = if self.rotate_refresh_token.load(Ordering::SeqCst) {
            SecretToken::new(format!("refresh-{n}"))
        } else {
            refresh_token.clone()
        };
        Ok(AuthenticatedAccount {
            provider_account_id: "fake-account".to_string(),
            display_name: "Conta simulada".to_string(),
            tenant_id: None,
            access_token: SecretToken::new(access_token),
            access_token_expires_at_unix: chrono_now() + self.access_token_lifetime_secs.load(Ordering::SeqCst),
            refresh_token,
        })
    }

    async fn list_namespaces(&self, account: &ProviderAccountContext) -> ProviderResult<Vec<RemoteNamespace>> {
        self.inner.list_namespaces(account).await
    }

    async fn list_children(&self, request: ListChildrenRequest) -> ProviderResult<RemotePage<RemoteItem>> {
        self.check(&request.account)?;
        self.inner.list_children(request).await
    }

    async fn get_item(&self, request: GetItemRequest) -> ProviderResult<Option<RemoteItem>> {
        self.check(&request.account)?;
        self.inner.get_item(request).await
    }

    async fn create_change_cursor(&self, request: CreateCursorRequest) -> ProviderResult<ChangeCursor> {
        self.check(&request.account)?;
        self.inner.create_change_cursor(request).await
    }

    async fn list_changes(&self, request: ListChangesRequest) -> ProviderResult<ChangePage> {
        self.check(&request.account)?;
        self.inner.list_changes(request).await
    }

    async fn open_download(&self, request: DownloadRequest) -> ProviderResult<DownloadHandle> {
        self.check(&request.account)?;
        self.inner.open_download(request).await
    }

    async fn upload(&self, request: UploadRequest) -> ProviderResult<UploadResult> {
        self.check(&request.account)?;
        self.inner.upload(request).await
    }

    async fn create_directory(&self, request: CreateDirectoryRequest) -> ProviderResult<RemoteItem> {
        self.check(&request.account)?;
        self.inner.create_directory(request).await
    }

    async fn move_item(&self, request: MoveItemRequest) -> ProviderResult<RemoteItem> {
        self.check(&request.account)?;
        self.inner.move_item(request).await
    }

    async fn delete_item(&self, request: DeleteItemRequest) -> ProviderResult<()> {
        self.check(&request.account)?;
        self.inner.delete_item(request).await
    }

    async fn restore_item(&self, request: RestoreItemRequest) -> ProviderResult<RemoteItem> {
        self.check(&request.account)?;
        self.inner.restore_item(request).await
    }
}

fn chrono_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

fn account_ctx(access_token: &str) -> ProviderAccountContext {
    ProviderAccountContext {
        account_id: AccountId::new(),
        provider_account_id: "fake-account".to_string(),
        tenant_id: None,
        access_token: SecretToken::new(access_token),
    }
}

/// `SyncCore` montado com o token "inicial", que o provedor só aceita se
/// `provider_accepts_initial_token`; `expires_at_unix` é o vencimento que o
/// daemon recebeu junto com ele.
async fn build_core(provider_accepts_initial_token: bool, expires_at_unix: i64) -> (Arc<SyncCore>, nexofs_domain::ItemId, Arc<ExpiringTokenProvider>) {
    build_core_with_store(provider_accepts_initial_token, expires_at_unix, None).await
}

async fn build_core_with_store(
    provider_accepts_initial_token: bool,
    expires_at_unix: i64,
    store: Option<RefreshTokenStore>,
) -> (Arc<SyncCore>, nexofs_domain::ItemId, Arc<ExpiringTokenProvider>) {
    let dir = Box::leak(Box::new(tempfile::tempdir().unwrap()));
    let metadata = Arc::new(nexofs_metadata_store::MetadataStore::open(dir.path().join("nexofs.sqlite3")).unwrap());
    let provider = Arc::new(ExpiringTokenProvider::new(if provider_accepts_initial_token { "inicial" } else { "" }));
    let governor = Arc::new(ProviderApiGovernor::new());
    let cache = ContentCache::new(dir.path().join("cache/clean"), dir.path().join("cache/partial"), dir.path().join("cache/dirty"));
    let overlay = nexofs_overlay::LocalOnlyOverlay::new(dir.path().join("overlay"));

    let namespace_remote_id = provider.list_namespaces(&account_ctx("inicial")).await.unwrap()[0].remote_namespace_id.clone();
    let account_id = AccountId::new();
    let namespace_id = NamespaceId::new();
    {
        let namespace_remote_id = namespace_remote_id.clone();
        metadata
            .write(move |tx| {
                tx.execute("INSERT INTO providers (provider_id, display_name, capabilities_json, created_at, updated_at) VALUES ('fake', 'Fake', '{}', 0, 0)", [])?;
                tx.execute(
                    "INSERT INTO accounts (account_id, provider_id, provider_account_id, account_type, display_name, auth_state, created_at, updated_at) VALUES (?1, 'fake', 'fake-account', 'PERSONAL', 'Conta Fake', 'VALID', 0, 0)",
                    rusqlite::params![account_id.to_string()],
                )?;
                tx.execute(
                    "INSERT INTO namespaces (namespace_id, account_id, remote_namespace_id, display_name, namespace_type, mount_path, mount_state, created_at, updated_at) VALUES (?1, ?2, ?3, 'Fake', 'PERSONAL', '/tmp/fake-mount', 'MOUNTED', 0, 0)",
                    rusqlite::params![namespace_id.to_string(), account_id.to_string(), namespace_remote_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    let ctx = SyncCoreContext { provider_id: ProviderId::from("fake"), account_id, namespace_id, namespace_remote_id };
    let mut core = SyncCore::new(metadata, provider.clone() as Arc<dyn CloudProvider>, governor, cache, overlay, account_ctx("inicial"), ctx)
        .with_refresh_token(SecretToken::new("refresh"), expires_at_unix);
    if let Some(store) = store {
        core = core.with_refresh_token_store(store);
    }
    let core = Arc::new(core);
    let root = core.bootstrap_root().await.unwrap();
    (core, root, provider)
}

#[tokio::test]
async fn an_expired_access_token_is_renewed_before_listing_a_folder() {
    let (core, root, provider) = build_core(false, chrono_now() - 60).await;

    core.list_children(root).await.expect("a listagem deve usar um token renovado, não o vencido");
    assert_eq!(provider.refreshes(), 1);
}

#[tokio::test]
async fn the_refresh_button_works_after_the_access_token_expires() {
    let (core, _root, provider) = build_core(false, chrono_now() - 60).await;

    core.refresh_changes().await.expect("\"Atualizar\" deve renovar o token vencido em vez de falhar");
    assert_eq!(provider.refreshes(), 1);
}

#[tokio::test]
async fn a_token_still_far_from_expiring_is_not_renewed() {
    let (core, root, provider) = build_core(true, chrono_now() + 3600).await;

    core.list_children(root).await.unwrap();
    core.refresh_changes().await.unwrap();
    assert_eq!(provider.refreshes(), 0);
}

#[tokio::test]
async fn a_token_rejected_before_its_expiry_is_renewed_on_the_next_call() {
    let (core, _root, provider) = build_core(false, chrono_now() + 3600).await;

    assert!(core.refresh_changes().await.is_err(), "o provedor recusou o token: esta chamada já foi feita com ele");
    core.refresh_changes().await.expect("a recusa deve forçar a renovação na chamada seguinte");
    assert_eq!(provider.refreshes(), 1);
}

#[tokio::test]
async fn concurrent_calls_with_an_expired_token_share_a_single_renewal() {
    let (core, _root, provider) = build_core(false, chrono_now() - 60).await;

    let calls = (0..8).map(|_| {
        let core = core.clone();
        tokio::spawn(async move { core.refresh_changes().await })
    });
    for call in calls.collect::<Vec<_>>() {
        call.await.unwrap().unwrap();
    }
    assert_eq!(provider.refreshes(), 1);
}

#[tokio::test]
async fn a_revoked_refresh_token_is_not_retried_on_every_call() {
    let (core, root, provider) = build_core(false, chrono_now() - 60).await;
    provider.refuse_refresh.store(true, Ordering::SeqCst);

    for _ in 0..5 {
        assert!(core.list_children(root).await.is_err());
    }
    assert_eq!(provider.refreshes(), 1, "uma renovação recusada espera antes de tentar de novo");
}

/// Grava em memória o que o daemon gravaria no keyring.
fn recording_store() -> (RefreshTokenStore, Arc<Mutex<Vec<String>>>) {
    let stored = Arc::new(Mutex::new(Vec::new()));
    let sink = stored.clone();
    let store: RefreshTokenStore = Arc::new(move |refresh_token: &SecretToken| {
        sink.lock().unwrap().push(refresh_token.expose().to_string());
        Ok(())
    });
    (store, stored)
}

/// Bug latente: a Microsoft troca o refresh token a cada renovação, mas o
/// keyring ficava com o do último login — 90 dias depois dele, o serviço
/// pedia login de novo no primeiro início.
#[tokio::test]
async fn a_rotated_refresh_token_is_stored_and_used_for_the_next_renewal() {
    let (store, stored) = recording_store();
    let (core, root, provider) = build_core_with_store(false, chrono_now() - 60, Some(store)).await;
    provider.rotate_refresh_token.store(true, Ordering::SeqCst);
    // Vence na hora: cada chamada abaixo renova de novo.
    provider.access_token_lifetime_secs.store(0, Ordering::SeqCst);

    core.list_children(root).await.unwrap();
    core.refresh_changes().await.unwrap();

    assert_eq!(provider.received_refresh_tokens(), vec!["refresh", "refresh-1"], "a segunda renovação deve usar o token devolvido pela primeira");
    assert_eq!(*stored.lock().unwrap(), vec!["refresh-1", "refresh-2"]);
}

#[tokio::test]
async fn an_unchanged_refresh_token_is_not_stored_again() {
    let (store, stored) = recording_store();
    let (core, root, provider) = build_core_with_store(false, chrono_now() - 60, Some(store)).await;

    core.list_children(root).await.unwrap();

    assert_eq!(provider.refreshes(), 1);
    assert!(stored.lock().unwrap().is_empty(), "o Google devolve o mesmo refresh token: nada novo para gravar");
}

#[tokio::test]
async fn a_failure_to_store_the_refresh_token_does_not_break_the_renewal() {
    let store: RefreshTokenStore = Arc::new(|_: &SecretToken| Err("keyring indisponível".into()));
    let (core, root, provider) = build_core_with_store(false, chrono_now() - 60, Some(store)).await;
    provider.rotate_refresh_token.store(true, Ordering::SeqCst);

    core.list_children(root).await.expect("o token novo já está em memória; só o próximo início do serviço depende do keyring");
}

#[tokio::test]
async fn a_forgotten_refresh_token_is_neither_used_nor_stored_again() {
    let (store, stored) = recording_store();
    let (core, root, provider) = build_core_with_store(false, chrono_now() - 60, Some(store)).await;
    provider.rotate_refresh_token.store(true, Ordering::SeqCst);

    core.forget_refresh_token().await;

    assert!(core.list_children(root).await.is_err());
    assert_eq!(provider.refreshes(), 0);
    assert!(stored.lock().unwrap().is_empty(), "a conta está sendo excluída: nada pode voltar ao keyring");
}
