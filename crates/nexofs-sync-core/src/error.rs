use nexofs_metadata_store::StoreError;
use nexofs_provider_api::{ProviderError, ProviderErrorKind};

#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error("erro no índice local: {0}")]
    Store(#[from] StoreError),
    #[error("erro do provedor: {0}")]
    Provider(#[from] ProviderError),
    #[error("erro no cache de conteúdo: {0}")]
    Cache(#[from] nexofs_content_cache::CacheError),
    #[error("erro no overlay local-only: {0}")]
    Overlay(#[from] nexofs_overlay::OverlayError),
    #[error("item não encontrado no índice local")]
    NotFound,
    #[error("operação inválida: {0}")]
    InvalidOperation(&'static str),
    #[error(transparent)]
    InvalidIgnorePattern(#[from] nexofs_ignore::RuleError),
    #[error("já existe um item com esse nome neste diretório")]
    AlreadyExists,
    #[error("diretório não está vazio")]
    NotEmpty,
    #[error("não é um diretório")]
    NotADirectory,
    #[error("é um diretório")]
    IsADirectory,
    #[error("o provedor não move itens entre estas pastas (é preciso copiar e apagar)")]
    CrossDevice,
    #[error("este arquivo só abre no editor online do provedor")]
    NotDownloadable,
    #[error("erro de I/O: {0}")]
    Io(#[from] std::io::Error),
}

impl SyncError {
    /// O provedor recusou a sessão e a renovação automática não a recuperou.
    pub fn is_authentication_required(&self) -> bool {
        matches!(self, SyncError::Provider(err) if err.kind == ProviderErrorKind::AuthenticationRequired)
    }
}
