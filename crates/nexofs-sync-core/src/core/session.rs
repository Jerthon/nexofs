//! Ciclo de vida do access token (T7-03). Renovar só quando um upload
//! falhava deixava listagem, hidratação e verificação de mudanças presas no
//! token vencido pelo resto da vida do processo: ~1h depois do mount, pastas
//! ainda não abertas apareciam vazias e "Atualizar" falhava até um restart.

use super::SyncCore;
use crate::queries::now_unix;
use nexofs_provider_api::{ProviderAccountContext, ProviderError, ProviderErrorKind, ProviderResult, SecretToken};
use std::sync::Arc;

/// O token é lido antes de a chamada esperar sua vez no Governor; renovar
/// com folga evita que ele vença nessa espera.
const RENEWAL_MARGIN_SECS: i64 = 300;
/// Toda chamada ao provedor passa por aqui: sem espera depois de uma
/// renovação recusada, um refresh token revogado viraria um pedido ao
/// endpoint de token por chamada.
const RENEWAL_RETRY_DELAY_SECS: i64 = 60;

/// Grava o refresh token que o provedor devolveu numa renovação. O núcleo
/// não fala com o keyring (NFR-SEC-003); `nexofsd` fornece a gravação.
pub type RefreshTokenStore = Arc<dyn Fn(&SecretToken) -> Result<(), Box<dyn std::error::Error + Send + Sync>> + Send + Sync>;

pub(super) struct TokenSession {
    refresh_token: Option<SecretToken>,
    access_token_expires_at_unix: i64,
    retry_not_before_unix: i64,
    last_failure: Option<ProviderError>,
    store: Option<RefreshTokenStore>,
}

impl TokenSession {
    /// Sem refresh token não há o que renovar: o token nunca é dado como
    /// vencido até o provedor recusá-lo.
    pub(super) fn without_refresh_token() -> Self {
        Self { refresh_token: None, access_token_expires_at_unix: i64::MAX, retry_not_before_unix: 0, last_failure: None, store: None }
    }
}

impl SyncCore {
    /// T7-03: habilita a renovação automática do access token — `nexofsd`
    /// passa o refresh token e o vencimento do access token que obteve em
    /// `bootstrap::try_refresh_session`. Sem isto não há como renovar nada.
    pub fn with_refresh_token(mut self, refresh_token: SecretToken, access_token_expires_at_unix: i64) -> Self {
        let session = self.token_session.get_mut();
        session.refresh_token = Some(refresh_token);
        session.access_token_expires_at_unix = access_token_expires_at_unix;
        self
    }

    /// A Microsoft troca o refresh token a cada renovação, e o anterior
    /// continua valendo só até o fim do próprio prazo (90 dias). Sem gravar
    /// o novo, o keyring ficava com o do último login e o serviço pedia login
    /// de novo no primeiro início depois desse prazo.
    pub fn with_refresh_token_store(mut self, store: RefreshTokenStore) -> Self {
        self.token_session.get_mut().store = Some(store);
        self
    }

    /// Conta sendo excluída: espera a renovação em curso, se houver, e
    /// impede que ela ou uma futura grave de novo no keyring o refresh token
    /// que a exclusão vai apagar (NFR-SEC-007).
    pub async fn forget_refresh_token(&self) {
        let mut session = self.token_session.lock().await;
        session.refresh_token = None;
        session.store = None;
    }

    /// Credenciais para a próxima chamada ao provedor, com o access token
    /// já renovado se estiver perto de vencer. Uma renovação que falha não
    /// impede a chamada: o provedor responde e o chamador trata o erro.
    pub(super) async fn current_account(&self) -> ProviderAccountContext {
        let _ = self.renew_access_token_if_due().await;
        self.account_ctx.read().await.clone()
    }

    /// O provedor recusou o token antes do prazo previsto (revogado, relógio
    /// adiantado): a próxima chamada renova em vez de insistir nele.
    pub(super) async fn expire_access_token(&self) {
        self.token_session.lock().await.access_token_expires_at_unix = 0;
    }

    /// `Ok` quando o token atual ainda vale ou acabou de ser renovado. O
    /// lock cobre a chamada HTTP de propósito: quem chega durante uma
    /// renovação espera e reaproveita o token novo, em vez de disparar
    /// outra — uma rajada delas já derrubou o endpoint de token com "Too
    /// Many Pending Requests". Cobre também a gravação no keyring, para que
    /// duas renovações nunca gravem fora de ordem.
    pub(super) async fn renew_access_token_if_due(&self) -> ProviderResult<()> {
        let mut session = self.token_session.lock().await;
        let now = now_unix();
        if now.saturating_add(RENEWAL_MARGIN_SECS) < session.access_token_expires_at_unix {
            return Ok(());
        }
        if now < session.retry_not_before_unix {
            return Err(session.last_failure.clone().unwrap_or_else(|| {
                ProviderError::new(ProviderErrorKind::AuthenticationRequired, "renovação da sessão falhou há pouco")
            }));
        }

        let result = match session.refresh_token.clone() {
            Some(refresh_token) => self.provider.refresh_via_refresh_token(&refresh_token).await,
            None => Err(ProviderError::new(
                ProviderErrorKind::AuthenticationRequired,
                "nenhum refresh token disponível para renovar a sessão — reautentique a conta",
            )),
        };
        match result {
            Ok(refreshed) => {
                {
                    let mut ctx = self.account_ctx.write().await;
                    ctx.access_token = refreshed.access_token;
                    ctx.tenant_id = refreshed.tenant_id;
                }
                let rotated = session.refresh_token.as_ref().map(SecretToken::expose) != Some(refreshed.refresh_token.expose());
                session.refresh_token = Some(refreshed.refresh_token.clone());
                session.access_token_expires_at_unix = refreshed.access_token_expires_at_unix;
                session.last_failure = None;
                tracing::info!(namespace_id = %self.ctx.namespace_id, "access token renovado");
                if let (true, Some(store)) = (rotated, session.store.clone()) {
                    let stored = tokio::task::spawn_blocking(move || store(&refreshed.refresh_token)).await;
                    if let Err(err) = stored.map_err(Into::into).and_then(|result| result) {
                        tracing::warn!(namespace_id = %self.ctx.namespace_id, %err, "refresh token novo não foi gravado no keyring — o próximo início do serviço usa o anterior");
                    }
                }
                Ok(())
            }
            Err(err) => {
                session.retry_not_before_unix = now + RENEWAL_RETRY_DELAY_SECS;
                session.last_failure = Some(err.clone());
                tracing::error!(namespace_id = %self.ctx.namespace_id, %err, "falha ao renovar o access token");
                Err(err)
            }
        }
    }
}
