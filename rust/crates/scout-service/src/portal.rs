//! What the portal's options mean, and the results it gets back.

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use scout_core::chooser::{
    Choice, ChooserMode, ChooserRequest, ChooserResult, FileFilter, FilterRule, clean_path, plain_file_name,
};
use scout_core::clipboard::file_url;
use zbus::zvariant::{OwnedValue, Value};

pub type Options = HashMap<String, OwnedValue>;
/// A filter as it travels: a name and `(kind, pattern)` rules.
pub type WireFilter = (String, Vec<(u32, String)>);
type WireChoice = (String, String, Vec<(String, String)>, String);

/// Also returns the filters as they came, because the chosen one must go back unchanged.
/// Fails on a file name that names no file: leaving it out would shift the others in the results.
pub fn request_from(
    mode: ChooserMode,
    title: String,
    parent_window: String,
    options: &Options,
    home: &Path,
) -> Result<(ChooserRequest, Vec<WireFilter>), String> {
    let open = mode == ChooserMode::Open;
    let mut filters: Vec<WireFilter> = get(options, "filters").unwrap_or_default();
    let mut current_filter = None;
    if let Some(current) = get::<WireFilter>(options, "current_filter") {
        current_filter = filters.iter().position(|f| *f == current);
        if filters.is_empty() && !current.1.is_empty() {
            filters.push(current);
            current_filter = Some(0);
        }
    }
    let choices: Vec<WireChoice> = get(options, "choices").unwrap_or_default();
    let files: Vec<Vec<u8>> = get(options, "files").unwrap_or_default();
    let current_file = path(options, "current_file");
    let current_folder = path(options, "current_folder")
        .filter(|folder| folder.is_dir())
        .unwrap_or_else(|| current_file.as_deref().map_or(home, |file| file.parent().unwrap_or(Path::new("/"))).into());
    let request = ChooserRequest {
        mode,
        title,
        accept_label: get(options, "accept_label").unwrap_or_default(),
        multiple: open && get(options, "multiple").unwrap_or(false),
        directory: open && get(options, "directory").unwrap_or(false),
        filters: filters.iter().map(filter_from).collect(),
        current_filter,
        choices: choices.into_iter().map(|(id, label, options, selected)| Choice { id, label, options, selected }).collect(),
        current_name: get(options, "current_name").unwrap_or_default(),
        current_folder,
        current_file,
        files: files.into_iter().map(file_name).collect::<Result<_, _>>()?,
        parent_window,
    };
    Ok((request, filters))
}

pub fn results_from(mode: ChooserMode, filters: &[WireFilter], result: ChooserResult) -> HashMap<&'static str, Value<'static>> {
    let uris: Vec<String> = result.paths.iter().map(|p| file_url(p)).collect();
    let mut results = HashMap::from([("uris", Value::from(uris))]);
    if !result.choices.is_empty() {
        results.insert("choices", Value::from(result.choices));
    }
    if let Some(filter) = result.filter.and_then(|i| filters.get(i)) {
        results.insert("current_filter", Value::from(filter.clone()));
    }
    if mode == ChooserMode::Open {
        results.insert("writable", Value::from(true));
    }
    results
}

fn filter_from((name, rules): &WireFilter) -> FileFilter {
    let rule = |(kind, pattern): &(u32, String)| match kind {
        0 => FilterRule::Glob(pattern.clone()),
        _ => FilterRule::Mime(pattern.clone()),
    };
    FileFilter { name: name.clone(), rules: rules.iter().map(rule).collect() }
}

/// `None` for a missing option and for one of another type.
fn get<T: TryFrom<OwnedValue>>(options: &Options, key: &str) -> Option<T> {
    options.get(key)?.try_clone().ok()?.try_into().ok()
}

/// `None` for a relative path too: relative to what, the caller can't say.
fn path(options: &Options, key: &str) -> Option<PathBuf> {
    let mut bytes = get::<Vec<u8>>(options, key).or_else(|| get::<String>(options, key).map(String::into_bytes))?;
    bytes.truncate(bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len()));
    let path = PathBuf::from(OsString::from_vec(bytes));
    path.is_absolute().then(|| clean_path(&path))
}

