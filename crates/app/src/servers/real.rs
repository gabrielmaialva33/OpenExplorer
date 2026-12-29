use std::path::Path;
use std::time::{Duration, Instant};

use openexplorer_i18n::tr;
use rune::TextEdit;

use crate::actions::{self, Clip, ClipMode, Dialog};
use crate::transfers::Op;

use super::*;

struct Served(std::process::Child, PathBuf);
impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

/// Lets background jobs finish: polls until the status says how the last one went.
fn settle(s: &mut State) {
    let start = Instant::now();
    loop {
        crate::poll(s, 0.0, &mut rune::Tx::default());
        let busy = s.panes.iter().any(|p| p.loading) || s.status.is_empty() || s.status.ends_with('…');
        if !busy {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "stuck: {}", s.status);
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn names(s: &State, p: usize) -> Vec<String> {
    let mut v: Vec<String> = s.panes[p].entries.iter().map(|e| e.name.clone()).collect();
    v.sort();
    v
}

#[test]
#[ignore]
fn on_a_real_server() {
    let base = std::env::temp_dir().join(format!("oe-app-server-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (served, local) = (base.join("servidor"), base.join("local"));
    std::fs::create_dir_all(served.join("Fotos")).unwrap();
    std::fs::write(served.join("Fotos/praia.jpg"), b"areia").unwrap();
    std::fs::create_dir_all(local.join("Projeto/src")).unwrap();
    std::fs::write(local.join("Projeto/src/main.rs"), b"fn main() {}").unwrap();
    std::fs::write(local.join("notas.txt"), b"oi").unwrap();
    let child = std::process::Command::new("rclone")
        .args(["serve", "webdav", &served.display().to_string(), "--addr", "127.0.0.1:28097"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("rclone on the PATH");
    let _guard = Served(child, base.clone());
    while std::net::TcpStream::connect(("127.0.0.1", 28097)).is_err() {
        std::thread::sleep(Duration::from_millis(100));
    }
    let server = Server { id: "teste-app".into(), name: "Teste".into(), protocol: Protocol::Dav, brand: None, host: "127.0.0.1".into(), port: 28097, user: String::new(), root: "/".into(), key: None, host_key: None, cert: None, connections: 4, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None };
    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    s.servers.list = vec![server.clone()];
    crate::switch(&mut s, 0, folder(&server, vec![]));
    crate::switch(&mut s, 1, Location::Local(local.clone()));
    // A listing says nothing: only its loading counts.
    s.status = "listado".into();
    settle(&mut s);
    assert_eq!(names(&s, 0), ["Fotos"]);

    // Up from the computer: a folder and a file, into the server's root.
    s.status.clear();
    let items = s.panes[1].entries.clone();
    s.clip = Some(Clip { mode: ClipMode::Copy, from: s.panes[1].loc.clone(), items, picked_at: 0.0 });
    actions::paste(&mut s, 0);
    settle(&mut s);
    assert!(s.status.starts_with("Enviado"), "{}", s.status);
    assert_eq!(std::fs::read(served.join("Projeto/src/main.rs")).unwrap(), b"fn main() {}");
    assert_eq!(names(&s, 0), ["Fotos", "Projeto", "notas.txt"]);
    // Again: the copies get free names.
    s.status.clear();
    actions::paste(&mut s, 0);
    settle(&mut s);
    assert!(served.join("notas (2).txt").is_file() && served.join("Projeto (2)").is_dir(), "{}", s.status);

    // Down to the computer, into a folder of its own.
    std::fs::create_dir(local.join("baixados")).unwrap();
    crate::switch(&mut s, 1, Location::Local(local.join("baixados")));
    let fotos = s.panes[0].entries.iter().find(|e| e.name == "Fotos").cloned().unwrap();
    s.status.clear();
    s.clip = Some(Clip { mode: ClipMode::Copy, from: s.panes[0].loc.clone(), items: vec![fotos], picked_at: 0.0 });
    actions::paste(&mut s, 1);
    settle(&mut s);
    assert_eq!(std::fs::read(local.join("baixados/Fotos/praia.jpg")).unwrap(), b"areia", "{}", s.status);

    // A new folder, a rename, a move into it, and the search finding it there.
    s.status.clear();
    actions::apply_name(&mut s, 0, None, "Arquivo".into());
    settle(&mut s);
    let notas = s.panes[0].entries.iter().find(|e| e.name == "notas (2).txt").cloned().unwrap();
    s.status.clear();
    actions::apply_name(&mut s, 0, Some(notas), "velhas.txt".into());
    settle(&mut s);
    let velhas = s.panes[0].entries.iter().find(|e| e.name == "velhas.txt").cloned().unwrap();
    crate::switch(&mut s, 1, folder(&server, vec!["Arquivo".into()]));
    s.status.clear();
    s.clip = Some(Clip { mode: ClipMode::Cut, from: s.panes[0].loc.clone(), items: vec![velhas], picked_at: 0.0 });
    actions::paste(&mut s, 1);
    settle(&mut s);
    assert!(served.join("Arquivo/velhas.txt").is_file(), "{}", s.status);
    s.search[0] = TextEdit::new("velhas");
    actions::search_server(&mut s, 0);
    // A listing says nothing: only its loading counts.
    s.status = "listado".into();
    settle(&mut s);
    assert_eq!(s.panes[0].entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["Arquivo/velhas.txt"]);
    s.search[0] = TextEdit::new("");
    actions::search_server(&mut s, 0);
    // A listing says nothing: only its loading counts.
    s.status = "listado".into();
    settle(&mut s);
    assert!(matches!(&s.panes[0].loc, Location::Server { find: None, path, .. } if path.is_empty()));

    // Desfazer three times: the move, the rename, then the new folder, empty again.
    for _ in 0..3 {
        crate::undo::undo(&mut s, false);
        settle(&mut s);
        assert!(s.status.starts_with("Desfeito"), "{}", s.status);
    }
    assert!(served.join("notas (2).txt").is_file() && !served.join("velhas.txt").exists());
    assert!(!served.join("Arquivo").exists());
    // Refazer makes the folder again; something in it keeps Desfazer from removing it.
    crate::undo::undo(&mut s, true);
    settle(&mut s);
    assert!(served.join("Arquivo").is_dir(), "{}", s.status);
    std::fs::write(served.join("Arquivo/novo.txt"), b"x").unwrap();
    crate::undo::undo(&mut s, false);
    settle(&mut s);
    assert!(s.status.contains("não está mais vazia"), "{}", s.status);
    assert!(served.join("Arquivo/novo.txt").is_file());

    // Deleting asks, then deletes for good.
    s.panes[0].selected = ["Projeto (2)".to_string()].into();
    actions::ask_delete(&mut s, 0);
    assert!(matches!(s.dialog, Some(Dialog::Purge { .. })));
    s.status.clear();
    actions::purge(&mut s);
    settle(&mut s);
    assert!(!served.join("Projeto (2)").exists(), "{}", s.status);
}

/// Adicionar servidor end to end: the login checked, the server and its password kept, its
/// folder open; changed without retyping the password; then removed with its password.
#[test]
#[ignore]
fn adding_changing_and_removing_a_server() {
    let base = std::env::temp_dir().join(format!("oe-app-add-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("raiz/Documentos")).unwrap();
    let child = std::process::Command::new("rclone")
        .args(["serve", "sftp", &base.join("raiz").display().to_string(), "--addr", "127.0.0.1:28098", "--user", "ana", "--pass", "s3nh@ forte"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("rclone on the PATH");
    let _guard = Served(child, base.clone());
    while std::net::TcpStream::connect(("127.0.0.1", 28098)).is_err() {
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    s.servers.store = Store::at(base.join("servers.json"));
    s.servers.list.clear();
    let wait = |s: &mut State| {
        let start = Instant::now();
        loop {
            let checking = s.account_form.as_ref().is_some_and(|f| f.checking.is_some());
            if !checking && !s.panes[0].loading {
                return;
            }
            crate::poll(s, 0.0, &mut rune::Tx::default());
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(30));
        }
    };

    // A wrong password keeps the dialog open, saying so; nothing is kept.
    ask_add(&mut s);
    let Some(f) = &mut s.account_form else { panic!() };
    f.host = TextEdit::new("sftp://ana:errada@127.0.0.1:28098");
    submit(&mut s);
    wait(&mut s);
    let Some(f) = &mut s.account_form else { panic!("the dialog closed") };
    assert!(f.error.as_deref().is_some_and(|e| e.contains("recusou")), "{:?}", f.error);
    assert!(s.servers.store.servers().is_empty());

    f.password = TextEdit::new("s3nh@ forte").secure();
    submit(&mut s);
    wait(&mut s);
    let left = s.account_form.as_ref().and_then(|f| f.error.clone());
    assert!(s.account_form.is_none(), "{left:?}");
    let saved = s.servers.store.servers();
    assert_eq!(saved.len(), 1);
    let sv = saved[0].clone();
    assert_eq!((sv.host.as_str(), sv.port, sv.user.as_str(), sv.root.as_str()), ("127.0.0.1", 28098, "ana", "/"));
    assert!(sv.host_key.as_deref().is_some_and(|k| k.starts_with("SHA256:")));
    assert_eq!(remote::store::secret(&sv.id).as_deref(), Some("s3nh@ forte"));
    // Listed with the password from the credential store.
    assert_eq!(names(&s, 0), ["Documentos"], "{:?}", s.panes[0].error);

    // Changed (a new name) without typing the password: the stored one and the key stay.
    ask_edit(&mut s, &sv.id);
    let Some(f) = &mut s.account_form else { panic!() };
    f.name = TextEdit::new("Meu NAS");
    submit(&mut s);
    wait(&mut s);
    assert!(s.account_form.is_none());
    let after = s.servers.store.servers()[0].clone();
    assert_eq!((after.name.as_str(), &after.host_key), ("Meu NAS", &sv.host_key));
    assert_eq!(remote::store::secret(&sv.id).as_deref(), Some("s3nh@ forte"));
    assert!(matches!(&s.panes[0].loc, Location::Server { server, .. } if server.name == "Meu NAS"));

    // A different key under the same address is refused when changing it too.
    let mut forged = after.clone();
    forged.host_key = Some("SHA256:outra".into());
    assert!(remote::probe(&mut forged, Some("s3nh@ forte")).unwrap_err().to_string().contains("mudou"));

    remove(&mut s, &sv.id);
    assert!(s.servers.store.servers().is_empty() && s.servers.list.is_empty());
    assert_eq!(remote::store::secret(&sv.id), None);
    assert!(!matches!(s.panes[0].loc, Location::Server { .. }));
}

/// A WebDAV server over https with a certificate of its own (as a NAS has): the check turns
/// it down and the dialog asks; Confiar e salvar keeps the server with that certificate's
/// fingerprint, and its folders list.
#[test]
#[ignore]
fn trusting_a_servers_own_certificate() {
    let base = std::env::temp_dir().join(format!("oe-app-cert-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("raiz/Fotos")).unwrap();
    let (cert, key) = (base.join("cert.pem"), base.join("key.pem"));
    let made = std::process::Command::new("openssl")
        .args(["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "30", "-subj", "/CN=nas.local", "-addext", "basicConstraints=critical,CA:TRUE"])
        .arg("-keyout")
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .output()
        .expect("openssl on the PATH");
    assert!(made.status.success());
    let child = std::process::Command::new("rclone")
        .args(["serve", "webdav", &base.join("raiz").display().to_string(), "--addr", "127.0.0.1:28443", "--cert", &cert.display().to_string(), "--key", &key.display().to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("rclone on the PATH");
    let _guard = Served(child, base.clone());
    while std::net::TcpStream::connect(("127.0.0.1", 28443)).is_err() {
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    s.servers.store = Store::at(base.join("servers.json"));
    s.servers.list.clear();
    let wait = |s: &mut State| {
        let start = Instant::now();
        loop {
            let checking = s.account_form.as_ref().is_some_and(|f| f.checking.is_some());
            if !checking && !s.panes[0].loading {
                return;
            }
            crate::poll(s, 0.0, &mut rune::Tx::default());
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(30));
        }
    };
    ask_add(&mut s);
    let Some(f) = &mut s.account_form else { panic!() };
    f.host = TextEdit::new("https://127.0.0.1:28443");
    submit(&mut s);
    wait(&mut s);
    let Some(f) = &s.account_form else { panic!("saved with an untrusted certificate") };
    let fp = f.untrusted.as_ref().map(|r| r.fingerprint.clone()).expect("the dialog asks about the certificate");
    assert!(f.error.is_none() && s.servers.store.servers().is_empty());
    trust(&mut s);
    wait(&mut s);
    assert!(s.account_form.is_none());
    let saved = s.servers.store.servers();
    assert_eq!(saved[0].cert.as_deref(), Some(fp.as_str()));
    assert_eq!(names(&s, 0), ["Fotos"], "{:?}", s.panes[0].error);
    remove(&mut s, &saved[0].id);
}

/// rclone serving `dir` over `kind` on `port`, logged in as ana.
fn rclone(kind: &str, dir: &Path, port: u16) -> std::process::Child {
    let mut args = vec!["serve".to_string(), kind.into(), dir.display().to_string(), "--addr".into(), format!("127.0.0.1:{port}"), "--user".into(), "ana".into(), "--pass".into(), "s3nh@".into()];
    if kind == "ftp" {
        args.extend(["--passive-port".into(), format!("{}-{}", port + 1, port + 30)]);
    }
    let child = std::process::Command::new("rclone").args(&args).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().expect("rclone on the PATH");
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        std::thread::sleep(Duration::from_millis(100));
    }
    child
}

/// Copying between servers and within one, by Colar, as the panes do it.
#[test]
#[ignore]
fn copying_between_servers_and_within_one() {
    let base = std::env::temp_dir().join(format!("oe-app-copy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (sd, dd, fd) = (base.join("sftp"), base.join("dav"), base.join("ftp"));
    for d in [&sd, &dd, &fd] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::create_dir_all(sd.join("Projeto/src")).unwrap();
    std::fs::write(sd.join("Projeto/src/main.rs"), vec![b'x'; 700_000]).unwrap();
    std::fs::write(sd.join("notas.txt"), b"oi").unwrap();
    std::fs::write(fd.join("de-ftp.txt"), b"ftp").unwrap();
    std::fs::write(dd.join("doc.txt"), b"dav").unwrap();
    let children = [rclone("sftp", &sd, 28501), rclone("webdav", &dd, 28502), rclone("ftp", &fd, 28503)];
    struct Kill<const N: usize>([std::process::Child; N], PathBuf);
    impl<const N: usize> Drop for Kill<N> {
        fn drop(&mut self) {
            for c in &mut self.0 {
                let _ = c.kill();
                let _ = c.wait();
            }
            let _ = std::fs::remove_dir_all(&self.1);
        }
    }
    let _guard = Kill(children, base.clone());
    let mk = |id: &str, protocol: Protocol, port: u16, connections: u8| Server {
        id: id.into(),
        name: id.into(),
        protocol,
        brand: None,
        host: "127.0.0.1".into(),
        port,
        user: "ana".into(),
        root: "/".into(),
        key: None,
        host_key: None,
        cert: None,
        connections,
        implicit: false,
        base_id: String::new(), base_path: Vec::new(), base: None,
    };
    let (sftp, dav, ftp) = (mk("c-sftp", Protocol::Sftp, 28501, 4), mk("c-dav", Protocol::Dav, 28502, 4), mk("c-ftp", Protocol::Ftp, 28503, 4));
    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    // The password from the credential store, as the app reads it.
    s.servers.store = Store::at(base.join("servers.json"));
    for sv in [&sftp, &dav, &ftp] {
        s.servers.store.save(sv.clone(), Some("s3nh@")).unwrap();
    }
    let paste = |s: &mut State, from: &Location, names: &[&str], to: Location, mode: ClipMode| {
        crate::switch(s, 0, from.clone());
        s.status = "listado".into();
        settle(s);
        let items: Vec<Entry> = s.panes[0].entries.iter().filter(|e| names.contains(&e.name.as_str())).cloned().collect();
        assert_eq!(items.len(), names.len(), "{:?}", s.panes[0].entries);
        crate::switch(s, 1, to);
        s.status = "listado".into();
        settle(s);
        s.status.clear();
        s.clip = Some(Clip { mode, from: from.clone(), items, picked_at: 0.0 });
        actions::paste(s, 1);
        settle(s);
    };

    // SFTP to WebDAV: a folder and a file, straight through.
    paste(&mut s, &folder(&sftp, vec![]), &["Projeto", "notas.txt"], folder(&dav, vec![]), ClipMode::Copy);
    assert!(s.status.starts_with("Copiado: 2"), "{}", s.status);
    assert_eq!(std::fs::read(dd.join("Projeto/src/main.rs")).unwrap().len(), 700_000);
    assert_eq!(std::fs::read(dd.join("notas.txt")).unwrap(), b"oi");

    // FTP to SFTP with Recortar: the original goes once it arrived.
    paste(&mut s, &folder(&ftp, vec![]), &["de-ftp.txt"], folder(&sftp, vec![]), ClipMode::Cut);
    assert!(s.status.starts_with("Movido: 1"), "{}", s.status);
    assert_eq!(std::fs::read(sd.join("de-ftp.txt")).unwrap(), b"ftp");
    assert!(!fd.join("de-ftp.txt").exists());

    // Within SFTP, into the same folder: a copy under a free name, two connections.
    paste(&mut s, &folder(&sftp, vec![]), &["Projeto"], folder(&sftp, vec![]), ClipMode::Copy);
    assert_eq!(std::fs::read(sd.join("Projeto (2)/src/main.rs")).unwrap().len(), 700_000, "{}", s.status);

    // Within SFTP allowed one connection: through a temporary file.
    let one = Server { connections: 1, ..sftp.clone() };
    s.servers.store.save(one.clone(), None).unwrap();
    paste(&mut s, &folder(&one, vec![]), &["notas.txt"], folder(&one, vec!["Projeto".into()]), ClipMode::Copy);
    assert_eq!(std::fs::read(sd.join("Projeto/notas.txt")).unwrap(), b"oi", "{}", s.status);

    // Within WebDAV: the server copies by itself.
    paste(&mut s, &folder(&dav, vec![]), &["doc.txt"], folder(&dav, vec!["Projeto".into()]), ClipMode::Copy);
    assert_eq!(std::fs::read(dd.join("Projeto/doc.txt")).unwrap(), b"dav", "{}", s.status);
    // And a whole folder, into the folder it's in: a copy under a free name.
    paste(&mut s, &folder(&dav, vec![]), &["Projeto"], folder(&dav, vec![]), ClipMode::Copy);
    assert_eq!(std::fs::read(dd.join("Projeto (2)/src/main.rs")).unwrap().len(), 700_000, "{}", s.status);
    assert_eq!(std::fs::read(dd.join("Projeto (2)/doc.txt")).unwrap(), b"dav");

    // A folder into itself is refused.
    paste(&mut s, &folder(&sftp, vec![]), &["Projeto"], folder(&sftp, vec!["Projeto".into(), "src".into()]), ClipMode::Copy);
    assert!(s.status.contains("dentro dela mesma"), "{}", s.status);
    for sv in [&sftp, &dav, &ftp] {
        s.servers.store.remove(&sv.id).unwrap();
    }
}

/// A drag out of a server pane, as Explorer reads it after the drop: the description of a
/// folder, then a file's bytes from the start and from the middle.
#[cfg(windows)]
#[test]
#[ignore]
fn dragging_out_of_a_server() {
    use crate::dragout::{Fetch, Files};
    use std::io::Read;
    let base = std::env::temp_dir().join(format!("oe-app-drag-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("Fotos/2024")).unwrap();
    std::fs::write(base.join("Fotos/2024/praia.jpg"), b"0123456789").unwrap();
    std::fs::write(base.join("Fotos/capa.txt"), b"capa").unwrap();
    let _guard = Served(rclone("sftp", &base, 28520), base.clone());
    let server = Server { id: "drag".into(), name: "drag".into(), protocol: Protocol::Sftp, brand: None, host: "127.0.0.1".into(), port: 28520, user: "ana".into(), root: "/".into(), key: None, host_key: None, cert: None, connections: 4, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None };
    let store = Store::at(base.join("servers.json"));
    store.save(server.clone(), Some("s3nh@")).unwrap();
    let pool = std::sync::Arc::new(Pool::default());
    let fotos = Entry { id: "Fotos".into(), name: "Fotos".into(), is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
    let files = crate::relay::ServerFiles { pool, server: server.clone(), top: vec![("/Fotos".into(), fotos)] };
    let list = files.list(&std::sync::atomic::AtomicBool::new(false)).unwrap();
    let mut paths: Vec<&str> = list.iter().map(|v| v.path.as_str()).collect();
    paths.sort();
    assert_eq!(paths, ["Fotos", "Fotos\\2024", "Fotos\\2024\\praia.jpg", "Fotos\\capa.txt"]);
    let praia = list.iter().find(|v| v.path.ends_with("praia.jpg")).and_then(|v| v.file.clone()).unwrap();
    assert!(matches!(&praia.fetch, Fetch::Server(p) if p == "/Fotos/2024/praia.jpg"));
    assert_eq!(praia.size, Some(10));
    let read = |from: u64| {
        let mut out = String::new();
        files.open(&praia, from).unwrap().read_to_string(&mut out).unwrap();
        out
    };
    assert_eq!(read(0), "0123456789");
    assert_eq!(read(6), "6789");
    // A stream let go of midway frees its connection: the pool still serves.
    drop(files.open(&praia, 0).unwrap());
    assert_eq!(read(0), "0123456789");
    store.remove(&server.id).unwrap();
}

/// Colar from the first connected Drive account into a server: a small file from My Drive
/// arrives whole. Only reads the account. Needs a connected account and rclone.
#[test]
#[ignore]
fn copying_from_drive_to_a_server() {
    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    // init() leaves the real accounts out of tests; this one is about a real account.
    s.accounts = openexplorer_gdrive::store::accounts();
    let email = s.accounts.first().expect("uma conta conectada").email.clone();
    let drive = openexplorer_gdrive::Drive::new(openexplorer_gdrive::ClientConfig::load().unwrap(), openexplorer_gdrive::store::refresh_token(&email).unwrap());
    let mut small = None;
    drive
        .list("root", None, |page, _| {
            small = small.take().or_else(|| page.into_iter().find(|f| !f.is_dir && !f.mime.starts_with("application/vnd.google-apps.") && f.size.is_some_and(|n| n > 0 && n < 2 << 20)));
            small.is_none()
        })
        .unwrap();
    let file = small.expect("um arquivo pequeno no Meu Drive");
    let base = std::env::temp_dir().join(format!("oe-app-fromdrive-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let _guard = Served(rclone("webdav", &base, 28530), base.clone());
    let server = Server { id: "do-drive".into(), name: "do-drive".into(), protocol: Protocol::Dav, brand: None, host: "127.0.0.1".into(), port: 28530, user: "ana".into(), root: "/".into(), key: None, host_key: None, cert: None, connections: 4, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None };
    s.servers.store = Store::at(base.join("servers.json"));
    s.servers.store.save(server.clone(), Some("s3nh@")).unwrap();
    let from = Location::Drive { email: email.clone(), space: crate::model::Space::MyDrive, path: Vec::new() };
    let item = crate::entry_of(file.clone());
    crate::switch(&mut s, 1, folder(&server, vec![]));
    s.status.clear();
    crate::relay::drive_to_server(&mut s, &from, vec![item], &folder(&server, vec![]), false, vec![folder(&server, vec![])]);
    settle(&mut s);
    assert!(s.status.starts_with("Copiado: 1"), "{}", s.status);
    let name = crate::model::shown(&file.name);
    assert_eq!(std::fs::metadata(base.join(crate::ops::windows_name(&name))).map(|m| m.len()).ok(), file.size, "{name}");
    s.servers.store.remove(&server.id).unwrap();
}

pub(crate) struct MemConn {
    pub(crate) files: std::collections::BTreeMap<String, Vec<u8>>,
    dirs: std::collections::BTreeSet<String>,
    case_insensitive: bool,
}

impl MemConn {
    pub(crate) fn new(case_insensitive: bool) -> Self {
        let mut dirs = std::collections::BTreeSet::new();
        dirs.insert("/".into());
        Self {
            files: std::collections::BTreeMap::new(),
            dirs,
            case_insensitive,
        }
    }

    fn key_eq(&self, a: &str, b: &str) -> bool {
        if self.case_insensitive { a.eq_ignore_ascii_case(b) } else { a == b }
    }

    fn norm_dir(p: &str) -> String {
        let trimmed = p.trim_end_matches('/');
        if trimmed.is_empty() { "/".into() } else { trimmed.to_string() }
    }
}

impl Conn for MemConn {
    fn list(&mut self, dir: &str) -> remote::Result<Vec<Item>> {
        let dir = Self::norm_dir(dir);
        let prefix = if dir == "/" { "/".to_string() } else { format!("{dir}/") };
        let mut out = Vec::new();
        for d in &self.dirs {
            if d != "/" && let Some(rest) = d.strip_prefix(&prefix) && !rest.is_empty() && !rest.contains('/') {
                out.push(Item { name: rest.to_string(), is_dir: true, size: None, modified: None, link: false });
            }
        }
        for (f, data) in &self.files {
            if let Some(rest) = f.strip_prefix(&prefix) && !rest.is_empty() && !rest.contains('/') {
                out.push(Item { name: rest.to_string(), is_dir: false, size: Some(data.len() as u64), modified: None, link: false });
            }
        }
        Ok(out)
    }

    fn stat(&mut self, path: &str) -> remote::Result<Option<Item>> {
        let norm = Self::norm_dir(path);
        if self.dirs.iter().any(|d| self.key_eq(d, &norm)) {
            let name = norm.rsplit('/').next().unwrap_or("").to_string();
            return Ok(Some(Item { name, is_dir: true, size: None, modified: None, link: false }));
        }
        if let Some((k, data)) = self.files.iter().find(|(k, _)| self.key_eq(k, &norm)) {
            let name = k.rsplit('/').next().unwrap_or("").to_string();
            return Ok(Some(Item { name, is_dir: false, size: Some(data.len() as u64), modified: None, link: false }));
        }
        Ok(None)
    }

    fn mkdir(&mut self, path: &str) -> remote::Result<()> {
        self.dirs.insert(Self::norm_dir(path));
        Ok(())
    }

    fn rename(&mut self, _: &str, _: &str) -> remote::Result<()> {
        Ok(())
    }

    fn remove_file(&mut self, path: &str) -> remote::Result<()> {
        self.files.remove(&Self::norm_dir(path));
        Ok(())
    }

    fn remove_dir(&mut self, path: &str) -> remote::Result<()> {
        self.dirs.remove(&Self::norm_dir(path));
        Ok(())
    }

    fn download(&mut self, path: &str, out: &mut dyn std::io::Write, progress: remote::Progress) -> remote::Result<()> {
        let norm = Self::norm_dir(path);
        let Some((_, data)) = self.files.iter().find(|(k, _)| self.key_eq(k, &norm)) else {
            return Err("not found".into());
        };
        out.write_all(data).map_err(|e| e.to_string())?;
        let _ = progress(data.len() as u64);
        Ok(())
    }

    fn upload(&mut self, path: &str, src: &mut dyn std::io::Read, _len: u64, progress: remote::Progress) -> remote::Result<()> {
        let mut buf = Vec::new();
        src.read_to_end(&mut buf).map_err(|e| e.to_string())?;
        let n = buf.len() as u64;
        let norm = Self::norm_dir(path);
        if self.case_insensitive {
            self.files.retain(|k, _| !k.eq_ignore_ascii_case(&norm));
        }
        self.files.insert(norm, buf);
        let _ = progress(n);
        Ok(())
    }

    fn home(&mut self) -> remote::Result<String> {
        Ok("/".into())
    }

    fn is_link(&mut self, _: &str) -> remote::Result<bool> {
        Ok(false)
    }

    fn alive(&mut self) -> bool {
        true
    }
}

#[test]
fn duplicate_on_conn_handles_mixed_case_without_overwriting() {
    let mut conn = MemConn::new(true);
    conn.files.insert("/Report.txt".into(), b"original".to_vec());

    let mut list = Vec::new();
    let batch1 = crate::transfers::queue(
        &mut list,
        None,
        Op::Copy,
        [(End { text: "a".into(), disk: None }, End { text: "b".into(), disk: None })],
    );
    duplicate_on_conn(&mut conn, "/", &[("Report.txt".into(), false)], &batch1).unwrap();
    let copy1 = tr!("actions.copy_of_name", name = "Report.txt");
    assert_eq!(conn.files.get("/Report.txt").map(Vec::as_slice), Some(&b"original"[..]));
    assert_eq!(conn.files.get(&format!("/{copy1}")).map(Vec::as_slice), Some(&b"original"[..]));

    // Simulate existing uppercase collision for Copy of Report.txt -> picks numbered "(2)".
    let upper_copy = copy1.to_uppercase();
    conn.files.remove(&format!("/{copy1}"));
    conn.files.insert(format!("/{upper_copy}"), b"existing-upper".to_vec());
    let batch2 = crate::transfers::queue(
        &mut list,
        None,
        Op::Copy,
        [(End { text: "a".into(), disk: None }, End { text: "b".into(), disk: None })],
    );
    duplicate_on_conn(&mut conn, "/", &[("Report.txt".into(), false)], &batch2).unwrap();
    assert_eq!(conn.files.get(&format!("/{upper_copy}")).map(Vec::as_slice), Some(&b"existing-upper"[..]));
    assert!(conn.files.keys().any(|k| k.contains("(2).txt")));
}

#[test]
fn server_new_file_helper_creates_once_and_refuses_existing() {
    let mut conn = MemConn::new(true);
    // Empty file creation succeeds once and refuses existing name.
    create_empty_file_on_conn(&mut conn, "/", "notes.txt", "notes.txt").unwrap();
    assert_eq!(conn.files.get("/notes.txt").map(Vec::as_slice), Some(&b""[..]));
    assert!(create_empty_file_on_conn(&mut conn, "/", "notes.txt", "notes.txt").is_err());
}
