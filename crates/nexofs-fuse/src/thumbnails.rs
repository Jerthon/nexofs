//! Miniaturas geradas pelo provedor, gravadas no cache de miniaturas do
//! freedesktop (`~/.cache/thumbnails`). O gerador de miniaturas do desktop
//! não lê arquivos que não estão nesta máquina, porque gerar a miniatura
//! custaria baixá-los inteiros. Quando ele tenta, o NexoFS pede ao provedor
//! a miniatura pronta, grava no cache e avisa o gerenciador de arquivos,
//! que relê o cache e troca o ícone genérico pela imagem.

use md5::{Digest, Md5};
use nexofs_domain::ItemId;
use nexofs_sync_core::{IndexedItem, SyncCore};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC};
use std::collections::{HashSet, VecDeque};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Tamanhos da especificação: o Nautilus usa `large` e o Dolphin, no zoom
/// padrão, `normal`. O Dolphin só procura no diretório do tamanho que quer.
const SIZES: [(u32, &str); 2] = [(128, "normal"), (256, "large")];
const PROVIDER_SIDE: u32 = 256;
const WORKERS: usize = 4;

/// O que `g_filename_to_uri` do GLib deixa sem codificar. O nome de cada
/// miniatura é o md5 da URI, então ela precisa sair igual byte a byte.
const URI_PATH: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'!')
    .remove(b'$')
    .remove(b'&')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')')
    .remove(b'*')
    .remove(b'+')
    .remove(b',')
    .remove(b'-')
    .remove(b'.')
    .remove(b'/')
    .remove(b':')
    .remove(b'=')
    .remove(b'@')
    .remove(b'_')
    .remove(b'~');

pub fn file_uri(path: &Path) -> String {
    format!("file://{}", percent_encoding::percent_encode(path.as_os_str().as_bytes(), URI_PATH))
}

/// O mtime que o sistema de arquivos informa; a miniatura só vale enquanto
/// o `Thumb::MTime` dela for igual a ele.
fn reported_mtime(item: &IndexedItem) -> u64 {
    item.modified_at_unix().filter(|t| *t >= 0).unwrap_or(0) as u64
}

pub struct Thumbnails {
    cache_dir: PathBuf,
    mountpoint: PathBuf,
    queue: Mutex<Queue>,
}

#[derive(Default)]
struct Queue {
    pending: VecDeque<ItemId>,
    queued: HashSet<ItemId>,
    /// Arquivos já resolvidos nesta sessão, com o mtime da vez. Sem isso, um
    /// gerenciador que pedisse de novo depois do aviso receberia outro
    /// aviso, e assim por diante.
    settled: HashSet<(ItemId, u64)>,
    workers: usize,
}

impl Thumbnails {
    pub fn new(cache_dir: PathBuf, mountpoint: PathBuf) -> Self {
        Self { cache_dir, mountpoint, queue: Mutex::new(Queue::default()) }
    }

    /// Chamado quando um gerador de miniaturas do desktop abre um arquivo
    /// que não está nesta máquina. Não espera: o gerador recebe a recusa na
    /// hora e a miniatura do provedor chega depois, pelo aviso.
    pub fn request(self: &Arc<Self>, core: &Arc<SyncCore>, item_id: ItemId) {
        let mut queue = self.queue.lock().expect("lock síncrono");
        if !queue.queued.insert(item_id) {
            return;
        }
        queue.pending.push_back(item_id);
        if queue.workers < WORKERS {
            queue.workers += 1;
            let (this, core) = (self.clone(), core.clone());
            tokio::spawn(async move { this.work(core).await });
        }
    }

    async fn work(self: Arc<Self>, core: Arc<SyncCore>) {
        loop {
            let item_id = {
                let mut queue = self.queue.lock().expect("lock síncrono");
                let Some(item_id) = queue.pending.pop_front() else {
                    queue.workers -= 1;
                    return;
                };
                queue.queued.remove(&item_id);
                item_id
            };
            if let Err(err) = self.serve(&core, item_id).await {
                tracing::debug!(%err, "miniatura do provedor não ficou disponível");
            }
        }
    }

