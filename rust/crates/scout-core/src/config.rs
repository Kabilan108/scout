//! scout.conf. Qt source: config.cpp, and startup::checkConfig for `check`.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use crate::keymap::{self, KeyMap};
use crate::listing::SortKey;
use crate::theme::ThemeMode;
use crate::{actions, commands, os_message};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigLine {
    pub number: usize,
    pub text: String,
    /// False when an error makes running the line pointless.
    pub run: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigReport {
    pub lines: Vec<ConfigLine>,
    pub errors: Vec<String>,
    pub notes: Vec<String>,
}

impl ConfigReport {
    /// What `scout --check-config` prints. Errors come last so they survive a truncated build log.
    pub fn format(&self, path: &Path) -> String {
        let mut out = format!("scout.conf: {}\n", path.display());
        for (title, lines) in [("info", &self.notes), ("errors", &self.errors)] {
            if !lines.is_empty() {
                out += &format!("{title}:\n");
                out.extend(lines.iter().map(|line| format!("  {line}\n")));
            }
        }
        out += &match self.errors.len() {
            0 => "no errors\n".to_owned(),
            1 => "1 error\n".to_owned(),
            n => format!("{n} errors\n"),
        };
        out
    }
}

/// $XDG_CONFIG_HOME/scout/scout.conf
pub fn default_path() -> PathBuf {
    commands::xdg_dir(std::env::var_os("XDG_CONFIG_HOME"), &commands::home_dir(), ".config").join("scout/scout.conf")
}

/// The config's text as [`analyze`] expects it: no byte order mark or carriage returns, invalid UTF-8 replaced.
pub fn read(path: &Path) -> io::Result<String> {
    if path.is_dir() {
        return Err(io::Error::other("file to open is a directory"));
    }
    let text = String::from_utf8_lossy(&std::fs::read(path)?).replace('\r', "");
    Ok(text.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(text))
}

const FLAGS: [&str; 6] = ["hidden", "dirs-first", "reverse", "preview", "line-numbers", "diagnostics"];

pub fn option_names() -> &'static [&'static str] {
    &["hidden", "dirs-first", "reverse", "preview", "line-numbers", "sort", "theme", "font", "font-size", "editor", "diagnostics"]
}

/// The problem with `set name value`, if there is one.
pub fn check_option(name: &str, value: &str) -> Option<String> {
    let v = value.trim().to_lowercase();
    let problem = match name {
        "" => return Some(format!("set needs an option: {}", option_names().join(", "))),
        _ if FLAGS.contains(&name) => {
            let known = ["", "toggle", "true", "false", "on", "off", "yes", "no", "1", "0"].contains(&v.as_str());
            return (!known).then(|| format!("{name} takes true, false or toggle, not {value}"));
        }
        "sort" => {
            let words: Vec<&str> = v.split(' ').filter(|w| !w.is_empty()).collect();
            let ok = match words.as_slice() {
                [key] => *key == "reverse" || sort_key(key).is_some(),
                [key, "reverse"] => sort_key(key).is_some(),
                _ => false,
            };
            (!ok).then_some("sort takes name, size, modified or extension, then optionally reverse")
        }
        "theme" => (!["auto", "dark", "light"].contains(&v.as_str())).then_some("theme takes auto, dark or light"),
        "font" => v.is_empty().then_some("font needs a family name"),
        "font-size" => {
            let ok = v.parse::<f64>().is_ok_and(|size| (6.0..=32.0).contains(&size));
            (!ok).then_some("font-size needs a number from 6 to 32")
        }
        "editor" => None,
        _ => return Some(format!("unknown option: {name}")),
    };
    problem.map(str::to_owned)
}

fn sort_key(name: &str) -> Option<SortKey> {
    Some(match name {
        "name" => SortKey::Name,
        "size" => SortKey::Size,
        "modified" | "mtime" => SortKey::Modified,
        "extension" | "ext" => SortKey::Extension,
        _ => return None,
    })
}

/// A checked `set` line. `None` for a flag means toggle.
#[derive(Clone, Debug, PartialEq)]
pub enum Setting {
    Hidden(Option<bool>),
    DirsFirst(Option<bool>),
    Reverse(Option<bool>),
    Preview(Option<bool>),
    LineNumbers(Option<bool>),
    /// Read when scout starts, see [`wants_diagnostics`].
    Diagnostics(Option<bool>),
    /// Sort key, if named, and whether `reverse` was given. With a key, `reverse` turns reversing on, and
    /// without `reverse` it stays as it was. On its own, `reverse` toggles it.
    Sort(Option<SortKey>, bool),
    Theme(ThemeMode),
    Font(String),
    FontSize(f64),
    Editor(String),
}

