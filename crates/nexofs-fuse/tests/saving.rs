//! Salvar do jeito que os editores salvam. O LibreOffice e o GLib (gedit,
//! Editor de Texto do GNOME) gravam num arquivo temporário e renomeiam por
//! cima do original; o LibreOffice ainda apaga e recria o arquivo de trava
//! a cada salvamento e recusa salvar se a hora de modificação mudou desde
//! que ele mesmo salvou.

mod common;

use common::{account_ctx, create_folder, mount, upload};
use nexofs_provider_api::CloudProvider;
use nexofs_provider_fake::FakeProvider;
use std::ffi::CString;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

fn c_path(path: &Path) -> CString {
    CString::new(path.as_os_str().as_bytes()).unwrap()
}

/// `AT_STATX_FORCE_SYNC` pula o cache de atributos do kernel e pergunta ao
/// sistema de arquivos, como um `stat` feito depois do cache expirar.
fn mtime(path: &Path) -> i64 {
    let mut stx: libc::statx = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statx(libc::AT_FDCWD, c_path(path).as_ptr(), libc::AT_STATX_FORCE_SYNC, libc::STATX_MTIME, &mut stx) };
    assert_eq!(rc, 0, "{}", std::io::Error::last_os_error());
    stx.stx_mtime.tv_sec
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f).await.unwrap()
}