    async fn serve(&self, core: &SyncCore, item_id: ItemId) -> anyhow::Result<()> {
        let Some(item) = core.get_item(item_id).await? else {
            return Ok(());
        };
        let key = (item_id, reported_mtime(&item));
        if self.queue.lock().expect("lock síncrono").settled.contains(&key) {
            return Ok(());
        }
        let path = self.mountpoint.join(core.item_relative_path(item_id).await?);
        let uri = file_uri(&path);

        // Já no cache: o gerenciador leu as informações do arquivo antes de
        // a miniatura chegar e só precisa do aviso.
        if !self.is_cached(&uri, key.1) {
            let Some(image) = core.fetch_thumbnail(item_id, PROVIDER_SIDE).await? else {
                self.queue.lock().expect("lock síncrono").settled.insert(key);
                return Ok(());
            };
            let cache_dir = self.cache_dir.clone();
            let uri = uri.clone();
            tokio::task::spawn_blocking(move || write_thumbnails(&cache_dir, &uri, key.1, &image)).await??;
        }
        self.queue.lock().expect("lock síncrono").settled.insert(key);
        tokio::task::spawn_blocking(move || announce(&path)).await??;
        Ok(())
    }

    fn is_cached(&self, uri: &str, mtime: u64) -> bool {
        SIZES.iter().all(|(_, dir)| thumbnail_text(&thumbnail_path(&self.cache_dir, dir, uri), "Thumb::MTime").is_some_and(|t| t == mtime.to_string()))
    }
}

fn thumbnail_path(cache_dir: &Path, size_dir: &str, uri: &str) -> PathBuf {
    cache_dir.join(size_dir).join(format!("{:x}.png", Md5::digest(uri.as_bytes())))
}

fn thumbnail_text(path: &Path, keyword: &str) -> Option<String> {
    let reader = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).ok()?)).read_info().ok()?;
    reader.info().uncompressed_latin1_text.iter().find(|chunk| chunk.keyword == keyword).map(|chunk| chunk.text.clone())
}

fn write_thumbnails(cache_dir: &Path, uri: &str, mtime: u64, image: &[u8]) -> anyhow::Result<()> {
    let image = image::load_from_memory(image)?;
    for (side, size_dir) in SIZES {
        let resized = if image.width() > side || image.height() > side { image.thumbnail(side, side) } else { image.clone() };
        let (width, height) = (resized.width(), resized.height());
        let (pixels, color) = if resized.color().has_alpha() {
            (resized.into_rgba8().into_raw(), png::ColorType::Rgba)
        } else {
            (resized.into_rgb8().into_raw(), png::ColorType::Rgb)
        };

        let mut encoded = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut encoded, width, height);
            encoder.set_color(color);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.add_text_chunk("Thumb::URI".to_string(), uri.to_string())?;
            encoder.add_text_chunk("Thumb::MTime".to_string(), mtime.to_string())?;
            encoder.add_text_chunk("Software".to_string(), "NexoFS".to_string())?;
            encoder.write_header()?.write_image_data(&pixels)?;
        }

        // A especificação pede o diretório 0700, o arquivo 0600 (o padrão do
        // `NamedTempFile`) e a troca atômica, para ninguém ler uma miniatura
        // pela metade.
        let target = thumbnail_path(cache_dir, size_dir, uri);
        let dir = target.parent().expect("o caminho da miniatura tem diretório");
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        std::io::Write::write_all(&mut temp, &encoded)?;
        temp.persist(target)?;
    }
    Ok(())
}

