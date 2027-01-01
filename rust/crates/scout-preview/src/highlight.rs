//! Colors for text files, from Rune's lexers.

use std::path::Path;
use std::time::{Duration, Instant};

use rune_highlights::{HighlightSession, Lang, LineStatus, SessionConfig, StepBudget};
use rune_kit::syntax::lang_for_path;
use scout_core::Cancel;
use scout_core::mime::MimeType;

use crate::Token;

/// What is left past this shows without color.
const MOST_TIME: Duration = Duration::from_millis(500);
/// Longer lines, such as minified code, show without color.
const LONGEST_LINE: usize = 20 * 1024;
/// How much is lexed between looks at the clock and at `cancel`.
const STEP: StepBudget = StepBudget::new(128, 8 * 1024);

/// Names Rune leaves out or calls plain text, some with the closest language it has. Lower case: a whole name,
/// `*.extension`, or `name*`.
pub const MORE_NAMES: [(&str, &str); 42] = [
    ("apacheconf", "httpd.conf httpd2.conf apache.conf apache2.conf .htaccess*"),
    (
        "bash",
        ".bashrc .bash_profile .bash_login .bash_logout .bash_aliases .profile .envrc pkgbuild apkbuild *.ebuild *.eclass *.bb *.bbclass *.spec .cshrc .tcshrc .login *.csh *.tcsh",
    ),
    ("c", "*.dts *.dtsi *.l *.lex *.y"),
    ("cmake", "*.cmake.in"),
    ("coffee", "cakefile *.cson"),
    ("cpp", "*.hcc *.inl *.ino *.pde *.ixx *.cppm *.moc *.yy *.ypp"),
    ("csv", "*.csv"),
    ("desktop", "*.desktop *.kdelnk"),
    ("diff", "*.rej"),
    ("dockerfile", "containerfile"),
    ("dotenv", ".env .env.* *.env"),
    ("glsl", "*.vs *.tcs *.tes"),
    ("groovy", "jenkinsfile"),
    ("haskell", "*.hs-boot *.chs"),
    ("html", "*.xhtml *.xht *.shtml *.jsp *.aspx *.eex *.heex"),
    (
        "ini",
        "*.ini *.cfg *.conf *.cnf *.pls *.reg .gitconfig* .gitmodules* .gitattributes* .editorconfig* .npmrc .kateconfig mimeapps.list",
    ),
    ("json", "flake.lock .arcconfig .kateproject *.ndjson *.gltf *.geojson *.cast *.theme"),
    ("just", "justfile .justfile"),
    ("latex", "*.tikz *.pgf *.bbx *.cbx *.lbx"),
    ("lua", "*.rockspec"),
    ("make", "makefile.* gnumakefile.*"),
    ("markdown", "*.rmd *.qmd"),
    ("mediawiki", "*.mediawiki"),
    ("nginx", "nginx.conf *.nginx"),
    ("perl", "*.pl *.pm"),
    ("po", "*.po *.pot"),
    ("properties", "*.properties"),
    ("puppet", "*.pp"),
    ("purescript", "*.purs"),
    (
        "python",
        "sconstruct sconscript snakefile *.smk build workspace buck *.bzl *.bazel *.sage *.gn *.gni .gn meson.build meson.options meson_options.txt",
    ),
    ("racket", "*.scrbl"),
    ("raku", "*.rakumod *.rakutest *.rakudoc *.pm6"),
    ("ruby", "rakefile gemfile vagrantfile *.gemspec *.rake *.rjs *.rxml"),
    ("sql", "*.ddl"),
    ("systemd", "*.automount *.device *.mount *.path *.service *.slice *.socket *.swap *.target *.timer"),
    ("tcl", "*.exp *.expect"),
    ("toml", "cargo.lock uv.lock poetry.lock"),
    ("tsv", "*.tsv *.tab"),
    ("verilog", "*.vl *.vh"),
    ("xml", "*.docbook *.dtd *.fb2 *.kcfg *.qrc *.rdf *.rss *.scxml *.sgml *.ui *.wsdl *.xbel *.xspf *.dae"),
    ("yaml", ".clang-format .clang-tidy .clangd *.ksy"),
    ("zsh", ".zshrc .zshenv .zprofile .zlogin .zlogout *.zsh"),
];

/// Types whose name isn't also the lexer's once "x-" and "src" are off.
pub const MIME_LANGUAGES: [(&str, &str); 14] = [
    ("application/x-desktop", "desktop"),
    ("application/x-shellscript", "bash"),
    ("application/x-wine-extension-ini", "ini"),
    ("text/tcl", "tcl"),
    ("text/x-c++hdr", "cpp"),
    ("text/x-c++src", "cpp"),
    ("text/x-chdr", "c"),
    ("text/x-literate-haskell", "haskell"),
    ("text/x-objc++src", "objective-cpp"),
    ("text/x-patch", "diff"),
    ("text/x-python3", "python"),
    ("text/x-systemd-unit", "systemd"),
    ("text/x-tex", "latex"),
    ("text/x-texinfo", "latex"),
];

/// By file name, then type, then the `#!` line.
pub fn language(path: &Path, mime: &MimeType, first_line: &str) -> Option<Lang> {
    by_name(path).or_else(|| by_mime(mime)).or_else(|| by_interpreter(first_line))
}

fn lexer(name: &str) -> Option<Lang> {
    Lang::from_name(name).filter(|&lang| lang != Lang::PLAIN)
}

