//! T5-01/SPEC §20.3 — catálogo de endpoints além de status/refresh/ignore
//! (já cobertos em `http_api.rs`): contas, namespaces, operações
//! (listar/retry/cancel) e cache (consultar/limpar).

use nexofs_api_governor::ProviderApiGovernor;
use nexofs_content_cache::ContentCache;
use nexofs_domain::{AccountId, ItemId, NamespaceId, ProviderId, SecretToken};
use nexofs_local_api::{AccountSummary, AppState, NamespaceSummary};
use nexofs_provider_api::{CloudProvider, ItemKind, ProviderAccountContext};
use nexofs_provider_fake::{FakeProvider, FaultInjectingProvider};
use nexofs_sync_core::{EventBus, SyncCore, SyncCoreContext};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixListener;
use tokio::net::UnixStream;

fn account_ctx() -> ProviderAccountContext {
    ProviderAccountContext {
        account_id: AccountId::new(),
        provider_account_id: "fake-account".to_string(),
        tenant_id: None,
        access_token: SecretToken::new("token"),
    }
}

async fn build_sync_core() -> (NamespaceId, Arc<SyncCore>, Arc<FaultInjectingProvider>, ItemId) {
    let store_dir = tempfile::tempdir().unwrap();
    let store_dir = Box::leak(Box::new(store_dir));
    let store = Arc::new(nexofs_metadata_store::MetadataStore::open(store_dir.path().join("nexofs.sqlite3")).unwrap());
    let governor = Arc::new(ProviderApiGovernor::new());
    let fake = Arc::new(FakeProvider::new());
    let provider = Arc::new(FaultInjectingProvider::new(fake as Arc<dyn CloudProvider>));
    let dir = tempfile::tempdir().unwrap();
    let dir = Box::leak(Box::new(dir));
    let cache = ContentCache::new(dir.path().join("clean"), dir.path().join("partial"), dir.path().join("dirty"));
    let overlay = nexofs_overlay::LocalOnlyOverlay::new(dir.path().join("overlay"));

    let namespaces = provider.list_namespaces(&account_ctx()).await.unwrap();
    let namespace_remote_id = namespaces[0].remote_namespace_id.clone();
    let account_id = AccountId::new();
    let namespace_id = NamespaceId::new();
    {
        let remote_namespace_id = namespace_remote_id.clone();
        store
            .write(move |tx| {
                tx.execute("INSERT INTO providers (provider_id, display_name, capabilities_json, created_at, updated_at) VALUES ('fake', 'Fake', '{}', 0, 0)", [])?;
                tx.execute(
                    "INSERT INTO accounts (account_id, provider_id, provider_account_id, account_type, display_name, auth_state, created_at, updated_at) VALUES (?1, 'fake', 'fake-account', 'PERSONAL', 'Conta Fake', 'VALID', 0, 0)",
                    rusqlite::params![account_id.to_string()],
                )?;
                tx.execute(
                    "INSERT INTO namespaces (namespace_id, account_id, remote_namespace_id, display_name, namespace_type, mount_path, mount_state, created_at, updated_at) VALUES (?1, ?2, ?3, 'Fake', 'PERSONAL', '/tmp/fake-mount', 'MOUNTED', 0, 0)",
                    rusqlite::params![namespace_id.to_string(), account_id.to_string(), remote_namespace_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    let ctx = SyncCoreContext { provider_id: ProviderId::from("fake"), account_id, namespace_id, namespace_remote_id };
    let core = Arc::new(SyncCore::new(store, provider.clone() as Arc<dyn CloudProvider>, governor, cache, overlay, account_ctx(), ctx));
    let root = core.bootstrap_root().await.unwrap();
    (namespace_id, core, provider, root)
}

async fn serve_and_get_socket(state: AppState) -> std::path::PathBuf {
    let socket_dir = tempfile::tempdir().unwrap();
    let socket_dir = Box::leak(Box::new(socket_dir));
    let socket_path = socket_dir.path().join("control.sock");
    // Descarta o listener de verdade — só precisamos garantir que o
    // caminho não existe antes de `nexofs_local_api::serve` bindar nele;
    // ele mesmo remove/recria o arquivo.
    drop(UnixListener::bind(socket_dir.path().join("_probe.sock")));

    let path_for_task = socket_path.clone();
    tokio::spawn(async move {
        let _ = nexofs_local_api::serve(&path_for_task, state).await;
    });
    for _ in 0..50 {
        if socket_path.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    socket_path
}

async fn http_request(socket_path: &std::path::Path, request: &str) -> (u16, String) {
    let mut stream = UnixStream::connect(socket_path).await.expect("connect");
    stream.write_all(request.as_bytes()).await.expect("write");

    let mut response = String::new();
    stream.read_to_string(&mut response).await.expect("read");

    let status_line = response.lines().next().unwrap_or_default();
    let status: u16 = status_line.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let body = response.split("\r\n\r\n").nth(1).unwrap_or_default().to_string();
    (status, body)
}

fn get(path: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
}

fn post(path: &str) -> String {
    format!("POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
}

fn post_json(path: &str, body: &str) -> String {
    format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn delete(path: &str) -> String {
    format!("DELETE {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
}

#[tokio::test]
async fn accounts_and_namespaces_reflect_the_summaries_given_at_startup() {
    let (namespace_id, sync_core, _provider, _root) = build_sync_core().await;
    let account_id = AccountId::new();

    let mut namespaces = HashMap::new();
    namespaces.insert(namespace_id, sync_core);
    let accounts = vec![AccountSummary { account_id, provider_id: "onedrive".to_string(), display_name: "Conta Fake".to_string() }];
    let namespace_summaries = vec![NamespaceSummary {
        namespace_id,
        account_id,
        display_name: "Conta Fake".to_string(),
        mount_path: "/home/user/NexoFS/ContaFake".to_string(),
        mount_state: "MOUNTED".to_string(),
    }];
    let state = AppState::new(namespaces, accounts, namespace_summaries, Arc::new(ProviderApiGovernor::new()), Arc::new(EventBus::new()), 1024, std::env::temp_dir());
    let socket_path = serve_and_get_socket(state).await;

    let (status, body) = http_request(&socket_path, &get("/v1/accounts")).await;
    assert_eq!(status, 200);
    assert!(body.contains("Conta Fake") && body.contains("onedrive"));

    let (status, body) = http_request(&socket_path, &get("/v1/namespaces")).await;
    assert_eq!(status, 200);
    assert!(body.contains(&namespace_id.to_string()) && body.contains("MOUNTED"));
}

#[tokio::test]
async fn a_mounted_account_whose_provider_refuses_every_call_says_why() {
    let (namespace_id, sync_core, provider, root) = build_sync_core().await;
    let account_id = AccountId::new();
    let mut namespaces = HashMap::new();
    namespaces.insert(namespace_id, sync_core.clone());
    let namespace_summaries = vec![NamespaceSummary {
        namespace_id,
        account_id,
        display_name: "Conta Fake".to_string(),
        mount_path: "/home/user/NexoFS/ContaFake".to_string(),
        mount_state: "MOUNTED".to_string(),
    }];
    let state = AppState::new(namespaces, Vec::new(), namespace_summaries, Arc::new(ProviderApiGovernor::new()), Arc::new(EventBus::new()), 1024, std::env::temp_dir());
    let socket_path = serve_and_get_socket(state).await;

    provider.queue_failure(nexofs_provider_api::ProviderErrorKind::ServiceDisabled);
    assert!(sync_core.list_children(root).await.is_err());
    let (status, body) = http_request(&socket_path, &get("/v1/namespaces")).await;
    assert_eq!(status, 200);
    let body: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["namespaces"][0]["mount_state"], "MOUNTED");
    assert!(body["namespaces"][0]["provider_problem"].as_str().is_some_and(|message| !message.is_empty()), "corpo: {body}");

    sync_core.list_children(root).await.unwrap();
    let (_, body) = http_request(&socket_path, &get("/v1/namespaces")).await;
    let body: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(body["namespaces"][0]["provider_problem"].is_null(), "corpo: {body}");
}

#[tokio::test]
async fn add_account_without_a_channel_configured_reports_not_supported() {
    let state = AppState::new(HashMap::new(), Vec::new(), Vec::new(), Arc::new(ProviderApiGovernor::new()), Arc::new(EventBus::new()), 1024, std::env::temp_dir());
    let socket_path = serve_and_get_socket(state).await;

    let (status, _) = http_request(&socket_path, &post("/v1/accounts/auth/start")).await;
    assert_eq!(status, 501, "sem `nexofsd` de verdade por trás, o endpoint deve dizer isso, não travar nem 404");
}

/// A API local não sabe autenticar/montar FUSE (isso é do `nexofsd::main`,
/// ver `handle_add_account_requests`) — este teste faz o papel dele: recebe
/// o pedido pelo canal e responde como se tivesse montado com sucesso, só
/// para provar que o round-trip HTTP -> canal -> `oneshot` -> HTTP funciona
/// e que `insert_mounted` deixa a conta nova visível em `GET /v1/namespaces`.
#[tokio::test]
async fn add_account_round_trips_through_the_channel_and_becomes_visible() {
    let namespace_id = NamespaceId::new();
    let account_id = AccountId::new();
    let new_namespace = NamespaceSummary {
        namespace_id,
        account_id,
        display_name: "Conta Nova".to_string(),
        mount_path: "/home/user/NexoFS/ContaNova".to_string(),
        mount_state: "MOUNTED".to_string(),
    };

    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let state = AppState::new(HashMap::new(), Vec::new(), Vec::new(), Arc::new(ProviderApiGovernor::new()), Arc::new(EventBus::new()), 1024, std::env::temp_dir())
        .with_add_account_channel(tx);

    let responder_state = state.clone();
    let responder_namespace = new_namespace.clone();
    tokio::spawn(async move {
        let request = rx.recv().await.unwrap();
        let (_namespace_id, sync_core, _provider, _root) = build_sync_core().await;
        let account = AccountSummary { account_id, provider_id: "onedrive".to_string(), display_name: "Conta Nova".to_string() };
        responder_state.insert_mounted(namespace_id, sync_core, account, responder_namespace.clone()).await;
        let _ = request.respond_to.send(Ok(responder_namespace));
    });

    let socket_path = serve_and_get_socket(state).await;
    let (status, body) = http_request(&socket_path, &post("/v1/accounts/auth/start")).await;
    assert_eq!(status, 200, "corpo: {body}");
    assert!(body.contains("Conta Nova"), "corpo: {body}");

    let (status, body) = http_request(&socket_path, &get("/v1/namespaces")).await;
    assert_eq!(status, 200);
    assert!(body.contains(&namespace_id.to_string()), "a conta adicionada em runtime deve aparecer em GET /v1/namespaces sem reiniciar: {body}");
}

/// Conta que não montou ao iniciar por falta de conexão: quando o provedor
/// volta a responder e recusa o login, a interface precisa trocar
/// "Aguardando conexão" por "Entrar novamente" sem a conta ter montado.
#[tokio::test]
async fn an_account_waiting_for_the_network_shows_when_its_login_was_refused() {
    let waiting = NamespaceSummary {
        namespace_id: NamespaceId::new(),
        account_id: AccountId::new(),
        display_name: "Sem rede no boot".to_string(),
        mount_path: "/home/user/NexoFS/SemRede".to_string(),
        mount_state: "WAITING_NETWORK".to_string(),
    };
    let other = NamespaceSummary {
        namespace_id: NamespaceId::new(),
        account_id: AccountId::new(),
        display_name: "Outra conta".to_string(),
        mount_path: "/home/user/NexoFS/Outra".to_string(),
        mount_state: "MOUNTED".to_string(),
    };
    let state = AppState::new(
        HashMap::new(),
        Vec::new(),
        vec![waiting.clone(), other.clone()],
        Arc::new(ProviderApiGovernor::new()),
        Arc::new(EventBus::new()),
        1024,
        std::env::temp_dir(),
    );

    let changed = state.set_mount_state(waiting.account_id, "AUTH_REQUIRED").await;
    assert_eq!(changed, vec![waiting.namespace_id], "a interface é avisada pelo namespace da conta");

    let socket_path = serve_and_get_socket(state).await;
    let (status, body) = http_request(&socket_path, &get("/v1/namespaces")).await;
    assert_eq!(status, 200);
    let body: serde_json::Value = serde_json::from_str(&body).unwrap();
    let state_of = |namespace_id: NamespaceId| {
        body["namespaces"].as_array().unwrap().iter().find(|ns| ns["namespace_id"] == namespace_id.to_string()).unwrap()["mount_state"].clone()
    };
    assert_eq!(state_of(waiting.namespace_id), "AUTH_REQUIRED");
    assert_eq!(state_of(other.namespace_id), "MOUNTED", "só a conta pedida muda de estado");
}

#[tokio::test]
async fn a_waiting_network_operation_can_be_listed_and_retried_over_the_api() {
    let (namespace_id, sync_core, provider, root) = build_sync_core().await;
    let item_id = sync_core.create_local_item(root, "arquivo.txt", ItemKind::File).await.unwrap();
    sync_core.begin_write(item_id).await.unwrap();
    sync_core.stabilize_upload(item_id).await.unwrap();

    provider.queue_network_failures(1);
    sync_core.dispatch_pending_operations().await.unwrap();

    let mut namespaces = HashMap::new();
    namespaces.insert(namespace_id, sync_core.clone());
    let state = AppState::new(namespaces, Vec::new(), Vec::new(), Arc::new(ProviderApiGovernor::new()), Arc::new(EventBus::new()), 1024, std::env::temp_dir());
    let socket_path = serve_and_get_socket(state).await;

    let (status, body) = http_request(&socket_path, &get("/v1/operations")).await;
    assert_eq!(status, 200, "corpo: {body}");
    assert!(body.contains("WAITING_NETWORK") || body.contains("WaitingNetwork"), "corpo: {body}");
    // T7-05: a tela de operações só mostrava tipo/estado, nunca qual
    // arquivo — sem `item_name`/`item_path` no JSON não dá pra identificar
    // qual upload está preso.
    assert!(body.contains("\"item_name\":\"arquivo.txt\""), "corpo precisa identificar o arquivo: {body}");

    let operation_id = sync_core.pending_operations().await.unwrap()[0].operation_id;
    let (status, body) = http_request(&socket_path, &post(&format!("/v1/operations/{operation_id}/retry"))).await;
    assert_eq!(status, 200, "corpo: {body}");

    let pending = sync_core.pending_operations().await.unwrap();
    assert_eq!(pending[0].state, nexofs_domain::states::OperationState::Pending, "retry deve destravar a operação para o próximo despacho imediatamente");
}

/// T7-04 — bug real de produção: um erro permanente do provedor (visto ao
/// vivo como `HTTP 411 Length Required` em dois uploads reais) fazia a
/// operação sair de `pending_operations()` para sempre e sumir de
/// `GET /v1/operations` — a única pista que sobrava era uma linha de log do
/// daemon. O usuário via o arquivo como "ainda sincronizando" sem nenhum
/// jeito de saber, pela API/CLI, que aquele upload específico já tinha
/// desistido de vez. `GET /v1/operations` agora inclui `FailedPermanent`
/// junto com o resto, com a mensagem do erro anexada — e `operation-retry`
/// continua funcionando para tentar de novo manualmente.
#[tokio::test]
async fn a_permanently_failed_operation_stays_visible_over_the_api_with_its_error_message() {
    let (namespace_id, sync_core, provider, root) = build_sync_core().await;
    let item_id = sync_core.create_local_item(root, "arquivo.txt", ItemKind::File).await.unwrap();
    sync_core.begin_write(item_id).await.unwrap();
    sync_core.stabilize_upload(item_id).await.unwrap();

    provider.queue_failure(nexofs_provider_api::ProviderErrorKind::InvalidName);
    sync_core.dispatch_pending_operations().await.unwrap();

    // Pré-condição: o bug real era exatamente isto — some de `pending_operations()`.
    assert!(
        sync_core.pending_operations().await.unwrap().is_empty(),
        "uma falha permanente não é mais 'trabalho em andamento' — não deveria mesmo aparecer aqui"
    );

    let mut namespaces = HashMap::new();
    namespaces.insert(namespace_id, sync_core.clone());
    let state = AppState::new(namespaces, Vec::new(), Vec::new(), Arc::new(ProviderApiGovernor::new()), Arc::new(EventBus::new()), 1024, std::env::temp_dir());
    let socket_path = serve_and_get_socket(state).await;

    let (status, body) = http_request(&socket_path, &get("/v1/operations")).await;
    assert_eq!(status, 200, "corpo: {body}");
    assert!(body.contains("FAILED_PERMANENT") || body.contains("FailedPermanent"), "operação permanentemente falha precisa continuar visível: {body}");
    assert!(body.contains("falha injetada"), "a mensagem do erro real precisa estar no corpo, não só no log do daemon: {body}");

    // `operation-retry` já suportava `FAILED_PERMANENT` — continua funcionando.
    let operation_id = sync_core.failed_operations().await.unwrap()[0].operation_id;
    let (status, body) = http_request(&socket_path, &post(&format!("/v1/operations/{operation_id}/retry"))).await;
    assert_eq!(status, 200, "corpo: {body}");
    assert!(sync_core.failed_operations().await.unwrap().is_empty(), "depois do retry manual não deve mais aparecer como falha permanente");
}

/// T7-06 — real: uma conta com milhares de operações pendentes deixava
/// `GET /v1/operations` inutilizável (a tela ficava vazia depois de trocar
/// de aba, o "1 falhou" era impossível de achar no meio de 6000). A
/// resposta agora é paginada (`limit`/`offset`) e filtrável
/// (`state`/`operation_type`/`search`), com `total`/`total_failed`
/// batendo mesmo com a página truncada.
#[tokio::test]
async fn operations_can_be_filtered_by_search_and_state_with_accurate_totals() {
    let (namespace_id, sync_core, provider, root) = build_sync_core().await;
    for name in ["relatorio.docx", "foto.png", "notas.txt"] {
        let item_id = sync_core.create_local_item(root, name, ItemKind::File).await.unwrap();
        sync_core.begin_write(item_id).await.unwrap();
        sync_core.stabilize_upload(item_id).await.unwrap();
    }

    // Despacho em ordem de criação (relatorio.docx, foto.png, notas.txt) —
    // fila de falhas alinhada para que só "foto.png" falhe de vez; as
    // outras duas levam uma falha transitória de rede (ficam em
    // `WAITING_NETWORK`, continuam "ativas" em vez de completar de
    // verdade, o que as tiraria do filtro).
    provider.queue_network_failures(1);
    provider.queue_failure(nexofs_provider_api::ProviderErrorKind::InvalidName);
    provider.queue_network_failures(1);
    sync_core.dispatch_pending_operations().await.unwrap();

    let mut namespaces = HashMap::new();
    namespaces.insert(namespace_id, sync_core.clone());
    let state = AppState::new(namespaces, Vec::new(), Vec::new(), Arc::new(ProviderApiGovernor::new()), Arc::new(EventBus::new()), 1024, std::env::temp_dir());
    let socket_path = serve_and_get_socket(state).await;

    // Busca por texto: só "foto.png" bate, mesmo com as outras duas na fila.
    let (status, body) = http_request(&socket_path, &get("/v1/operations?search=foto")).await;
    assert_eq!(status, 200, "corpo: {body}");
    assert!(body.contains("foto.png"), "corpo: {body}");
    assert!(!body.contains("relatorio.docx") && !body.contains("notas.txt"), "busca por texto não deveria trazer os outros arquivos: {body}");
    assert!(body.contains("\"total\":1"), "total sob o filtro de busca deveria ser 1: {body}");

    // Filtro por estado: só a que falhou de vez.
    let (status, body) = http_request(&socket_path, &get("/v1/operations?state=FailedPermanent")).await;
    assert_eq!(status, 200, "corpo: {body}");
    assert!(body.contains("foto.png"), "corpo: {body}");
    assert!(!body.contains("relatorio.docx") && !body.contains("notas.txt"), "filtro de estado não deveria trazer as pendentes: {body}");

    // Paginação: `total`/`total_failed` continuam contando tudo mesmo com
    // a página (`limit=1`) truncada.
    let (status, body) = http_request(&socket_path, &get("/v1/operations?limit=1")).await;
    assert_eq!(status, 200, "corpo: {body}");
    assert!(body.contains("\"total\":3"), "total sem filtro deveria contar as 3 operações: {body}");
    assert!(body.contains("\"total_failed\":1"), "total_failed deveria contar a que falhou, mesmo fora da página: {body}");
}

#[tokio::test]
async fn a_pending_operation_can_be_cancelled_over_the_api() {
    let (namespace_id, sync_core, _provider, root) = build_sync_core().await;
    sync_core.create_local_item(root, "pasta", ItemKind::Directory).await.unwrap();
    let operation_id = sync_core.pending_operations().await.unwrap()[0].operation_id;

    let mut namespaces = HashMap::new();
    namespaces.insert(namespace_id, sync_core.clone());
    let state = AppState::new(namespaces, Vec::new(), Vec::new(), Arc::new(ProviderApiGovernor::new()), Arc::new(EventBus::new()), 1024, std::env::temp_dir());
    let socket_path = serve_and_get_socket(state).await;

    let (status, _) = http_request(&socket_path, &post(&format!("/v1/operations/{operation_id}/cancel"))).await;
    assert_eq!(status, 200);

    let pending = sync_core.pending_operations().await.unwrap();
    assert!(pending.is_empty(), "uma operação cancelada não deve mais aparecer como pendente");

    let (status, _) = http_request(&socket_path, &post(&format!("/v1/operations/{operation_id}/cancel"))).await;
    assert_eq!(status, 404, "cancelar de novo uma operação já terminal deve reportar não encontrada");
}

#[tokio::test]
async fn cache_endpoint_reports_usage_and_cleanup_never_errors_with_nothing_to_evict() {
    let (namespace_id, sync_core, ..) = build_sync_core().await;

    let mut namespaces = HashMap::new();
    namespaces.insert(namespace_id, sync_core);
    let state = AppState::new(namespaces, Vec::new(), Vec::new(), Arc::new(ProviderApiGovernor::new()), Arc::new(EventBus::new()), 1024, std::env::temp_dir());
    let socket_path = serve_and_get_socket(state).await;

    let (status, body) = http_request(&socket_path, &get("/v1/cache")).await;
    assert_eq!(status, 200);
    assert!(body.contains(&namespace_id.to_string()));
    // T5-07: detalhamento por camada precisa estar na resposta, não só o total.
    assert!(body.contains("clean_bytes"));
    assert!(body.contains("dirty_bytes"));
    assert!(body.contains("overlay_bytes"));
    assert!(body.contains("partial_bytes"));

    let (status, _) = http_request(&socket_path, &post("/v1/cache/cleanup")).await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn diagnostics_package_includes_schema_and_integrity_and_is_saved_to_disk() {
    let (namespace_id, sync_core, ..) = build_sync_core().await;

    let mut namespaces = HashMap::new();
    namespaces.insert(namespace_id, sync_core);
    let namespace_summaries = vec![NamespaceSummary {
        namespace_id,
        account_id: AccountId::new(),
        display_name: "Conta Fake".to_string(),
        mount_path: "/home/user/NexoFS/ContaFake".to_string(),
        mount_state: "MOUNTED".to_string(),
    }];
    let diagnostics_dir = tempfile::tempdir().unwrap();
    let state = AppState::new(
        namespaces,
        Vec::new(),
        namespace_summaries,
        Arc::new(ProviderApiGovernor::new()),
        Arc::new(EventBus::new()),
        1024,
        diagnostics_dir.path().to_path_buf(),
    );
    let socket_path = serve_and_get_socket(state).await;

    let (status, body) = http_request(&socket_path, &post("/v1/diagnostics/package")).await;
    assert_eq!(status, 200, "corpo: {body}");
    assert!(body.contains("sqlite_integrity_ok") && body.contains("schema_version"), "corpo: {body}");
    // Não há aqui uma asserção de "nunca contém segredo": `diagnostics_snapshot`
    // nunca toca `ProviderAccountContext`/`SecretToken` (só schema/journal/
    // conflitos/cache), e `recent_daemon_logs` reflete o journald real da
    // máquina que roda o teste — testar contra o texto dele tornaria este
    // teste dependente do histórico do host, não do código.

    let saved: Vec<_> = std::fs::read_dir(diagnostics_dir.path()).unwrap().collect();
    assert_eq!(saved.len(), 1, "uma cópia do pacote deve ser salva em disco a cada chamada");
}

/// Regressão: `GET /v1/conflicts` (sem namespace na URL) precisa existir —
/// `nexofs-cli`/o backend do Tauri chamam este, não o namespace-scoped
/// `/v1/namespaces/{id}/conflicts`; a ausência dele virava um 404 visível
/// direto na tela de conflitos da UI.
#[tokio::test]
async fn global_conflicts_endpoint_exists_and_aggregates_across_namespaces() {
    let (namespace_id, sync_core, ..) = build_sync_core().await;

    let mut namespaces = HashMap::new();
    namespaces.insert(namespace_id, sync_core);
    let state = AppState::new(namespaces, Vec::new(), Vec::new(), Arc::new(ProviderApiGovernor::new()), Arc::new(EventBus::new()), 1024, std::env::temp_dir());
    let socket_path = serve_and_get_socket(state).await;

    let (status, body) = http_request(&socket_path, &get("/v1/conflicts")).await;
    assert_eq!(status, 200, "corpo: {body}");
    assert!(body.contains("\"conflicts\""), "corpo: {body}");
}

#[tokio::test]
async fn namespace_items_lists_the_root_by_default_and_reports_pin_state() {
    let (namespace_id, sync_core, _provider, root) = build_sync_core().await;
    let item_id = sync_core.create_local_item(root, "documento.txt", ItemKind::File).await.unwrap();
    sync_core.set_pin_state(item_id, nexofs_sync_core::PinState::Pinned).await.unwrap();

    let mut namespaces = HashMap::new();
    namespaces.insert(namespace_id, sync_core);
    let state = AppState::new(namespaces, Vec::new(), Vec::new(), Arc::new(ProviderApiGovernor::new()), Arc::new(EventBus::new()), 1024, std::env::temp_dir());
    let socket_path = serve_and_get_socket(state).await;

    let (status, body) = http_request(&socket_path, &get(&format!("/v1/namespaces/{namespace_id}/items"))).await;
    assert_eq!(status, 200, "corpo: {body}");
    assert!(body.contains("documento.txt") && body.contains("\"PINNED\""), "corpo: {body}");
}

/// T5-06: a tela de exclusões precisa listar, criar e remover — este teste
/// cobre o ciclo completo pela API HTTP (não só o núcleo, já coberto pelos
/// testes de `nexofs-sync-core`).
#[tokio::test]
async fn ignore_rules_can_be_created_listed_and_removed_over_the_api() {
    let (namespace_id, sync_core, _provider, _root) = build_sync_core().await;

    let mut namespaces = HashMap::new();
    namespaces.insert(namespace_id, sync_core);
    let state = AppState::new(namespaces, Vec::new(), Vec::new(), Arc::new(ProviderApiGovernor::new()), Arc::new(EventBus::new()), 1024, std::env::temp_dir());
    let socket_path = serve_and_get_socket(state).await;

    let (status, body) = http_request(&socket_path, &get(&format!("/v1/namespaces/{namespace_id}/ignore-rules"))).await;
    assert_eq!(status, 200, "corpo: {body}");
    assert!(body.contains("\"rules\":[]"), "esperava lista vazia, corpo: {body}");

    let (status, body) =
        http_request(&socket_path, &post_json(&format!("/v1/namespaces/{namespace_id}/ignore-rules"), r#"{"pattern":"node_modules/"}"#)).await;
    assert_eq!(status, 200, "corpo: {body}");

    let (status, body) = http_request(&socket_path, &get(&format!("/v1/namespaces/{namespace_id}/ignore-rules"))).await;
    assert_eq!(status, 200);
    assert!(body.contains("node_modules/") && body.contains("\"tier\":\"Account\""), "corpo: {body}");
    let rule_id = body
        .split("\"rule_id\":\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .expect("resposta deveria trazer rule_id");

    let (status, _) = http_request(&socket_path, &delete(&format!("/v1/namespaces/{namespace_id}/ignore-rules/{rule_id}"))).await;
    assert_eq!(status, 200);

    let (status, body) = http_request(&socket_path, &get(&format!("/v1/namespaces/{namespace_id}/ignore-rules"))).await;
    assert_eq!(status, 200);
    assert!(body.contains("\"rules\":[]"), "regra deveria ter sido removida, corpo: {body}");

    // Remover de novo (id já não existe) responde 404, não um falso sucesso.
    let (status, _) = http_request(&socket_path, &delete(&format!("/v1/namespaces/{namespace_id}/ignore-rules/{rule_id}"))).await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn ignore_rules_can_be_exported_and_imported_over_the_api() {
    let (namespace_id, sync_core, _provider, _root) = build_sync_core().await;
    sync_core.add_ignore_rule(nexofs_sync_core::RuleTier::Account, "node_modules/").await.unwrap();

    let mut namespaces = HashMap::new();
    namespaces.insert(namespace_id, sync_core.clone());
    let state = AppState::new(namespaces, Vec::new(), Vec::new(), Arc::new(ProviderApiGovernor::new()), Arc::new(EventBus::new()), 1024, std::env::temp_dir());
    let socket_path = serve_and_get_socket(state).await;

    let (status, body) = http_request(&socket_path, &get(&format!("/v1/namespaces/{namespace_id}/ignore-rules/export"))).await;
    assert_eq!(status, 200, "corpo: {body}");
    let exported: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(exported["content"].as_str().unwrap().lines().any(|line| line == "node_modules/"), "corpo: {body}");

    let import = serde_json::json!({"content": "# projeto\nnode_modules/\n*.log\n"}).to_string();
    let (status, body) = http_request(&socket_path, &post_json(&format!("/v1/namespaces/{namespace_id}/ignore-rules/import"), &import)).await;
    assert_eq!(status, 200, "corpo: {body}");
    assert!(body.contains("\"added\":1") && body.contains("\"skipped\":1"), "corpo: {body}");

    let invalid = serde_json::json!({"content": "fotos/{2023,2024\n"}).to_string();
    let (status, body) = http_request(&socket_path, &post_json(&format!("/v1/namespaces/{namespace_id}/ignore-rules/import"), &invalid)).await;
    assert_eq!(status, 400, "corpo: {body}");
    assert!(body.contains("INVALID_PATTERN") && body.contains("fotos/{2023,2024"), "corpo: {body}");
    assert_eq!(sync_core.list_ignore_rules().await.unwrap().len(), 2);
}
