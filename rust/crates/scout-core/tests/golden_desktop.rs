//! File types, installed apps, launch URLs, the clipboard and failure output, held to the Qt build's answers.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::Permissions;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use scout_core::clipboard::{self, ClipboardFiles};
use scout_core::desktop::{self, DesktopApp, DesktopApps};
use scout_core::launcher;
use scout_core::mime::{MimeDatabase, MimeType};
use serde_json::Value;

fn golden(topic: &str) -> Value {
    let path = format!("{}/../../golden/{topic}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn rows(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn strings(value: &Value) -> Vec<String> {
    rows(value).iter().map(|v| text(v).to_owned()).collect()
}

fn os_strings(value: &Value) -> Vec<OsString> {
    rows(value).iter().map(|v| text(v).into()).collect()
}

fn paths(value: &Value) -> Vec<PathBuf> {
    rows(value).iter().map(|v| text(v).into()).collect()
}

fn base64(value: &Value) -> Vec<u8> {
    let digit = |c: u8| match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        _ => 63,
    };
    let digits: Vec<u8> = text(value).bytes().filter(|&c| c != b'=').map(digit).collect();
    let bytes = |chunk: &[u8]| {
        let bits = chunk.iter().fold(0u32, |all, &d| all << 6 | u32::from(d)) << (6 * (4 - chunk.len()));
        bits.to_be_bytes()[1..chunk.len()].to_vec()
    };
    digits.chunks(4).flat_map(bytes).collect()
}