fn by_name(path: &Path) -> Option<Lang> {
    let name = path.file_name()?.to_string_lossy();
    let lower = name.to_lowercase();
    let is = |pattern: &str| match pattern.strip_prefix('*') {
        Some(ending) => lower.len() > ending.len() && lower.ends_with(ending),
        None => pattern.strip_suffix('*').map_or(lower == pattern, |start| lower.starts_with(start)),
    };
    // Whole names first: nginx.conf is more than a *.conf.
    let find = |whole: bool| {
        MORE_NAMES.iter().find(|(_, names)| names.split(' ').any(|p| p.starts_with('*') != whole && is(p))).map(|(lang, _)| *lang)
    };
    // "auto" is Rune's guess for endings it doesn't know. Those stay plain.
    let known = || lang_for_path(&name).filter(|&lang| lang != "auto");
    find(true).or_else(known).or_else(|| find(false)).and_then(lexer)
}

fn by_mime(mime: &MimeType) -> Option<Lang> {
    if let Some((_, lang)) = MIME_LANGUAGES.iter().find(|(name, _)| *name == mime.name) {
        return lexer(lang);
    }
    let (family, kind) = mime.name.split_once('/')?;
    if !matches!(family, "text" | "application") || kind == "plain" {
        return None;
    }
    let kind = kind.strip_prefix("x-").unwrap_or(kind);
    lexer(kind).or_else(|| lexer(kind.strip_suffix("src")?)).or_else(|| {
        let parent = ["application/xml", "application/json"].into_iter().find(|name| mime.inherits(name))?;
        lexer(parent.strip_prefix("application/")?)
    })
}

fn by_interpreter(first_line: &str) -> Option<Lang> {
    let mut words = first_line.strip_prefix("#!")?.split_whitespace();
    let base = |word: &str| word.rsplit('/').next().unwrap_or(word).to_owned();
    let mut program = base(words.next()?);
    if program == "env" {
        program = base(words.find(|word| !word.starts_with('-') && !word.contains('='))?);
    }
    let program = program.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    lexer(match program {
        "dash" | "ash" | "ksh" | "mksh" | "busybox" | "nix-shell" => "bash",
        "node" | "nodejs" | "gjs" | "qjs" => "javascript",
        "deno" | "bun" | "ts-node" | "tsx" => "typescript",
        "pypy" => "python",
        "gawk" | "mawk" | "nawk" => "awk",
        "Rscript" => "r",
        "wish" | "tclsh" => "tcl",
        "pwsh" => "powershell",
        "make" | "gmake" => "make",
        "runghc" | "runhaskell" | "stack" => "haskell",
        other => other,
    })
}

/// One entry per line, or nothing when no line got color. `None` once cancelled.
pub fn tokens(lang: Lang, lines: &[String], cancel: &Cancel) -> Option<Vec<Vec<(u32, Token)>>> {
    let started = Instant::now();
    let config = SessionConfig::new().with_max_line_bytes(Some(LONGEST_LINE));
    let mut session = HighlightSession::with_config(lang, &lines.join("\n"), config);
    while session.is_pending() && started.elapsed() < MOST_TIME {
        if cancel.is_cancelled() {
            return None;
        }
        session.step(0..lines.len(), STEP);
    }
    // Another count would put colors on the wrong lines. A lexer that gave up has none.
    if session.line_count() != lines.len() {
        return Some(Vec::new());
    }
    let mut colored = false;
    let mut runs = Vec::new();
    let mut found = Vec::with_capacity(lines.len());
    for (number, line) in lines.iter().enumerate() {
        if session.line_tokens_into(number, &mut runs) != Some(LineStatus::Ready) {
            runs.clear();
        }
        let mut covered = Vec::new();
        let mut at = 0;
        for (range, token) in &runs {
            // Out of order or out of bounds would be a lexer's bug, and slicing by it a crash.
            if range.start < at || range.end > line.len() || range.is_empty() {
                continue;
            }
            push(&mut covered, range.start - at, Token::Plain);
            push(&mut covered, range.len(), token_named(token.name()));
            at = range.end;
        }
        push(&mut covered, line.len() - at, Token::Plain);
        colored |= covered.iter().any(|&(_, token)| token != Token::Plain);
        found.push(covered);
    }
    Some(if colored { found } else { Vec::new() })
}

fn push(runs: &mut Vec<(u32, Token)>, length: usize, token: Token) {
    let Ok(length @ 1..) = u32::try_from(length) else { return };
    match runs.last_mut() {
        Some((last, same)) if *same == token => *last += length,
        _ => runs.push((length, token)),
    }
}

fn token_named(name: &str) -> Token {
    match name {
        "constant" | "constant.builtin" | "boolean" | "enum" | "string.special.symbol" | "label" => Token::Constant,
        "diff.minus" => Token::Removed,
        "diff.plus" => Token::Added,
        "function" | "function.definition" | "function.method" | "constructor" => Token::Function,
        "title" => Token::Heading,
        "link_text" | "link_uri" => Token::Link,
        "type.jsdoc" => Token::Type,
        "keyword.jsdoc" | "variable.jsdoc" => Token::Comment,
        "tag" | "tag.doctype" | "tag.jsx" | "tag.component.jsx" | "selector" | "selector.id" | "selector.pseudo" => Token::Tag,
        "selector.class" | "attribute" | "attribute.jsx" => Token::Attribute,
        "property" | "property.json_key" => Token::Variable,
        "preproc" | "keyword.operator" => Token::Keyword,
        "text.literal" => Token::String,
        _ => match name.split('.').next().unwrap_or(name) {
            "comment" => Token::Comment,
            "keyword" => Token::Keyword,
            "string" => Token::String,
            "number" => Token::Number,
            "type" | "namespace" | "variant" => Token::Type,
            "variable" => Token::Variable,
            "operator" => Token::Operator,
            "punctuation" => Token::Punctuation,
            "emphasis" | "markup" => Token::Emphasis,
            _ => Token::Plain,
        },
    }
}
