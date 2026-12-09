<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/branding/Logo_NexoFS_sem_fundo_escuro.png">
  <img alt="NexoFS" src="assets/branding/Logo_NexoFS_sem_fundo.png" width="420">
</picture>

**Todas as suas nuvens em um único filesystem.**

NexoFS monta contas de nuvem (OneDrive, Google Drive) como um sistema de arquivos [FUSE](https://www.kernel.org/doc/html/latest/filesystems/fuse.html) local no Linux — os arquivos aparecem como pastas comuns, com sincronização incremental, cache de conteúdo, fixação seletiva para uso offline, exclusões estilo `.gitignore` e resolução de conflitos completa.

![Licença](https://img.shields.io/badge/licença-AGPL--3.0--or--later-blue)
![Plataforma](https://img.shields.io/badge/plataforma-Linux-informational)
![Status](https://img.shields.io/badge/status-em%20desenvolvimento-yellow)

🌐 **[Site do projeto](https://jerthon.github.io/nexofs/)** · 📦 **[Downloads (.deb/.rpm), separados por versão](site/downloads/)**

## Funcionalidades

- **Multi-provedor**: OneDrive e Google Drive hoje, arquitetura pronta para novos provedores (`CloudProvider` trait — ver [ADR-006](docs/adr/0006-provider-neutral-core.md)).
- **Indexação preguiçosa**: nada é baixado ou listado até que o usuário navegue até lá — sem varredura inicial de nuvens gigantes ([ADR-008](docs/adr/0008-lazy-indexing-por-padrao.md)). Geradores de miniatura (Dolphin/KIO, GNOME, Tumbler) e extratores de conteúdo (Baloo, Tracker/LocalSearch) só leem arquivos que já estão baixados, em vez de a pasta inteira ser baixada para gerar miniaturas. Para os outros, a miniatura vem pronta do OneDrive ou do Google Drive (alguns KB por arquivo), entra no cache de miniaturas do desktop (`~/.cache/thumbnails`) e aparece na pasta aberta assim que chega. Remover a conta apaga essas miniaturas.
- **Salvar como os editores salvam**: LibreOffice, gedit e o "Substituir" do Nautilus gravam num temporário e renomeiam por cima do original; o arquivo da nuvem recebe uma versão nova e mantém o histórico de versões e os links de compartilhamento. A hora de modificação é a da última gravação local e não muda quando o envio termina.
- **Fixação seletiva (pin)**: qualquer arquivo ou pasta pode ser marcado para ficar sempre disponível offline; o resto permanece "só na nuvem" até ser aberto.
- **Cache de conteúdo local** com contabilização por conta (limpo / modificado / parcial / mantido localmente).
- **Exclusões estilo `.gitignore`**, com perfis sugeridos automaticamente a partir de manifestos do projeto (`package.json`, `Cargo.toml`, etc.). A lista pode ser exportada para um arquivo no formato do `.gitignore` e importada em outra conta ou outro computador; importar um `.gitignore` de projeto também funciona.
- **Resolução de conflitos nunca-silenciosa**: nenhuma escrita concorrente é descartada sem o usuário decidir o que fazer ([ADR-012](docs/adr/0012-conflitos-nunca-sobrescrevem-silenciosamente.md)).
- **Interface desktop** (Tauri) com abas para contas, arquivos, exclusões, operações, conflitos, cache, log de sincronização em tempo real e status do serviço `nexofsd` (iniciar/parar/reiniciar, com confirmação).
- **CLI de administração** (`nexofs`) para tudo que a interface gráfica faz, útil para servidores/scripts.
- **Daemon separado da UI** (`nexofsd`) — a sincronização continua rodando mesmo com a janela fechada ([ADR-005](docs/adr/0005-daemon-separado-da-ui.md)).

## Arquitetura

```
┌──────────────┐        socket local        ┌───────────┐
│ nexofs-desktop│◄──────────────────────────►│           │
│   (Tauri/UI)  │                             │           │
└──────────────┘                             │  nexofsd  │◄──── FUSE ────► ponto de montagem
┌──────────────┐        socket local         │ (daemon)  │
│  nexofs (CLI) │◄──────────────────────────►│           │◄──── HTTPS ───► OneDrive / Google Drive
└──────────────┘                             └───────────┘
```

O núcleo (`nexofs-sync-core`) não conhece OneDrive nem Google Drive diretamente — fala apenas com a trait `CloudProvider` (`nexofs-provider-api`), implementada por `nexofs-provider-onedrive` e `nexofs-provider-googledrive`. Todo tráfego externo passa por um *governor* central de taxa/circuit-breaker (`nexofs-api-governor`), e o índice local vive em SQLite com WAL (`nexofs-metadata-store`).

As decisões de design com o *porquê* de cada uma estão documentadas em [`docs/adr/`](docs/adr/) (Architecture Decision Records).

## Requisitos

- Linux com suporte a FUSE 3 (`fuse3` instalado).
- [Rust](https://rustup.rs/) (edição 2021) e Cargo.
- [Node.js](https://nodejs.org/) + npm, apenas para compilar a interface desktop.
- systemd com sessão de usuário (`systemctl --user`), para rodar o daemon como serviço.

## Instalação via pacote pronto

Pacotes `.deb` (Ubuntu/Debian) e `.rpm` (Fedora/RHEL) com tudo num único instalador — daemon (`nexofsd`), CLI (`nexofs`) e interface gráfica (`nexofs-desktop`) —, organizados por versão em [`site/downloads/`](site/downloads/) (também publicados em [GitHub Releases](https://github.com/jerthon/nexofs/releases)).

```bash
# Debian/Ubuntu
sudo apt install ./site/downloads/0.1.4/nexofs_0.1.4-1_amd64.deb

# Fedora/RHEL
sudo dnf install ./site/downloads/0.1.4/nexofs-0.1.4-1.fc40.x86_64.rpm
```

## Build a partir do código-fonte

```bash
# Daemon + CLI
cargo build --release -p nexofsd -p nexofs-cli

# Interface desktop (gera .deb e .rpm em desktop/src-tauri/target/release/bundle/)
cd desktop
npm install
cargo tauri build
```

Pacotes prontos (`.spec`/`debian/rules`) para RPM e DEB — com o daemon, a CLI e a interface gráfica no mesmo instalador — ficam em [`packaging/`](packaging/).

### Google Drive: credenciais do app

O `client_id`/`client_secret` do Google Drive pertencem ao *app* NexoFS, não a cada usuário — o app é registrado uma única vez no Google Cloud Console e as credenciais ficam embutidas no binário em tempo de compilação. Para gerar um build com Google Drive habilitado:

```bash
export NEXOFS_GOOGLEDRIVE_CLIENT_ID="..."
export NEXOFS_GOOGLEDRIVE_CLIENT_SECRET="..."
cargo build --release -p nexofsd
```

Vale também para o `rpmbuild`/`dpkg-buildpackage` local: exporte as variáveis antes de empacotar. Nos instaladores publicados pelo workflow de release, elas vêm dos *secrets* do repositório `NEXOFS_GOOGLEDRIVE_CLIENT_ID` e `NEXOFS_GOOGLEDRIVE_CLIENT_SECRET` — sem eles, o pacote sai com o Google Drive desabilitado e "Adicionar conta" recusa o provedor antes de abrir o navegador.

As mesmas variáveis também funcionam em tempo de *execução* como override (útil para quem quiser usar seu próprio projeto Google Cloud sem recompilar). Detalhes em [ADR-015](docs/adr/0015-google-drive-como-segundo-provedor.md).

## Uso

### Interface desktop

Abra "NexoFS" no menu de aplicativos, clique em **+ Adicionar conta**, escolha o provedor, o ponto de montagem e autentique. A janela some para a bandeja do sistema ao fechar — a sincronização continua em segundo plano via `nexofsd`. O estado do serviço aparece no canto superior direito; a aba **Serviço** mostra o log recente dele e permite iniciá-lo, pará-lo ou reiniciá-lo (equivalente a `systemctl --user start|stop|restart nexofsd.service`). Abrir o app de novo só traz a janela já aberta para a frente.

Se o login de uma conta expirar ou for revogado, o serviço continua no ar e a conta aparece como **Requer login**: use **Entrar novamente** no menu dela e faça login com a mesma conta. A conta volta a montar no mesmo lugar.

Se o serviço iniciar sem internet (ou com o provedor fora do ar), a conta aparece como **Aguardando conexão** e monta sozinha quando a conexão voltar — o serviço tenta de novo a cada 15 segundos. **Tentar agora**, no menu da conta, não espera a próxima tentativa.

No OneDrive, as pastas de grupos e sites adicionadas com **Adicionar atalho a Meus arquivos** aparecem como pastas comuns. O OneDrive não avisa mudanças feitas lá dentro, então o NexoFS relê uma pasta dessas quando você a abre e a última leitura tem mais de 5 minutos. Algumas operações se comportam de forma diferente:

- Apagar arquivos dentro do atalho apaga para todo o grupo, como no OneDrive web. Eles vão para a lixeira do site no SharePoint.
- Para tirar um atalho da sua conta, use **Remover atalho** no OneDrive web. Apagar a pasta localmente (`rm -r` ou esvaziar a lixeira depois de mover o atalho para ela) apaga primeiro o conteúdo do grupo, arquivo por arquivo.
- Renomear o atalho ou movê-lo dentro do seu OneDrive mexe só no atalho.
- Mover algo entre o seu OneDrive e uma pasta de atalho vira cópia + exclusão: o sistema de arquivos responde `EXDEV`, e o `mv` e os gerenciadores de arquivos fazem isso sozinhos.

Para acessar essas pastas, o NexoFS pede a permissão `Files.ReadWrite.All`. Contas conectadas antes dessa mudança aparecem como **Requer login** uma vez, para autorizar a permissão nova.

No Google Drive:

- Uma pasta pode ter dois arquivos com o mesmo nome. Localmente, o segundo aparece como `Nome (2).ext` (e assim por diante); o nome na nuvem não muda.
- O Google aceita `/` em nomes de arquivo, o Linux não. Localmente, a barra aparece como `／`, que é visualmente igual. Ao renomear ou criar pelo NexoFS, o `／` volta a ser `/` na nuvem.
- Documentos, Planilhas e Apresentações do Google aparecem na pasta, mas não abrem pelo NexoFS: abra-os no navegador.
- Se a conta aparecer como **Sem acesso**, o Google está recusando as chamadas da conta. A mensagem do Google aparece logo abaixo da conta; a mais comum é a Drive API desativada no projeto do Google Cloud dono das credenciais, que se resolve ativando a API no link indicado.

### CLI

```bash
nexofs status                                   # visão geral: contas, filas, cache
nexofs accounts-add --provider onedrive         # adiciona conta (abre o navegador p/ login)
nexofs namespaces                               # contas montadas
nexofs pin <namespace_id> <item_id> --recursive # mantém disponível offline
nexofs conflicts                                # conflitos abertos
nexofs conflict-resolve <conflict_id> KEEP_LOCAL
nexofs ignore-rules-export <namespace_id> > exclusoes.txt   # exclusões no formato do .gitignore
nexofs ignore-rules-import <namespace_id> exclusoes.txt     # importa (tudo ou nada; repetidas são puladas)
```

Rode `nexofs --help` para o catálogo completo de comandos.

## Desenvolvimento

```bash
cargo test --workspace       # testes do backend
cd desktop && npm run dev    # UI em modo dev (hot reload)
cd desktop && cargo tauri dev
```
## Licença

[AGPL-3.0-or-later](https://www.gnu.org/licenses/agpl-3.0.html).
