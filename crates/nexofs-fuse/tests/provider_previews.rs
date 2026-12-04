//! Miniaturas do provedor para arquivos que não estão nesta máquina. O nome
//! deste arquivo não leva "thumbnail": o binário do teste seria tomado por
//! um gerador de miniaturas.

mod common;

use common::{account_ctx, create_folder, mount, upload};
use md5::{Digest, Md5};
use nexofs_provider_api::CloudProvider;
use nexofs_provider_fake::FakeProvider;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn read_as_thumbnailer(path: &Path) -> std::process::Output {
    use std::os::unix::process::CommandExt;
    std::process::Command::new("cat").arg0("gdk-pixbuf-thumbnailer").arg(path).output().unwrap()
}

fn jpeg(width: u32, height: u32) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(width, height).write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
    out.into_inner()
}

/// O caminho de teste só tem caracteres que a URI não codifica.
fn cached_thumbnail(cache_dir: &Path, size_dir: &str, file: &Path) -> PathBuf {
    let uri = format!("file://{}", file.display());
    cache_dir.join(size_dir).join(format!("{:x}.png", Md5::digest(uri.as_bytes())))
}

fn png_text(path: &Path, keyword: &str) -> Option<String> {
    let reader = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).ok()?)).read_info().ok()?;
    reader.info().uncompressed_latin1_text.iter().find(|chunk| chunk.keyword == keyword).map(|chunk| chunk.text.clone())
}

/// Observa a pasta como o Nautilus e o Dolphin observam.
struct FolderWatch(i32);

impl FolderWatch {
    fn new(dir: &Path) -> Self {
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        assert!(fd >= 0);
        let dir = std::ffi::CString::new(dir.as_os_str().as_bytes()).unwrap();
        assert!(unsafe { libc::inotify_add_watch(fd, dir.as_ptr(), libc::IN_ATTRIB) } >= 0);
        Self(fd)
    }

    /// Quantos avisos de atributo o arquivo `name` recebeu dentro do prazo.
    fn attribute_changes(&self, name: &str, within: Duration) -> usize {
        let deadline = Instant::now() + within;
        let mut seen = 0;
        let mut buf = [0u8; 4096];
        while Instant::now() < deadline {
            let n = unsafe { libc::read(self.0, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            let mut offset = 0;
            while offset < n as usize {
                let event = unsafe { &*(buf.as_ptr().add(offset) as *const libc::inotify_event) };
                let header = std::mem::size_of::<libc::inotify_event>();
                let raw_name = &buf[offset + header..offset + header + event.len as usize];
                let event_name = raw_name.split(|b| *b == 0).next().unwrap_or_default();
                if event_name == name.as_bytes() {
                    seen += 1;
                }
                offset += header + event.len as usize;
            }
        }
        seen
    }
}

impl Drop for FolderWatch {
    fn drop(&mut self) {
        unsafe { libc::close(self.0) };
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_thumbnailer_gets_the_providers_preview_without_downloading_the_file() {
    let fake = Arc::new(FakeProvider::new());
    let namespace = fake.list_namespaces(&account_ctx()).await.unwrap()[0].remote_namespace_id.clone();
    let photos = create_folder(fake.as_ref(), &namespace, "Fotos").await;
    upload(fake.as_ref(), &namespace, &photos, "praia.jpg", b"foto original, nunca baixada").await;
    fake.serve_thumbnails(jpeg(512, 384), Duration::from_millis(200));

    let fs = mount(fake.clone(), &namespace).await;
    let file = fs.mountpoint.join("Fotos/praia.jpg");
    let cache_dir = fs.thumbnail_cache_dir.clone();
    let (refused_in, announcements, mtime) = blocking({
        let file = file.clone();
        move || {
            let watch = FolderWatch::new(file.parent().unwrap());
            let started = Instant::now();
            let thumbnailer = read_as_thumbnailer(&file);
            assert!(!thumbnailer.status.success(), "o gerador de miniaturas leu um arquivo que não estava baixado");
            let refused_in = started.elapsed();
            (refused_in, watch.attribute_changes("praia.jpg", Duration::from_secs(3)), std::fs::metadata(&file).unwrap().mtime())
        }
    })
    .await;

    assert!(refused_in < Duration::from_millis(150), "o gerador esperou a miniatura do provedor: {refused_in:?}");
    assert_eq!(announcements, 1, "o gerenciador de arquivos deveria ser avisado uma vez");
    for (side, size_dir) in [(128, "normal"), (256, "large")] {
        let thumbnail = cached_thumbnail(&cache_dir, size_dir, &file);
        assert_eq!(png_text(&thumbnail, "Thumb::MTime"), Some(mtime.to_string()), "{size_dir}");
        let image = image::open(&thumbnail).unwrap();
        assert_eq!((image.width(), image.height()), (side, side * 3 / 4), "{size_dir}");
    }
    assert_eq!(fake.download_count(), 0);

    // Um gerenciador que pede de novo depois do aviso não pode receber
    // outro aviso, senão os dois ficariam nisso para sempre.
    let repeated = blocking(move || {
        let watch = FolderWatch::new(file.parent().unwrap());
        assert!(!read_as_thumbnailer(&file).status.success());
        watch.attribute_changes("praia.jpg", Duration::from_secs(1))
    })
    .await;
    assert_eq!(repeated, 0);
    assert_eq!(fake.download_count(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_preview_from_the_provider_nothing_is_announced() {
    let fake = Arc::new(FakeProvider::new());
    let namespace = fake.list_namespaces(&account_ctx()).await.unwrap()[0].remote_namespace_id.clone();
    let docs = create_folder(fake.as_ref(), &namespace, "Docs").await;
    upload(fake.as_ref(), &namespace, &docs, "dados.bin", b"sem miniatura").await;

    let fs = mount(fake.clone(), &namespace).await;
    let file = fs.mountpoint.join("Docs/dados.bin");
    let announcements = blocking(move || {
        let watch = FolderWatch::new(file.parent().unwrap());
        assert!(!read_as_thumbnailer(&file).status.success());
        watch.attribute_changes("dados.bin", Duration::from_secs(1))
    })
    .await;

    assert_eq!(announcements, 0);
    assert!(!fs.thumbnail_cache_dir.exists());
    assert_eq!(fake.download_count(), 0);
}