/// Regrava a mesma data no arquivo pela própria montagem. Nada muda, mas o
/// kernel avisa quem observa a pasta (inotify), e o Nautilus e o Dolphin
/// releem as informações do arquivo, agora com a miniatura no cache. Sem
/// isso ela só apareceria ao reabrir a pasta: depois de uma falha, o
/// Nautilus não consulta o cache de novo.
fn announce(path: &Path) -> std::io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    let times = [
        libc::timespec { tv_sec: metadata.atime(), tv_nsec: metadata.atime_nsec() },
        libc::timespec { tv_sec: metadata.mtime(), tv_nsec: metadata.mtime_nsec() },
    ];
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: `path` é uma string C válida e `times` tem as duas posições
    // que `utimensat` lê.
    if unsafe { libc::utimensat(libc::AT_FDCWD, path.as_ptr(), times.as_ptr(), libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Apaga as miniaturas de arquivos desta montagem, inclusive as que o
/// próprio desktop gerou e as de falha. Usado ao remover a conta, para
/// não deixar no disco a prévia de documentos que saíram do NexoFS.
pub fn remove_thumbnails_under(cache_dir: &Path, mountpoint: &Path) -> usize {
    let mut dirs: Vec<PathBuf> = ["normal", "large", "x-large", "xx-large"].iter().map(|size| cache_dir.join(size)).collect();
    dirs.extend(failure_dirs(cache_dir));
    remove_matching(&dirs, mountpoint)
}

/// Apaga as marcas de falha que o desktop gravou para arquivos desta
/// montagem. A falha era a recusa do NexoFS a um arquivo não baixado, e o
/// Nautilus não tenta de novo um arquivo marcado: sem a marca, ele tenta, e
/// a tentativa traz a miniatura do provedor.
pub fn forget_failures_under(cache_dir: &Path, mountpoint: &Path) -> usize {
    remove_matching(&failure_dirs(cache_dir), mountpoint)
}

fn failure_dirs(cache_dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(cache_dir.join("fail")).map(|entries| entries.flatten().map(|entry| entry.path()).collect()).unwrap_or_default()
}

fn remove_matching(dirs: &[PathBuf], mountpoint: &Path) -> usize {
    let prefix = format!("{}/", file_uri(mountpoint));
    let mut removed = 0;
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for path in entries.flatten().map(|entry| entry.path()) {
            let belongs = thumbnail_text(&path, "Thumb::URI").is_some_and(|uri| uri.starts_with(&prefix));
            if belongs && std::fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_match_the_ones_glib_writes() {
        assert_eq!(file_uri(Path::new("/home/u/Onedrive/Relatório Final (v2).pdf")), "file:///home/u/Onedrive/Relat%C3%B3rio%20Final%20(v2).pdf");
        assert_eq!(file_uri(Path::new("/home/u/a&b,c@d=e+f~g$h!i'j*k:l.txt")), "file:///home/u/a&b,c@d=e+f~g$h!i'j*k:l.txt");
        assert_eq!(file_uri(Path::new("/home/u/#1 [rascunho]; 50%?.docx")), "file:///home/u/%231%20%5Brascunho%5D%3B%2050%25%3F.docx");
    }

    fn jpeg(width: u32, height: u32) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(width, height).write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
        out.into_inner()
    }

    #[test]
    fn the_provider_image_is_saved_in_both_sizes_with_what_the_desktop_checks() {
        let cache = tempfile::tempdir().unwrap();
        let uri = "file:///home/u/Onedrive/Fotos/praia.jpg";
        write_thumbnails(cache.path(), uri, 1_700_000_000, &jpeg(400, 300)).unwrap();

        for (side, dir) in SIZES {
            let path = thumbnail_path(cache.path(), dir, uri);
            assert_eq!(thumbnail_text(&path, "Thumb::URI").as_deref(), Some(uri));
            assert_eq!(thumbnail_text(&path, "Thumb::MTime").as_deref(), Some("1700000000"));
            let image = image::open(&path).unwrap();
            assert_eq!(image.width().max(image.height()), side, "{dir}");
            assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        }
        assert_eq!(std::fs::metadata(cache.path().join("large")).unwrap().mode() & 0o777, 0o700);
    }

    #[test]
    fn removing_an_account_removes_only_its_thumbnails() {
        let cache = tempfile::tempdir().unwrap();
        let ours = "file:///home/u/Onedrive/Fotos/praia.jpg";
        let theirs = "file:///home/u/Onedrive%20Antigo/praia.jpg";
        write_thumbnails(cache.path(), ours, 1, &jpeg(10, 10)).unwrap();
        write_thumbnails(cache.path(), theirs, 1, &jpeg(10, 10)).unwrap();
        let failed = cache.path().join("fail/gnome-thumbnail-factory");
        std::fs::create_dir_all(&failed).unwrap();
        std::fs::copy(thumbnail_path(cache.path(), "normal", ours), failed.join("x.png")).unwrap();

        assert_eq!(remove_thumbnails_under(cache.path(), Path::new("/home/u/Onedrive")), 3);
        assert!(thumbnail_path(cache.path(), "large", theirs).exists());
        assert!(!failed.join("x.png").exists());
    }

    #[test]
    fn mounting_forgets_only_the_failures_of_this_mount() {
        let cache = tempfile::tempdir().unwrap();
        let ours = "file:///home/u/Onedrive/Fotos/praia.jpg";
        let theirs = "file:///home/u/Imagens/praia.jpg";
        write_thumbnails(cache.path(), ours, 1, &jpeg(10, 10)).unwrap();
        write_thumbnails(cache.path(), theirs, 1, &jpeg(10, 10)).unwrap();
        let failed = cache.path().join("fail/gnome-thumbnail-factory");
        std::fs::create_dir_all(&failed).unwrap();
        std::fs::copy(thumbnail_path(cache.path(), "normal", ours), failed.join("nossa.png")).unwrap();
        std::fs::copy(thumbnail_path(cache.path(), "normal", theirs), failed.join("outra.png")).unwrap();

        assert_eq!(forget_failures_under(cache.path(), Path::new("/home/u/Onedrive")), 1);
        assert!(failed.join("outra.png").exists());
        assert!(thumbnail_path(cache.path(), "large", ours).exists(), "a miniatura boa continua");
    }
}