/// Same problems as [`check_option`]. Quoted spaces around a value pass that check but aren't trimmed here,
/// so `set theme ' dark '` means auto.
pub fn parse_option(name: &str, value: &str) -> Result<Setting, String> {
    if let Some(problem) = check_option(name, value) {
        return Err(problem);
    }
    let v = value.to_lowercase();
    let flag = || match v.as_str() {
        "" | "toggle" => None,
        on => Some(["true", "on", "yes", "1"].contains(&on)),
    };
    Ok(match name {
        "hidden" => Setting::Hidden(flag()),
        "dirs-first" => Setting::DirsFirst(flag()),
        "reverse" => Setting::Reverse(flag()),
        "preview" => Setting::Preview(flag()),
        "line-numbers" => Setting::LineNumbers(flag()),
        "diagnostics" => Setting::Diagnostics(flag()),
        "sort" => return parse_sort(&commands::split(value)),
        "theme" => Setting::Theme(match v.as_str() {
            "dark" => ThemeMode::Dark,
            "light" => ThemeMode::Light,
            _ => ThemeMode::Auto,
        }),
        "font" => Setting::Font(value.to_owned()),
        "font-size" => Setting::FontSize(value.trim().parse().map_err(|_| "font-size needs a number".to_owned())?),
        "editor" => Setting::Editor(value.to_owned()),
        _ => return Err(format!("unknown option: {name}")),
    })
}

/// Whether scout.conf turns diagnostics on. They belong to the process and not to a window, so the service has to know
/// before its first one.
pub fn wants_diagnostics(text: &str) -> bool {
    let setting = |line: &str| match commands::split(line.trim()).as_slice() {
        [set, name, value @ ..] if set == "set" && name == "diagnostics" => parse_option(name, &value.join(" ")).ok(),
        _ => None,
    };
    text.split('\n').filter_map(setting).fold(false, |on, setting| match setting {
        Setting::Diagnostics(wanted) => wanted.unwrap_or(!on),
        _ => on,
    })
}

/// The arguments of the `sort` command, which takes more than `set sort` does: words after the key are ignored
/// unless the first is exactly `reverse`.
pub fn parse_sort(arguments: &[String]) -> Result<Setting, String> {
    let key = arguments.first().map(|key| key.to_lowercase()).unwrap_or_default();
    if key == "reverse" {
        return Ok(Setting::Sort(None, true));
    }
    match sort_key(&key) {
        Some(key) => Ok(Setting::Sort(Some(key), arguments.get(1).is_some_and(|word| word == "reverse"))),
        None => Err("sort by name, size, modified, extension or reverse".to_owned()),
    }
}

/// The command line that `map <keys> ...` binds: `map gw 'cd ~/work'` and `map gw cd ~/work` agree.
/// `arguments` are the words after `map`.
pub fn map_command(arguments: &[String]) -> String {
    match arguments {
        [_, command] => command.clone(),
        [_, words @ ..] => words.iter().map(|word| commands::quote(word)).collect::<Vec<_>>().join(" "),
        [] => String::new(),
    }
}

/// A mapped command may leave out required arguments: the key then opens the prompt for them.
fn check_command(words: &[String], action_names: &BTreeSet<String>, home: &Path, mapped: bool) -> Option<String> {
    let (name, arguments) = words.split_first()?;
    let Some(command) = commands::find(name) else { return Some(format!("unknown command {name}")) };
    let Some(first) = arguments.first() else {
        return (command.requires_args && !mapped).then(|| format!("{name} needs {}", command.usage));
    };
    match name.as_str() {
        "set" => check_option(first, &arguments[1..].join(" ")),
        "action" => actions::parse(arguments, home).1,
        "menu" => actions::check_menu(arguments, action_names),
        "run-action" => (!action_names.contains(first)).then(|| format!("no action named {first}")),
        "map" => {
            if arguments.len() < 2 {
                return Some("usage: map <keys> <command>".to_owned());
            }
            let keys = keymap::parse_sequence(first);
            if keys.is_empty() {
                return Some("map needs keys before the command".to_owned());
            }
            if let Some(unknown) = keys.iter().find(|token| !keymap::is_valid_token(token)) {
                return Some(format!("map {first}: unknown key {unknown}"));
            }
            let inner = commands::split(&map_command(arguments));
            if inner.is_empty() {
                return Some(format!("map {first}: no command"));
            }
            check_command(&inner, action_names, home, true).map(|problem| format!("map {first}: {problem}"))
        }
        _ => None,
    }
}