fn file_name(bytes: Vec<u8>) -> Result<OsString, String> {
    let given = OsString::from_vec(bytes);
    plain_file_name(&given).map(ToOwned::to_owned).ok_or_else(|| format!("not a file name: {given:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn option(value: impl Into<Value<'static>>) -> OwnedValue {
        value.into().try_into().unwrap()
    }

    fn filter(name: &str, kind: u32, pattern: &str) -> WireFilter {
        (name.into(), vec![(kind, pattern.into())])
    }

    fn open(options: &Options) -> (ChooserRequest, Vec<WireFilter>) {
        request_from(ChooserMode::Open, "Pick".into(), String::new(), options, Path::new("/home/me")).unwrap()
    }

    #[test]
    fn options_and_results() {
        let folder = tempfile::tempdir().unwrap();
        let mut bytes = folder.path().as_os_str().as_encoded_bytes().to_vec();
        bytes.push(0);
        let filters = vec![filter("Images", 1, "image/*"), filter("All", 0, "*")];
        let options = Options::from([
            ("multiple".into(), option(true)),
            ("accept_label".into(), option("_Upload")),
            ("current_folder".into(), option(bytes)),
            ("filters".into(), option(filters.clone())),
            ("current_filter".into(), option(filters[1].clone())),
        ]);
        let (request, wire) = open(&options);
        assert!(request.multiple);
        assert_eq!(request.current_folder, folder.path());
        let rules: Vec<_> = request.filters.iter().map(|f| f.rules.as_slice()).collect();
        assert_eq!(rules, [[FilterRule::Mime("image/*".into())], [FilterRule::Glob("*".into())]]);
        assert_eq!(request.current_filter, Some(1));
        assert_eq!(request.accept_label, "_Upload");

        let twins = vec![filter("Images", 0, "*.png"), filter("Images", 0, "*.jpg")];
        for (i, twin) in twins.iter().enumerate() {
            let same =
                Options::from([("filters".into(), option(twins.clone())), ("current_filter".into(), option(twin.clone()))]);
            assert_eq!(open(&same).0.current_filter, Some(i), "filters are told apart by their rules too");
        }

        let result = ChooserResult {
            paths: vec!["/tmp/a b.png".into(), OsString::from_vec(b"/tmp/\xff".to_vec()).into()],
            filter: Some(0),
            choices: vec![("encoding".into(), "utf8".into())],
        };
        let results = results_from(ChooserMode::Open, &wire, result.clone());
        assert_eq!(results["uris"], Value::from(vec!["file:///tmp/a%20b.png", "file:///tmp/%FF"]));
        assert_eq!(results["current_filter"], Value::from(filters[0].clone()));
        assert_eq!(results["choices"], Value::from(vec![("encoding", "utf8")]));
        assert_eq!(results["writable"], Value::from(true));
        for mode in [ChooserMode::Save, ChooserMode::SaveFiles] {
            assert!(!results_from(mode, &wire, result.clone()).contains_key("writable"));
        }
        let plain = results_from(ChooserMode::Save, &wire, ChooserResult::default());
        assert_eq!(plain, HashMap::from([("uris", Value::from(Vec::<String>::new()))]));
    }

    #[test]
    fn only_clean_absolute_paths_count() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().to_str().unwrap();
        std::fs::create_dir(folder.path().join("a")).unwrap();
        let ask = |folder: &str, file: &str| {
            let options = Options::from([
                ("current_folder".into(), option(folder.as_bytes().to_vec())),
                ("current_file".into(), option(file.as_bytes().to_vec())),
            ]);
            let (request, _) = open(&options);
            (request.current_folder, request.current_file)
        };
        let (a, home) = (folder.path().join("a"), PathBuf::from("/home/me"));
        assert_eq!(ask(&format!("{root}/./a/../a//\0junk"), ""), (a.clone(), None));
        assert_eq!(ask(".", "notes.txt"), (home.clone(), None));
        assert_eq!(ask("src", "../x"), (home, None));
        assert_eq!(ask("src", &format!("{root}/b/../a/new.txt")), (a.clone(), Some(a.join("new.txt"))));
        assert_eq!(ask("", "/new.txt"), ("/".into(), Some("/new.txt".into())));
    }

    #[test]
    fn names_that_name_no_file_are_refused() {
        for name in ["", "\0x", ".", "..", "a/", "a/..\0"] {
            let files = vec![b"fine.txt\0".to_vec(), name.as_bytes().to_vec()];
            let options = Options::from([("files".into(), option(files))]);
            let request = request_from(ChooserMode::SaveFiles, String::new(), String::new(), &options, Path::new("/"));
            assert!(request.is_err(), "{name:?}: {request:?}");
        }
    }

    #[test]
    fn a_lone_current_filter_becomes_the_only_one() {
        let options = Options::from([("current_filter".into(), option(filter("Odd", 7, "image/*")))]);
        let (request, wire) = open(&options);
        assert_eq!(request.current_filter, Some(0));
        assert_eq!(request.filters[0].rules, [FilterRule::Mime("image/*".into())]);
        let result = ChooserResult { filter: Some(0), ..ChooserResult::default() };
        assert_eq!(results_from(ChooserMode::Open, &wire, result)["current_filter"], Value::from(filter("Odd", 7, "image/*")));

        let options = Options::from([
            ("filters".into(), option(vec![filter("Text", 0, "*.txt")])),
            ("current_filter".into(), option(filter("Other", 0, "*.md"))),
        ]);
        let (request, _) = open(&options);
        assert_eq!((request.filters.len(), request.current_filter), (1, None));
    }

    #[test]
    fn folders_fall_back_and_names_keep_their_bytes() {
        let folder = tempfile::tempdir().unwrap();
        let odd = folder.path().join(OsString::from_vec(b"caf\xe9".to_vec()));
        std::fs::create_dir(&odd).unwrap();
        let with_nul = |path: &Path| [path.as_os_str().as_encoded_bytes(), b"\0"].concat();

        let options = Options::from([("current_folder".into(), option(with_nul(&odd)))]);
        assert_eq!(open(&options).0.current_folder, odd);

        let file = odd.join("new.txt");
        let options = Options::from([
            ("current_folder".into(), option(b"/no/such/folder\0".to_vec())),
            ("current_file".into(), option(with_nul(&file))),
            ("multiple".into(), option(true)),
            ("files".into(), option(vec![b"a.txt\0".to_vec(), b"/x/\xff.md\0".to_vec()])),
        ]);
        let (request, _) =
            request_from(ChooserMode::SaveFiles, String::new(), "wayland:abc".into(), &options, Path::new("/home/me")).unwrap();
        assert_eq!(request.current_folder, odd);
        assert_eq!(request.current_file, Some(file));
        assert_eq!(request.files, [OsString::from("a.txt"), OsString::from_vec(b"\xff.md".to_vec())]);
        assert_eq!(request.parent_window, "wayland:abc");
        assert!(!request.multiple, "only open dialogs choose several");

        assert_eq!(open(&Options::new()).0.current_folder, Path::new("/home/me"));
        let wrong_types = Options::from([("filters".into(), option("*.png")), ("multiple".into(), option("yes"))]);
        assert_eq!(open(&wrong_types).0, open(&Options::new()).0);
    }
}
