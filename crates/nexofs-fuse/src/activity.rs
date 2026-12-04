//! Detecção de atividade "browser-aware" (FR-ACT-002/003/005). O FUSE
//! entrega o PID do processo chamador em cada request; correlacionamos com
//! `/proc/{pid}/comm` para diferenciar um gerenciador de arquivos real de
//! um thumbnailer/indexador em segundo plano.
//!
//! Limitação reconhecida na própria SPEC (§6.4): não existe forma portável
//! de detectar "janela visível" — o fallback é classificar por nome de
//! processo, com viés a favor de tratar o desconhecido como interativo (um
//! falso positivo aqui só custa uma consulta incremental extra; um falso
//! negativo esconderia atividade real do usuário).

use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityPolicy {
    /// FR-ACT-005: só processos de gerenciador de arquivos conhecidos
    /// disparam verificação incremental — padrão.
    BrowserAware,
    /// Qualquer acesso interativo (exceto indexadores conhecidos) dispara.
    AnyAccess,
    /// Nunca dispara por atividade — só o timer periódico e o refresh manual.
    Manual,
}

impl ActivityPolicy {
    pub fn from_env() -> Self {
        match std::env::var("NEXOFS_ACTIVITY_POLICY").as_deref() {
            Ok("any-access") => Self::AnyAccess,
            Ok("manual") => Self::Manual,
            _ => Self::BrowserAware,
        }
    }
}

/// Nomes vistos em `/proc/{pid}/comm` (15 bytes, truncado pelo kernel) para
/// gerenciadores de arquivos comuns em GNOME/KDE (PRD §13.1).
const KNOWN_FILE_MANAGERS: &[&str] = &["nautilus", "dolphin", "nemo", "thunar", "pcmanfm", "pcmanfm-qt", "files"];

/// Thumbnailers e indexadores conhecidos — nunca devem manter refresh
/// contínuo ativo (FR-ACT-003).
const KNOWN_BACKGROUND_INDEXERS: &[&str] = &[
    "tracker-extract",
    "tracker-miner-f",
    "baloo_file",
    "baloo_file_extr",
    "tumblerd",
    "gvfsd-metadata",
    "gvfs-udisks2-vo",
    "evince-thumbnai",
];

fn process_comm(pid: u32) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .map(|s| s.trim().to_string())
}

/// Decide se esta chamada deve contar como atividade interativa, segundo a
/// política ativa. `pid = 0` (contexto sem processo associado, ex.: kernel)
/// nunca é tratado como interativo.
pub fn is_interactive(pid: u32, policy: ActivityPolicy) -> bool {
    if pid == 0 {
        return false;
    }

    match policy {
        ActivityPolicy::Manual => false,
        ActivityPolicy::AnyAccess => !matches!(process_comm(pid), Some(name) if is_background_indexer(&name)),
        ActivityPolicy::BrowserAware => match process_comm(pid) {
            Some(name) if is_background_indexer(&name) => false,
            Some(name) if is_known_file_manager(&name) => true,
            // Nome desconhecido (editor, terminal, IDE...): trata como
            // interativo — o custo de um falso positivo é uma consulta a
            // mais, nunca perda de atualização.
            Some(_) | None => true,
        },
    }
}

fn is_known_file_manager(name: &str) -> bool {
    KNOWN_FILE_MANAGERS.iter().any(|known| name.eq_ignore_ascii_case(known))
}

fn is_background_indexer(name: &str) -> bool {
    KNOWN_BACKGROUND_INDEXERS.iter().any(|known| name.eq_ignore_ascii_case(known))
}

/// Geradores de miniatura e extratores de conteúdo leem arquivos por conta
/// própria assim que uma pasta aparece na tela. Baixar cada um deles para
/// isso custa a banda e o disco de baixar a pasta inteira (no KDE, até das
/// subpastas, para a miniatura da pasta). Usa a linha de comando e não o
/// `comm`: o worker de miniaturas do KDE é um `kioworker` genérico com o
/// plugin `thumbnail.so` no argumento, e o FUSE entrega o id da thread, cujo
/// `comm` pode ser o nome de qualquer thread.
pub fn background_reader(pid: u32) -> Option<BackgroundReader> {
    let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return None;
    };
    let args: Vec<String> = cmdline
        .split(|byte| *byte == 0)
        .filter(|arg| !arg.is_empty())
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect();
    classify_background_reader(&args)
}