fn list_some(mut items: Vec<String>) -> String {
    const SHOWN: usize = 6;
    items.sort();
    let more = items.len().saturating_sub(SHOWN);
    items.truncate(SHOWN);
    let listed = items.join(", ");
    if more > 0 { format!("{listed} and {more} more") } else { listed }
}

/// Checks a config without running it: unknown commands (inside `map` too), bad `set` options and values, broken
/// `action` and `menu` lines, and bindings that are a strict prefix of another or extend one. Only conflicts the
/// config introduces are errors. `home` is what `~` in an action's icon or program stands for.
pub fn analyze(text: &str, defaults: &KeyMap, home: &Path) -> ConfigReport {
    let mut report = ConfigReport::default();
    let mut errors: Vec<(usize, String)> = Vec::new();
    let mut keys = defaults.clone();
    let mut mapped_at: BTreeMap<String, usize> = BTreeMap::new();
    let mut action_at: BTreeMap<String, usize> = BTreeMap::new();
    let mut menu: Option<(usize, Vec<String>)> = None;
    // Collected first, since `menu` and `map` lines may come before the actions they name.
    let action_names: BTreeSet<String> = text
        .split('\n')
        .map(commands::split)
        .filter(|words| words.first().is_some_and(|w| w == "action"))
        .map(|words| actions::parse(&words[1..], home).0.name)
        .filter(|name| !name.is_empty())
        .collect();

    for (index, line) in text.split('\n').enumerate() {
        let (number, line) = (index + 1, line.trim());
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let words = commands::split(line);
        let mut run = true;
        if let Some(problem) = check_command(&words, &action_names, home, false) {
            errors.push((number, problem));
            run = false;
        } else if let [command, first, ..] = words.as_slice() {
            let sequence = keymap::parse_sequence(first).concat();
            match command.as_str() {
                "action" => {
                    if let Some(earlier) = action_at.get(first) {
                        errors.push((number, format!("action {first} is already defined on line {earlier}")));
                        run = false;
                    } else {
                        action_at.insert(first.clone(), number);
                    }
                }
                "menu" => {
                    if let Some((earlier, _)) = menu {
                        report.notes.push(format!("line {number}: menu replaces the one on line {earlier}"));
                    }
                    menu = Some((number, words[1..].to_vec()));
                }
                "map" => {
                    let command = map_command(&words[1..]);
                    if let Some(default) = defaults.binding(first).filter(|d| d.command != command) {
                        report.notes.push(format!(
                            "line {number}: map {sequence} overrides the default {sequence} ({})",
                            default.command
                        ));
                    }
                    keys.bind(first, &command, &command, true);
                    mapped_at.insert(sequence, number);
                }
                "unmap" => {
                    match keys.binding(first) {
                        None => {
                            report.notes.push(format!("line {number}: unmap {sequence} does nothing; {sequence} isn't bound"))
                        }
                        Some(bound) if !bound.from_config => report
                            .notes
                            .push(format!("line {number}: unmap {sequence} removes the default {sequence} ({})", bound.command)),
                        Some(_) => {}
                    }
                    keys.unbind(first);
                    mapped_at.remove(&sequence);
                }
                _ => {}
            }
        }
        report.lines.push(ConfigLine { number, text: line.to_owned(), run });
    }

    if let Some((number, items)) = menu.filter(|(_, items)| !items.iter().any(|item| item == "actions")) {
        let missing: Vec<String> = action_at.into_keys().filter(|name| !items.contains(name)).collect();
        if !missing.is_empty() {
            let missing = list_some(missing);
            report.notes.push(format!("line {number}: menu leaves out {missing}; list them or add `actions`"));
        }
    }

    errors.extend(conflicts(&keys, &mapped_at));
    errors.sort_by_key(|(number, _)| *number);
    report.errors = errors.into_iter().map(|(number, problem)| format!("line {number}: {problem}")).collect();
    report
}

/// Each conflicting pair is reported once, at the later of the two lines.
fn conflicts(keys: &KeyMap, mapped_at: &BTreeMap<String, usize>) -> Vec<(usize, String)> {
    let line_of = |b: &keymap::Binding| mapped_at.get(&b.keys.concat()).copied().unwrap_or_default();
    let mut errors = Vec::new();
    for b in keys.bindings().filter(|b| b.from_config) {
        let line = line_of(b);
        let mut longer = Vec::new();
        let mut shorter = Vec::new();
        for other in keys.bindings() {
            if other.keys == b.keys || (other.from_config && line_of(other) > line) {
                continue;
            }
            if other.keys.starts_with(&b.keys) {
                longer.push(other.keys.concat());
            } else if b.keys.starts_with(&other.keys) {
                shorter.push(other.keys.concat());
            }
        }
        let sequence = b.keys.concat();
        if !longer.is_empty() {
            let longer = list_some(longer);
            let problem = format!("map {sequence} is a prefix of other bindings ({longer}), so it only runs after a pause");
            errors.push((line, problem));
        }
        errors.extend(shorter.into_iter().map(|s| {
            let problem = format!("map {sequence} starts with {s}, which is bound on its own, so {s} only runs after a pause");
            (line, problem)
        }));
    }
    errors
}

