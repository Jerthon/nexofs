//! Testes puros (sem rede) do mapeamento DTO → modelo neutro. T7-02: sem
//! projeto Google Cloud/credenciais disponíveis neste ambiente para validar
//! contra a API real (mesmo padrão de `nexofs-provider-onedrive`, validado
//! só ao vivo) — isto cobre pelo menos a parte determinística e testável
//! sem rede: conversão de campos, incluindo o `size` como string que é uma
//! particularidade real da API v3.

use nexofs_provider_googledrive::GoogleDriveConfig;

/// Os testes deste arquivo rodam como threads do mesmo processo, e o ambiente
/// é do processo: sem serializar, um teste apagava as variáveis enquanto o
/// outro ainda as lia.
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn config_from_env_reads_client_id_and_secret() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    std::env::set_var("NEXOFS_GOOGLEDRIVE_CLIENT_ID", "test-client-id");
    std::env::set_var("NEXOFS_GOOGLEDRIVE_CLIENT_SECRET", "test-client-secret");

    let config = GoogleDriveConfig::from_env();
    assert_eq!(config.client_id, "test-client-id");
    assert_eq!(config.client_secret, "test-client-secret");
    assert!(config.is_configured());

    std::env::remove_var("NEXOFS_GOOGLEDRIVE_CLIENT_ID");
    std::env::remove_var("NEXOFS_GOOGLEDRIVE_CLIENT_SECRET");
}

#[test]
fn config_without_env_vars_is_not_configured() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    std::env::remove_var("NEXOFS_GOOGLEDRIVE_CLIENT_ID");
    std::env::remove_var("NEXOFS_GOOGLEDRIVE_CLIENT_SECRET");

    let config = GoogleDriveConfig::from_env();
    assert!(!config.is_configured());
}

#[test]
fn unconfigured_provider_refuses_login_before_opening_the_browser() {
    use nexofs_provider_api::CloudProvider;

    let provider = nexofs_provider_googledrive::GoogleDriveProvider::new(GoogleDriveConfig::default());
    assert!(provider.ensure_configured().is_err());

    let configured = GoogleDriveConfig { client_id: "id".into(), client_secret: "secret".into(), ..Default::default() };
    assert!(nexofs_provider_googledrive::GoogleDriveProvider::new(configured).ensure_configured().is_ok());
}

#[test]
fn native_google_documents_have_nothing_to_download_but_their_folders_and_uploads_do() {
    use nexofs_provider_api::CloudProvider;

    let provider = nexofs_provider_googledrive::GoogleDriveProvider::new(GoogleDriveConfig::default());
    assert!(!provider.can_download(Some("application/vnd.google-apps.document")));
    assert!(!provider.can_download(Some("application/vnd.google-apps.spreadsheet")));
    assert!(provider.can_download(Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document")));
    assert!(provider.can_download(None));
}