fn write(path: &Path, content: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn write_all(root: &Path, files: &Value) {
    for (name, content) in files.as_object().unwrap() {
        write(&root.join(name), &base64(content));
    }
}

fn mime_data() -> PathBuf {
    std::env::var_os("SCOUT_MIME_DIR").expect("SCOUT_MIME_DIR names shared-mime-info's share folder").into()
}

/// Makes the file a row describes. False when this machine can't.
fn place(path: &Path, row: &Value) -> bool {
    let target = path.with_file_name("target");
    let data = base64(&row["data"]);
    match text(&row["kind"]) {
        "folder" => std::fs::create_dir(path).unwrap(),
        "fifo" => rustix::fs::mkfifoat(rustix::fs::CWD, path, 0o600.into()).unwrap(),
        "dangling" => symlink(target, path).unwrap(),
        "symlink" => {
            write(&target, &data);
            symlink(target, path).unwrap();
        }
        "unreadable" => {
            write(path, &data);
            std::fs::set_permissions(path, Permissions::from_mode(0o0)).unwrap();
            return std::fs::File::open(path).is_err();
        }
        _ => write(path, &data),
    }
    true
}

fn check_type(db: &MimeDatabase, ours: &MimeType, row: &Value, wrong: &mut Vec<String>) {
    let (parents, aliases) = (db.ancestors(&ours.name), db.aliases_of(&ours.name));
    let same = ours.name == row["mime"] && ours.comment == row["comment"];
    if !same || parents != strings(&row["parents"]) || aliases != strings(&row["aliases"]) {
        wrong.push(format!("{ours:?} {parents:?} {aliases:?}, Qt {row}"));
    }
}

fn check_contents(db: &MimeDatabase, samples: &Value) {
    let root = tempfile::tempdir().unwrap();
    let mut wrong = Vec::new();
    for (i, row) in rows(samples).iter().enumerate() {
        let folder = root.path().join(i.to_string());
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join(text(&row["name"]));
        if place(&path, row) {
            check_type(db, &db.for_path(&path), row, &mut wrong);
        } else {
            eprintln!("skipped {}: this user can read any file", row["name"]);
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn file_contents_are_recognized_as_in_qt() {
    check_contents(&MimeDatabase::load(&[mime_data()]), &golden("mime_content"));
}

#[test]
fn a_users_own_types_are_laid_over_the_systems() {
    let golden = golden("mime_layers");
    let root = tempfile::tempdir().unwrap();
    write_all(&root.path().join("mime"), &golden["files"]);
    let db = MimeDatabase::load(&[root.path().into(), mime_data()]);
    check_contents(&db, &golden["rows"]);
    let mut wrong = Vec::new();
    for row in rows(&golden["types"]) {
        match db.for_mime(text(&row["asked"])) {
            Some(ours) => check_type(&db, &ours, row, &mut wrong),
            None => assert_eq!(row["valid"], false, "{row}"),
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn file_names_are_recognized_as_in_qt() {
    let db = MimeDatabase::load(&[mime_data()]);
    let mut wrong = Vec::new();
    for row in rows(&golden("mime")) {
        let ours = db.for_name(text(&row["name"]));
        check_type(&db, &ours, row, &mut wrong);
        assert_eq!(db.inherits(&ours.name, "text/plain"), row["text"], "{row}");
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn exec_lines_match_qt() {
    let golden = golden("desktop");
    for row in rows(&golden["split"]) {
        assert_eq!(desktop::split_exec(text(&row["exec"])), strings(&row["words"]), "{row}");
    }
    for row in rows(&golden["expand"]) {
        let app = DesktopApp {
            id: "app.desktop".into(),
            name: "The App".into(),
            icon: "the-icon".into(),
            file: "/usr/share/applications/app.desktop".into(),
            exec: text(&row["exec"]).into(),
            ..DesktopApp::default()
        };
        let theirs: Vec<Vec<OsString>> = rows(&row["argv"]).iter().map(os_strings).collect();
        assert_eq!(app.command_lines(&paths(&row["paths"])), theirs, "{row}");
    }
    for row in rows(&golden["terminals"]) {
        let terminal = text(&row["terminal"]);
        assert_eq!(desktop::terminal_exec_args(terminal), strings(&row["exec"]), "{row}");
        assert_eq!(desktop::terminal_folder_args(terminal, Path::new("/t/a b")), os_strings(&row["folder"]), "{row}");
    }
}

#[test]
fn urls_match_qt() {
    let app = DesktopApp { exec: "app %u".into(), ..DesktopApp::default() };
    for row in rows(&golden("launch_urls")) {
        let path = PathBuf::from(text(&row["path"]));
        assert_eq!(app.command_lines(std::slice::from_ref(&path)), [["app", text(&row["shown"])]], "{row}");
        assert_eq!(clipboard::file_url(&path), text(&row["encoded"]), "{row}");
        assert_eq!(clipboard::path_from_url(text(&row["encoded"])), Some(path), "{row}");
    }
}

#[test]
fn installed_apps_match_qt() {
    let golden = golden("associations");
    let root = tempfile::tempdir().unwrap();
    write_all(root.path(), &golden["files"]);
    let at = |name: &str| root.path().join(name);
    let db = Arc::new(MimeDatabase::load(&[mime_data()]));
    let data = [at("data1"), at("data2"), at("data1"), mime_data()];
    let load = |desktops: &str| {
        let desktops: Vec<String> = desktops.split(':').filter(|d| !d.is_empty()).map(str::to_lowercase).collect();
        DesktopApps::load_from(&data, &[at("config1"), at("config2")], &desktops).with_mime(db.clone())
    };
    let mut wrong = Vec::new();
    for case in rows(&golden["cases"]) {
        let apps = load(text(&case["desktops"]));
        for query in rows(&case["queries"]) {
            let ours: Vec<_> = apps.apps_for(&strings(&query["mimes"])).iter().map(|a| a.id.clone()).collect();
            if ours != strings(&query["ids"]) {
                wrong.push(format!("{} {}: {ours:?}, Qt {}", case["desktops"], query["mimes"], query["ids"]));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    let theirs: Vec<DesktopApp> = rows(&golden["all"])
        .iter()
        .map(|row| DesktopApp {
            id: text(&row["id"]).into(),
            name: text(&row["name"]).into(),
            exec: text(&row["exec"]).into(),
            icon: text(&row["icon"]).into(),
            file: at(text(&row["file"])),
            terminal: row["terminal"].as_bool().unwrap(),
            mime_types: strings(&row["mimes"]),
        })
        .collect();
    let apps = load("");
    assert_eq!(apps.all().into_iter().cloned().collect::<Vec<_>>(), theirs);
}

#[test]
fn copied_files_match_qt() {
    for row in rows(&golden("clipboard")) {
        let files = ClipboardFiles { paths: paths(&row["paths"]), cut: row["cut"].as_bool().unwrap() };
        let ours: HashMap<&str, Vec<u8>> = files.encode().into_iter().collect();
        let theirs: HashMap<&str, Vec<u8>> =
            row["formats"].as_object().unwrap().iter().map(|(k, v)| (k.as_str(), text(v).into())).collect();
        assert_eq!(ours, theirs, "{row}");
        assert_eq!(ClipboardFiles::decode(&mut |format| ours.get(format).cloned()), Some(files));
    }
}

/// Qt turns a URL with a host into "//host/path", which names nothing useful. See differences.md.
const URLS_WITH_A_HOST: [(&str, &[&str]); 2] = [("file://localhost/t/a\r\n", &["/t/a"]), ("file://other/t/a\r\n", &[])];

#[test]
fn pasted_files_match_qt() {
    let mut with_a_host = 0;
    for row in rows(&golden("clipboard_parsing")) {
        let offered = row["formats"].as_object().unwrap();
        let ours = ClipboardFiles::decode(&mut |format| offered.get(format).map(|v| text(v).into()));
        let ours = ours.unwrap_or_default();
        let uris = offered.get(clipboard::URI_LIST).map_or("", text);
        let theirs = match URLS_WITH_A_HOST.iter().find(|(url, _)| *url == uris) {
            Some((_, expected)) => {
                with_a_host += 1;
                expected.iter().map(PathBuf::from).collect()
            }
            None => paths(&row["paths"]),
        };
        assert_eq!((ours.paths, ours.cut), (theirs, row["cut"].as_bool().unwrap()), "{row}");
    }
    assert_eq!(with_a_host, URLS_WITH_A_HOST.len());
}

/// Qt keeps "cut" from a format that named no files and moves what the plain text names. See differences.md.
const PASTES_QT_WOULD_MOVE: [&[(&str, &str)]; 4] = [
    &[("x-special/gnome-copied-files", "cut"), ("text/plain", "/")],
    &[("x-special/gnome-copied-files", "cut\nhttps://x.example/a"), ("text/plain", "/")],
    &[("text/uri-list", "https://x.example/a\r\n"), ("application/x-kde-cutselection", "1"), ("text/plain", "/")],
    &[("text/uri-list", "/\r\n"), ("application/x-kde-cutselection", "1")],
];

#[test]
fn unusual_pastes_match_qt() {
    let mut would_move = 0;
    for row in rows(&golden("pastes")) {
        let offered: HashMap<&str, &str> =
            row["formats"].as_object().unwrap().iter().map(|(k, v)| (k.as_str(), text(v))).collect();
        let ours = ClipboardFiles::decode(&mut |format| offered.get(format).map(|v| (*v).into())).unwrap_or_default();
        let mut cut = row["cut"].as_bool().unwrap();
        if PASTES_QT_WOULD_MOVE.iter().any(|paste| paste.iter().copied().collect::<HashMap<_, _>>() == offered) {
            assert!(cut, "{row}");
            would_move += 1;
            cut = false;
        }
        assert_eq!((ours.paths, ours.cut), (paths(&row["paths"]), cut), "{row}");
    }
    assert_eq!(would_move, PASTES_QT_WOULD_MOVE.len());
}

#[test]
fn the_downloads_folder_matches_qt() {
    let config = tempfile::tempdir().unwrap();
    for row in rows(&golden("downloads")) {
        std::fs::write(config.path().join("user-dirs.dirs"), text(&row["content"])).unwrap();
        let ours = desktop::downloads_folder_in(Path::new("/home/you"), config.path());
        assert_eq!(ours.as_os_str(), text(&row["folder"]), "{row}");
    }
}

#[test]
fn programs_that_do_not_start_are_explained_as_in_qt() {
    let root = tempfile::tempdir().unwrap();
    let at = |name: &str| root.path().join(name);
    for (name, mode) in [("file", 0o644), ("program", 0o500)] {
        write(&at(name), b"x");
        std::fs::set_permissions(at(name), Permissions::from_mode(mode)).unwrap();
    }
    std::fs::create_dir(at("folder")).unwrap();
    std::fs::create_dir(at("closed")).unwrap();
    std::fs::set_permissions(at("closed"), Permissions::from_mode(0o600)).unwrap();
    let user_goes_anywhere = std::fs::metadata(at("closed/.")).is_ok();
    for row in rows(&golden("start_failures")) {
        if user_goes_anywhere && row["folder"] == "%1/closed" {
            eprintln!("skipped {row}: this user can enter any folder");
            continue;
        }
        let real = |value: &Value| text(value).replace("%1", root.path().to_str().unwrap());
        let (send, receive) = std::sync::mpsc::channel();
        launcher::run(&real(&row["program"]).into(), &[], real(&row["folder"]).as_ref(), move |result| {
            send.send(result).unwrap()
        });
        let ours = receive.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
        assert_eq!((ours.started, String::from_utf8(ours.err).unwrap().as_str()), (false, text(&row["error"])), "{row}");
    }
    std::fs::set_permissions(at("closed"), Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn failure_output_matches_qt() {
    for row in rows(&golden("failure_output")) {
        assert_eq!(launcher::readable_tail(text(&row["output"]).as_bytes()), strings(&row["lines"]), "{row}");
    }
}
