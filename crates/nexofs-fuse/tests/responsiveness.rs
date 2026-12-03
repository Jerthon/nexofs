//! O sistema de arquivos montado de verdade, com o provedor fake por trás.
//! Ao abrir uma pasta, o gerenciador de arquivos lista as subpastas e gera
//! miniaturas dos arquivos; nada disso pode travar a navegação nem baixar a
//! pasta inteira.

mod common;

use common::{account_ctx, create_folder, mount, upload};
use nexofs_provider_api::{CloudProvider, CreateDirectoryRequest};
use nexofs_provider_fake::FakeProvider;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[tokio::test(flavor = "multi_thread")]
async fn opening_a_folder_does_not_wait_for_another_files_download() {
    let fake = Arc::new(FakeProvider::new());
    let namespace = fake.list_namespaces(&account_ctx()).await.unwrap()[0].remote_namespace_id.clone();
    let videos = create_folder(fake.as_ref(), &namespace, "Videos").await;
    upload(fake.as_ref(), &namespace, &videos, "grande.mp4", b"video").await;
    let docs = create_folder(fake.as_ref(), &namespace, "Docs").await;
    for name in ["a.docx", "b.xlsx", "c.pdf"] {
        upload(fake.as_ref(), &namespace, &docs, name, b"doc").await;
    }

    let fs = mount(fake.clone(), &namespace).await;
    fake.delay_downloads(Duration::from_secs(3));

    let video = fs.mountpoint.join("Videos/grande.mp4");
    let reading = tokio::task::spawn_blocking(move || std::fs::read(video).unwrap());
    tokio::time::sleep(Duration::from_millis(300)).await;

    let docs_dir = fs.mountpoint.join("Docs");
    let (names, elapsed) = tokio::task::spawn_blocking(move || {
        let started = Instant::now();
        let mut names: Vec<String> = std::fs::read_dir(docs_dir)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                entry.metadata().unwrap();
                entry.file_name().into_string().unwrap()
            })
            .collect();
        names.sort();
        (names, started.elapsed())
    })
    .await
    .unwrap();

    assert_eq!(names, ["a.docx", "b.xlsx", "c.pdf"]);
    assert!(elapsed < Duration::from_secs(1), "listar Docs levou {elapsed:?} enquanto outro arquivo baixava");
    assert_eq!(reading.await.unwrap(), b"video");
}

#[tokio::test(flavor = "multi_thread")]
async fn counting_the_items_of_each_subfolder_is_not_throttled() {
    let fake = Arc::new(FakeProvider::new());
    let namespace = fake.list_namespaces(&account_ctx()).await.unwrap()[0].remote_namespace_id.clone();
    let projects = create_folder(fake.as_ref(), &namespace, "Projetos").await;
    for i in 0..12 {
        let sub = fake
            .create_directory(CreateDirectoryRequest {
                account: account_ctx(),
                namespace_remote_id: namespace.clone(),
                parent_remote_item_id: Some(projects.clone()),
                name: format!("projeto-{i:02}"),
            })
            .await
            .unwrap()
            .remote_item_id;
        upload(fake.as_ref(), &namespace, &sub, "leia-me.txt", b"oi").await;
    }

    let fs = mount(fake.clone(), &namespace).await;
    let projects_dir = fs.mountpoint.join("Projetos");
    let (counts, elapsed) = tokio::task::spawn_blocking(move || {
        let started = Instant::now();
        // O que o Dolphin faz ao abrir uma pasta: lista e conta os itens de
        // cada subpasta para a coluna de tamanho.
        let counts: Vec<usize> = std::fs::read_dir(projects_dir)
            .unwrap()
            .map(|entry| std::fs::read_dir(entry.unwrap().path()).unwrap().count())
            .collect();
        (counts, started.elapsed())
    })
    .await
    .unwrap();

    assert_eq!(counts, vec![1; 12]);
    assert!(elapsed < Duration::from_secs(2), "abrir Projetos e contar as 12 subpastas levou {elapsed:?}");
}

fn read_as(program: &str, path: std::path::PathBuf) -> std::process::Output {
    use std::os::unix::process::CommandExt;
    std::process::Command::new("cat").arg0(program).arg(path).output().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn thumbnailers_only_read_files_already_on_this_machine() {
    let fake = Arc::new(FakeProvider::new());
    let namespace = fake.list_namespaces(&account_ctx()).await.unwrap()[0].remote_namespace_id.clone();
    let photos = create_folder(fake.as_ref(), &namespace, "Fotos").await;
    upload(fake.as_ref(), &namespace, &photos, "praia.jpg", b"praia").await;
    upload(fake.as_ref(), &namespace, &photos, "festa.jpg", b"festa").await;

    let fs = mount(fake.clone(), &namespace).await;
    let photos_dir = fs.mountpoint.join("Fotos");
    let (thumbnail_before, opened, thumbnail_after) = tokio::task::spawn_blocking(move || {
        let before = read_as("gdk-pixbuf-thumbnailer", photos_dir.join("praia.jpg"));
        let opened = std::fs::read(photos_dir.join("festa.jpg")).unwrap();
        let after = read_as("gdk-pixbuf-thumbnailer", photos_dir.join("festa.jpg"));
        (before, opened, after)
    })
    .await
    .unwrap();

    assert!(!thumbnail_before.status.success(), "o gerador de miniaturas leu um arquivo que não estava baixado");
    assert_eq!(opened, b"festa");
    assert_eq!(thumbnail_after.stdout, b"festa", "um arquivo já baixado deve continuar com miniatura");
    assert_eq!(fake.download_count(), 1);
}