/// Só o gerador de miniaturas recebe a miniatura do provedor: o indexador
/// percorre o drive inteiro, e pedir uma por arquivo dele seria baixar
/// miniaturas que ninguém vai ver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundReader {
    Thumbnailer,
    Indexer,
}

fn classify_background_reader(args: &[String]) -> Option<BackgroundReader> {
    let basename = |arg: &String| arg.rsplit('/').next().unwrap_or_default().to_ascii_lowercase();
    let program = args.first().map(basename)?;
    let kio_thumbnailer = (program.starts_with("kioworker") || program.starts_with("kioslave"))
        && args.iter().skip(1).map(basename).any(|arg| arg.starts_with("thumbnail"));
    if program.contains("thumbnail") || kio_thumbnailer || program == "tumblerd" {
        return Some(BackgroundReader::Thumbnailer);
    }
    let indexer = program == "baloo_file_extractor" || program.starts_with("tracker-extract") || program.starts_with("localsearch-extractor");
    indexer.then_some(BackgroundReader::Indexer)
}

pub fn cached_policy() -> ActivityPolicy {
    static POLICY: OnceLock<ActivityPolicy> = OnceLock::new();
    *POLICY.get_or_init(ActivityPolicy::from_env)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_policy_never_interactive() {
        assert!(!is_interactive(std::process::id(), ActivityPolicy::Manual));
    }

    #[test]
    fn zero_pid_is_never_interactive() {
        assert!(!is_interactive(0, ActivityPolicy::BrowserAware));
        assert!(!is_interactive(0, ActivityPolicy::AnyAccess));
    }

    #[test]
    fn unknown_process_defaults_to_interactive_under_browser_aware() {
        // O processo de teste atual (ex.: o binário de testes do cargo) não
        // está nas listas conhecidas — deve ser tratado como interativo.
        assert!(is_interactive(std::process::id(), ActivityPolicy::BrowserAware));
    }

    fn args(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_string).collect()
    }

    #[test]
    fn thumbnailers_and_content_extractors_read_in_background() {
        for line in [
            "/usr/libexec/kf6/kioworker /usr/lib64/qt6/plugins/kf6/kio/thumbnail.so thumbnail local:/run/user/1000/dolphin.socket",
            "/usr/bin/gdk-pixbuf-thumbnailer -s 256 /home/u/a.png /tmp/out.png",
            "/usr/bin/totem-video-thumbnailer -s 256 /home/u/a.mp4 /tmp/out.png",
            "/usr/bin/gsf-office-thumbnailer -i /home/u/a.docx -o /tmp/out.png -s 256",
            "/usr/lib/tumbler-1/tumblerd",
        ] {
            assert_eq!(classify_background_reader(&args(line)), Some(BackgroundReader::Thumbnailer), "{line}");
        }
        for line in ["/usr/libexec/baloo_file_extractor", "/usr/libexec/tracker-extract-3", "/usr/libexec/localsearch-extractor-3"] {
            assert_eq!(classify_background_reader(&args(line)), Some(BackgroundReader::Indexer), "{line}");
        }
    }

    #[test]
    fn people_opening_files_are_never_mistaken_for_thumbnailers() {
        for line in [
            "/usr/bin/dolphin",
            "/usr/libexec/kf6/kioworker /usr/lib64/qt6/plugins/kf6/kio/file.so file local:/run/user/1000/dolphin.socket",
            "/usr/bin/okular /home/u/Onedrive/thumbnail-guide.pdf",
            "/usr/bin/cp /home/u/Onedrive/a.mp4 /tmp",
        ] {
            assert_eq!(classify_background_reader(&args(line)), None, "{line}");
        }
        assert_eq!(classify_background_reader(&[]), None);
    }

    #[test]
    fn known_indexer_name_is_never_interactive_regardless_of_policy() {
        assert!(!is_background_indexer("nautilus"));
        assert!(is_background_indexer("tracker-extract"));
        assert!(is_known_file_manager("dolphin"));
    }
}