/// `scout --check-config [FILE]`: the text to print and the exit status. `explicit` means the user named the file.
pub fn check(path: &Path, explicit: bool, defaults: &KeyMap, home: &Path) -> (String, u8) {
    match read(path) {
        Ok(text) => {
            let report = analyze(&text, defaults, home);
            (report.format(path), u8::from(!report.errors.is_empty()))
        }
        Err(_) if !explicit && !path.exists() => (format!("no config at {}; scout uses its defaults\n", path.display()), 0),
        Err(error) => (format!("scout.conf: can't read {}: {}\n", path.display(), os_message(&error)), 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    const HOME: &str = "/home/you";

    fn defaults() -> KeyMap {
        let mut keys = KeyMap::default();
        for (sequence, command, description) in commands::default_bindings(&Path::new(HOME).join("Downloads")) {
            keys.bind(&sequence, &command, &description, false);
        }
        keys
    }

    fn report(text: &str) -> ConfigReport {
        analyze(text, &defaults(), Path::new(HOME))
    }

    #[test]
    fn finds_errors_and_overrides() {
        let r = report(
            "# a comment
set hidden yes
set hidden maybe
set colour red
bogus
map gd cd /tmp
map g cd ~
map ggx top
map zz nope
map <Foo> top
unmap q
unmap zq
map <C-y> 'set theme pink'
map ab top
map a down
mkdir
map '' top
map zx ''
map zs sort
map zt set
",
        );
        assert_eq!(
            r.errors,
            [
                "line 3: hidden takes true, false or toggle, not maybe",
                "line 4: unknown option: colour",
                "line 5: unknown command bogus",
                "line 7: map g is a prefix of other bindings (g/, gb, gc, gd, gg, gh and 5 more), so it only runs after a pause",
                "line 8: map ggx starts with g, which is bound on its own, so g only runs after a pause",
                "line 8: map ggx starts with gg, which is bound on its own, so gg only runs after a pause",
                "line 9: map zz: unknown command nope",
                "line 10: map <Foo>: unknown key <Foo>",
                "line 13: map <C-y>: theme takes auto, dark or light",
                "line 15: map a is a prefix of other bindings (ab), so it only runs after a pause",
                "line 16: mkdir needs <name>",
                "line 17: map needs keys before the command",
                "line 18: map zx: no command",
            ]
        );
        assert_eq!(
            r.notes,
            [
                "line 6: map gd overrides the default gd (cd /home/you/Downloads)",
                "line 11: unmap q removes the default q (close-tab)",
                "line 12: unmap zq does nothing; zq isn't bound",
                "line 15: map a overrides the default a (create)",
            ]
        );
        assert_eq!(r.lines.len(), 19);
        // A mapped command without arguments opens its prompt.
        assert!(r.lines[17].run && r.lines[18].run);
        assert!(r.lines[0].run);
        assert!(!r.lines[1].run);
        assert!(r.lines[6].run, "shadowing still binds");
    }

    #[test]
    fn check_prints_a_report_and_a_status() {
        let root = tempfile::tempdir().unwrap();
        let run = |name: &OsStr, text: Option<&[u8]>, explicit| {
            let path = root.path().join(name);
            if let Some(text) = text {
                std::fs::write(&path, text).unwrap();
            }
            let (out, status) = check(&path, explicit, &defaults(), Path::new(HOME));
            (out.replace(&path.display().to_string(), "PATH"), status)
        };
        let good = b"set sort modified reverse\r\nmap gw cd '~/my work'\r\nunmap gr\r\n";
        let removed = "scout.conf: PATH\ninfo:\n  line 3: unmap gr removes the default gr (cd ~/repos)\nno errors\n";
        assert_eq!(run("good.conf".as_ref(), Some(good), true), (removed.into(), 0));
        assert_eq!(run(OsStr::from_bytes(b"g\xffod.conf"), Some(good), true), (removed.into(), 0));
        let sideways = "scout.conf: PATH\nerrors:\n  line 1: sort takes name, size, modified or extension, then optionally reverse\n1 error\n";
        assert_eq!(run("bad.conf".as_ref(), Some(b"set sort sideways\n"), true), (sideways.into(), 1));
        let missing = "scout.conf: can't read PATH: No such file or directory\n";
        assert_eq!(run("missing.conf".as_ref(), None, true), (missing.into(), 1));
        assert_eq!(run("missing.conf".as_ref(), None, false), ("no config at PATH; scout uses its defaults\n".into(), 0));
        let folder = "scout.conf: can't read PATH: file to open is a directory\n";
        std::fs::create_dir(root.path().join("dir")).unwrap();
        assert_eq!(run("dir".as_ref(), None, false), (folder.into(), 1));
        // The mark is skipped as QString::fromUtf8 does; left in, "set" would be an unknown command.
        assert_eq!(run("bom.conf".as_ref(), Some(b"\xef\xbb\xbfset font \xff\n"), true).1, 0);
    }

    #[test]
    fn checks_actions_and_menus() {
        let r = report("menu open | nas | actions\nmap bs run-action nas\naction nas 'Send to NAS' --confirm send 'My Share'\n");
        assert_eq!((r.errors.len(), r.notes.len()), (0, 0));
        let r = report(
            "action
action a
action copy Copy cp
action b B --loud x
action c C --icon share.svg x
action d D --confirm
action e E x
action e E y
menu open nope
menu open copy open
map bn run-action nope
menu open
menu copy
",
        );
        assert_eq!(
            r.errors,
            [
                "line 1: action needs <name> <label> [options] <program>",
                "line 2: action a needs a label after its name",
                "line 3: action copy: that name belongs to a built-in menu item",
                "line 4: action b: unknown option --loud",
                "line 5: action c: --icon needs an image path starting with / or ~/",
                "line 6: action d needs a program to run",
                "line 8: action e is already defined on line 7",
                "line 9: menu: no item or action named nope",
                "line 10: menu lists open twice",
                "line 11: map bn: no action named nope",
            ]
        );
        assert_eq!(
            r.notes,
            ["line 13: menu replaces the one on line 12", "line 13: menu leaves out e; list them or add `actions`",]
        );
    }

    #[test]
    fn options_become_settings() {
        for (name, value, setting) in [
            ("hidden", "", Setting::Hidden(None)),
            ("dirs-first", "Toggle", Setting::DirsFirst(None)),
            ("reverse", "YES", Setting::Reverse(Some(true))),
            ("preview", "off", Setting::Preview(Some(false))),
            ("line-numbers", " 1 ", Setting::LineNumbers(Some(false))),
            ("sort", "ext reverse", Setting::Sort(Some(SortKey::Extension), true)),
            ("sort", "SIZE", Setting::Sort(Some(SortKey::Size), false)),
            ("sort", "size REVERSE", Setting::Sort(Some(SortKey::Size), false)),
            ("sort", "reverse", Setting::Sort(None, true)),
            ("theme", "Dark", Setting::Theme(ThemeMode::Dark)),
            ("theme", " dark ", Setting::Theme(ThemeMode::Auto)),
            ("font", "JetBrains Mono", Setting::Font("JetBrains Mono".into())),
            ("font-size", " 11.5 ", Setting::FontSize(11.5)),
            ("editor", "nvim -p", Setting::Editor("nvim -p".into())),
        ] {
            assert_eq!(parse_option(name, value), Ok(setting), "set {name} {value:?}");
        }
        assert!(parse_option("font-size", "nan").is_err());
    }

    #[test]
    fn diagnostics_are_off_until_asked_for() {
        for (text, wanted) in [
            ("", false),
            ("# set diagnostics true\nset hidden true", false),
            ("map gd set diagnostics true", false),
            ("  set diagnostics true  ", true),
            ("set 'diagnostics' ON", true),
            ("set diagnostics", true),
            ("set diagnostics true\nset diagnostics off", false),
            ("set diagnostics true\nset diagnostics maybe", true),
        ] {
            assert_eq!(wants_diagnostics(text), wanted, "{text}");
        }
        assert!(check_option("diagnostics", "maybe").is_some());
    }

    #[test]
    fn sort_takes_a_key_or_reverse() {
        let sort = |line| parse_sort(&commands::split(line));
        assert_eq!(sort("mtime reverse"), Ok(Setting::Sort(Some(SortKey::Modified), true)));
        assert_eq!(sort("name whatever"), Ok(Setting::Sort(Some(SortKey::Name), false)));
        assert_eq!(sort("Reverse size"), Ok(Setting::Sort(None, true)));
        assert_eq!(sort("up"), Err("sort by name, size, modified, extension or reverse".into()));
    }
}