async fn namespace_of(fake: &FakeProvider) -> String {
    fake.list_namespaces(&account_ctx()).await.unwrap()[0].remote_namespace_id.clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn saving_through_a_temporary_file_updates_the_same_cloud_file() {
    let fake = Arc::new(FakeProvider::new());
    let namespace = namespace_of(&fake).await;
    let docs = create_folder(fake.as_ref(), &namespace, "Docs").await;
    let original = upload(fake.as_ref(), &namespace, &docs, "relatorio.txt", b"versao 1").await;

    let fs = mount(fake.clone(), &namespace).await;
    let dir = fs.mountpoint.join("Docs");
    let (content, names) = blocking(move || {
        assert_eq!(std::fs::read(dir.join("relatorio.txt")).unwrap(), b"versao 1");
        std::fs::write(dir.join("lu1234.tmp"), b"versao 2").unwrap();
        std::fs::rename(dir.join("lu1234.tmp"), dir.join("relatorio.txt")).unwrap();
        (std::fs::read(dir.join("relatorio.txt")).unwrap(), names_in(&dir))
    })
    .await;

    assert_eq!(content, b"versao 2");
    assert_eq!(names, ["relatorio.txt"]);

    fs.core.dispatch_pending_operations().await.unwrap();
    // O mesmo arquivo da nuvem ganha uma versão nova: o histórico de versões
    // e os links de compartilhamento continuam valendo.
    assert_eq!(
        fake.children_of(&namespace, docs.as_ref()),
        [("relatorio.txt".to_string(), original.0.clone(), b"versao 2".to_vec())]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn renaming_over_a_file_while_the_temporary_is_still_open() {
    let fake = Arc::new(FakeProvider::new());
    let namespace = namespace_of(&fake).await;
    let docs = create_folder(fake.as_ref(), &namespace, "Docs").await;
    upload(fake.as_ref(), &namespace, &docs, "notas.txt", b"antes").await;

    let fs = mount(fake.clone(), &namespace).await;
    let dir = fs.mountpoint.join("Docs");
    let content = blocking(move || {
        // O GLib renomeia antes de fechar o descritor do temporário.
        let temp = dir.join(".goutputstream-AB12CD");
        let mut file = std::fs::File::create(&temp).unwrap();
        file.write_all(b"depois").unwrap();
        file.sync_all().unwrap();
        std::fs::rename(&temp, dir.join("notas.txt")).unwrap();
        file.write_all(b"!").unwrap();
        drop(file);
        std::fs::read(dir.join("notas.txt")).unwrap()
    })
    .await;

    assert_eq!(content, b"depois!");
    fs.core.dispatch_pending_operations().await.unwrap();
    let in_cloud: Vec<_> = fake.children_of(&namespace, docs.as_ref()).into_iter().map(|(name, _, content)| (name, content)).collect();
    assert_eq!(in_cloud, [("notas.txt".to_string(), b"depois!".to_vec())]);
}

#[tokio::test(flavor = "multi_thread")]
async fn rename_noreplace_keeps_the_existing_file() {
    let fake = Arc::new(FakeProvider::new());
    let namespace = namespace_of(&fake).await;
    let docs = create_folder(fake.as_ref(), &namespace, "Docs").await;
    upload(fake.as_ref(), &namespace, &docs, "a.txt", b"a").await;
    upload(fake.as_ref(), &namespace, &docs, "b.txt", b"b").await;

    let fs = mount(fake.clone(), &namespace).await;
    let dir = fs.mountpoint.join("Docs");
    let (error, a, b) = blocking(move || {
        let (from, to) = (c_path(&dir.join("a.txt")), c_path(&dir.join("b.txt")));
        let rc = unsafe { libc::renameat2(libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), libc::RENAME_NOREPLACE) };
        let error = (rc != 0).then(|| std::io::Error::last_os_error().raw_os_error());
        (error, std::fs::read(dir.join("a.txt")).unwrap(), std::fs::read(dir.join("b.txt")).unwrap())
    })
    .await;

    assert_eq!(error, Some(Some(libc::EEXIST)));
    assert_eq!((a.as_slice(), b.as_slice()), (b"a".as_slice(), b"b".as_slice()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_can_be_created_again_right_after_being_deleted() {
    let fake = Arc::new(FakeProvider::new());
    let namespace = namespace_of(&fake).await;
    let docs = create_folder(fake.as_ref(), &namespace, "Docs").await;

    let fs = mount(fake.clone(), &namespace).await;
    let lock: PathBuf = fs.mountpoint.join("Docs/.~lock.relatorio.odt#");
    blocking({
        let lock = lock.clone();
        move || std::fs::write(lock, b"dono 1").unwrap()
    })
    .await;
    fs.core.dispatch_pending_operations().await.unwrap();
    assert_eq!(fake.children_of(&namespace, docs.as_ref()).len(), 1, "a trava deveria ter subido para a nuvem");

    let content = blocking({
        let lock = lock.clone();
        move || {
            std::fs::remove_file(&lock).unwrap();
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&lock).unwrap();
            file.write_all(b"dono 2").unwrap();
            drop(file);
            std::fs::read(&lock).unwrap()
        }
    })
    .await;
    assert_eq!(content, b"dono 2");

    fs.core.dispatch_pending_operations().await.unwrap();
    fs.core.dispatch_pending_operations().await.unwrap();
    let in_cloud: Vec<_> = fake.children_of(&namespace, docs.as_ref()).into_iter().map(|(name, _, content)| (name, content)).collect();
    assert_eq!(in_cloud, [(".~lock.relatorio.odt#".to_string(), b"dono 2".to_vec())]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_modification_time_does_not_change_when_the_upload_finishes() {
    let fake = Arc::new(FakeProvider::new());
    let namespace = namespace_of(&fake).await;
    let docs = create_folder(fake.as_ref(), &namespace, "Docs").await;
    upload(fake.as_ref(), &namespace, &docs, "relatorio.txt", b"versao 1").await;

    let fs = mount(fake.clone(), &namespace).await;
    let file = fs.mountpoint.join("Docs/relatorio.txt");

    // O LibreOffice abre o documento para leitura e escrita sem gravar nada.
    let opened_at = blocking({
        let file = file.clone();
        move || {
            let before = mtime(&file);
            drop(std::fs::OpenOptions::new().read(true).write(true).open(&file).unwrap());
            before
        }
    })
    .await;
    fs.core.dispatch_pending_operations().await.unwrap();
    assert_eq!(blocking({ let file = file.clone(); move || mtime(&file) }).await, opened_at);

    let saved_at = blocking({
        let file = file.clone();
        move || {
            let temp = file.with_file_name("lu5678.tmp");
            std::fs::write(&temp, b"versao 2").unwrap();
            std::fs::rename(&temp, &file).unwrap();
            mtime(&file)
        }
    })
    .await;
    assert_ne!(saved_at, opened_at, "salvar deveria mudar a hora de modificação");
    fs.core.dispatch_pending_operations().await.unwrap();
    assert_eq!(blocking(move || mtime(&file)).await, saved_at);
}

#[tokio::test(flavor = "multi_thread")]
async fn opening_a_cloud_file_for_writing_keeps_its_content() {
    let fake = Arc::new(FakeProvider::new());
    let namespace = namespace_of(&fake).await;
    let docs = create_folder(fake.as_ref(), &namespace, "Docs").await;
    upload(fake.as_ref(), &namespace, &docs, "relatorio.txt", b"versao 1").await;

    let fs = mount(fake.clone(), &namespace).await;
    let file = fs.mountpoint.join("Docs/relatorio.txt");
    let read_back = blocking(move || {
        let mut opened = std::fs::OpenOptions::new().read(true).write(true).open(&file).unwrap();
        let mut content = Vec::new();
        std::io::Read::read_to_end(&mut opened, &mut content).unwrap();
        content
    })
    .await;

    assert_eq!(read_back, b"versao 1");
    fs.core.dispatch_pending_operations().await.unwrap();
    let in_cloud: Vec<_> = fake.children_of(&namespace, docs.as_ref()).into_iter().map(|(name, _, content)| (name, content)).collect();
    assert_eq!(in_cloud, [("relatorio.txt".to_string(), b"versao 1".to_vec())]);
}

#[tokio::test(flavor = "multi_thread")]
async fn moving_a_cloud_file_over_another_replaces_it_without_downloading() {
    let fake = Arc::new(FakeProvider::new());
    let namespace = namespace_of(&fake).await;
    let docs = create_folder(fake.as_ref(), &namespace, "Docs").await;
    upload(fake.as_ref(), &namespace, &docs, "novo.txt", b"novo").await;
    upload(fake.as_ref(), &namespace, &docs, "antigo.txt", b"antigo").await;

    let fs = mount(fake.clone(), &namespace).await;
    let dir = fs.mountpoint.join("Docs");
    let names = blocking(move || {
        std::fs::rename(dir.join("novo.txt"), dir.join("antigo.txt")).unwrap();
        names_in(&dir)
    })
    .await;
    assert_eq!(names, ["antigo.txt"]);
    assert_eq!(fake.download_count(), 0);

    fs.core.dispatch_pending_operations().await.unwrap();
    let in_cloud: Vec<_> = fake.children_of(&namespace, docs.as_ref()).into_iter().map(|(name, _, content)| (name, content)).collect();
    assert_eq!(in_cloud, [("antigo.txt".to_string(), b"novo".to_vec())]);
}

#[tokio::test(flavor = "multi_thread")]
async fn moving_a_folder_over_an_empty_one_replaces_it() {
    let fake = Arc::new(FakeProvider::new());
    let namespace = namespace_of(&fake).await;
    let root_listing = create_folder(fake.as_ref(), &namespace, "Fotos").await;
    upload(fake.as_ref(), &namespace, &root_listing, "praia.jpg", b"praia").await;
    create_folder(fake.as_ref(), &namespace, "Album").await;

    let fs = mount(fake.clone(), &namespace).await;
    let root = fs.mountpoint.clone();
    let (names, inside) = blocking(move || {
        std::fs::rename(root.join("Fotos"), root.join("Album")).unwrap();
        (names_in(&root), names_in(&root.join("Album")))
    })
    .await;
    assert_eq!((names.as_slice(), inside.as_slice()), (["Album".to_string()].as_slice(), ["praia.jpg".to_string()].as_slice()));

    fs.core.dispatch_pending_operations().await.unwrap();
    assert_eq!(fake.children_of(&namespace, root_listing.as_ref()).len(), 1, "a foto deveria continuar na pasta movida");
}

#[tokio::test(flavor = "multi_thread")]
async fn emptying_a_cloud_file_does_not_download_it_first() {
    let fake = Arc::new(FakeProvider::new());
    let namespace = namespace_of(&fake).await;
    let docs = create_folder(fake.as_ref(), &namespace, "Docs").await;
    upload(fake.as_ref(), &namespace, &docs, "log.txt", b"linhas antigas").await;

    let fs = mount(fake.clone(), &namespace).await;
    let file = fs.mountpoint.join("Docs/log.txt");
    let content = blocking(move || {
        assert_eq!(unsafe { libc::truncate(c_path(&file).as_ptr(), 0) }, 0, "{}", std::io::Error::last_os_error());
        std::fs::read(&file).unwrap()
    })
    .await;

    assert_eq!(content, b"");
    assert_eq!(fake.download_count(), 0);
}
