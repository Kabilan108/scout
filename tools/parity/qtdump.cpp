// qtdump OUT_DIR: writes what the Qt build answers for fixed inputs, one JSON
// file per topic, as the reference data for the Rust port's tests. dump.sh
// pins the environment, so the output is the same on every machine.
#include "actions.h"
#include "chooser.h"
#include "clipboard.h"
#include "commands.h"
#include "config.h"
#include "desktopentry.h"
#include "dirmodel.h"
#include "finder.h"
#include "fuzzy.h"
#include "keymap.h"
#include "mainwindow.h"
#include "report.h"
#include "theme.h"

#include <QApplication>
#include <QDir>
#include <QFile>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QMimeData>
#include <QMimeDatabase>

#include <cstdio>
#include <memory>
#include <sys/stat.h>

namespace {

QJsonArray strings(const QStringList &list) { return QJsonArray::fromStringList(list); }

QJsonArray lists(const QList<QStringList> &list) {
    QJsonArray out;
    for (const QStringList &item : list)
        out << strings(item);
    return out;
}

QJsonObject entryJson(const FileEntry &e) {
    return {{"name", e.name}, {"dir", e.isDir}, {"size", e.size}, {"mtime", e.mtime}};
}

QJsonArray splitAndQuote() {
    QJsonArray out;
    for (const char *line :
         {"", "  ", "cd ~/work", "map gw 'cd ~/my work'", "a \"b c\" d", "a\\ b c", "'it''s'", "\"a\\\"b\"", "\"a\\nb\"", "'a\\b'",
          "unterminated 'quote here", "trailing\\", "# comment", "set font JetBrains Mono", "a # b", "a\tb", "''", "\"\" x", "é 'ü ñ'"}) {
        const QString text = QString::fromUtf8(line);
        out << QJsonObject{{"line", text}, {"words", strings(CommandRegistry::split(text))}, {"quoted", CommandRegistry::quote(text)}};
    }
    return out;
}

QJsonArray commandTable(const CommandRegistry &commands) {
    QJsonArray out;
    for (const CommandDef *def : commands.all())
        out << QJsonObject{{"name", def->name}, {"description", def->description}, {"usage", def->usage}, {"requires_args", def->requiresArgs}};
    return out;
}

QJsonArray bindingTable(const KeyMap &keys) {
    QJsonArray out;
    for (const Binding &b : keys.bindings())
        out << QJsonObject{{"keys", strings(b.keys)}, {"command", b.command}, {"description", b.description},
                           {"display", KeyMap::display(b.keys)}};
    return out;
}

QJsonArray keySequences() {
    QJsonArray out;
    for (const char *seq : {"gg", "<C-d>", "<c-D>", "<Space>", " ", "<CR>", "<Enter>", "<Return>", "<Esc>", "<S-Tab>", "<C-S-Tab>", "<A-1>",
                            "<M-1>", "<C-A-x>", "<S-a>", "<lt>", "<", "<Foo>", "<F12>", "<F99>", "g<Down>", "<C-->", "<C-=>", "<C-+>",
                            "<BS>", "<Del>", "<S-Del>", "é", "<C-é>", "<>", "<C->", "<PageDown>", "<pagedown>", "<Insert>", "<F1>", "<F24>", "<F0>", "<F25>", "<S-F2>", "<C-Space>"}) {
        const QString text = QString::fromUtf8(seq);
        const QStringList tokens = KeyMap::parseSequence(text);
        QJsonArray valid;
        for (const QString &t : tokens)
            valid << KeyMap::isValidToken(t);
        out << QJsonObject{{"sequence", text}, {"tokens", strings(tokens)}, {"valid", valid}, {"display", KeyMap::display(tokens)}};
    }
    return out;
}

// Feeds tokens one at a time and records every answer.
QJsonArray keyFeeds(const KeyMap &defaults) {
    KeyMap ambiguous = defaults;
    ambiguous.bind("g", "top", "Overlap", true);
    ambiguous.bind("yyy", "cut", "Longer", true);
    QJsonArray out;
    for (const char *line : {"j", "5 j", "1 2 G", "0", "1 0 j", "g g", "g z", "g <Esc>", "3 g g", "y", "y y", "y y y", "g", "g x", "g q j",
                             "<C-d>", "2 <C-d>", "z h", "<A-3>", "5 <Esc> j", "s x s n", "<Space>", "3 <Space>", "g <Space>", "u v", "9 9 9 9 9 9 9 9 9 9 9 j"}) {
        for (const bool overlap : {false, true}) {
            KeyMap map = overlap ? ambiguous : defaults;
            QJsonArray steps;
            for (const QString &token : QString::fromUtf8(line).split(u' ')) {
                const KeyMap::Result r = map.feed(token);
                QJsonArray next;
                if (map.hasPendingKeys())
                    for (const Continuation &c : map.continuations())
                        next << QJsonObject{{"key", c.key}, {"label", c.label}, {"prefix", c.isPrefix}};
                steps << QJsonObject{{"token", token},
                                     {"kind", r.kind == KeyMap::Result::None      ? "none"
                                              : r.kind == KeyMap::Result::Pending ? "pending"
                                                                                  : "command"},
                                     {"command", r.command},
                                     {"count", r.count},
                                     {"keys", strings(r.keys)},
                                     {"pending", map.isPending()},
                                     {"ambiguous", map.hasAmbiguousExact()},
                                     {"display", map.pendingDisplay()},
                                     {"continuations", next}};
            }
            const KeyMap::Result flushed = map.flush();
            out << QJsonObject{{"overlap", overlap}, {"steps", steps}, {"flush", flushed.command}, {"flush_count", flushed.count}};
        }
    }
    return out;
}

QJsonArray options() {
    QJsonArray out;
    QStringList names = config::optionNames();
    names << "" << "nope";
    for (const QString &name : names)
        for (const char *value : {"", "true", "TOGGLE", "maybe", "0", "1", "false", "on", "off", "yes", "no", "light", "modified reverse", "mtime", "extension", "reverse reverse", "nan", "inf", "-1", "10.5", " 11 ", "name", "size reverse", "reverse", "reverse size", "ext", "auto", "Dark", "5.9",
                                  "6", "32", "32.1", "11pt", "JetBrains Mono"})
            out << QJsonObject{{"name", name}, {"value", value}, {"problem", config::checkOption(name, QString::fromUtf8(value))}};
    return out;
}

QJsonArray configs(const CommandRegistry &commands, const KeyMap &defaults) {
    QJsonArray out;
    for (const char *text :
         {"", "# only a comment\n", "set hidden true\nset sort modified\n", "set\nset nope 1\nset font-size 99\nset hidden maybe\n",
          "map gd cd ~/x\nunmap q\nmap g top\n", "map gw 'cd ~/work'\nmap gw cd ~/other\n", "frobnicate\nmap gz frobnicate\nmap <Foo> down\n",
          "map\nmap x\nunmap\nunmap zz\n", "map ggg down\nmap ggh up\n", "map gn run-action share\naction share 'Share it' --files-only prog a b\n",
          "action\naction Bad!Name x y\naction open Open prog\naction s 'S'\naction s 'S' --nope p\naction t T --icon /none p\n",
          "action a A p\naction a B q\nmenu open | nope | actions\n", "menu\nmenu open open\nmenu open || cut\nmenu actions copy\n",
          "action a A p\naction b B p\nmenu open a\n", "map <C-t> terminal\nmap r rename\nmap cw set hidden toggle\nunmap gg\nmap gg bottom\n",
          "  set   hidden   true  \n\n\tset theme dark\n", "map gx sort size\nsort size\ncd ~/work\n", "run-action none\n",
          "unmap g\nmap g top\nunmap <C-w>\n", "map '' top\nmap zx ''\nmap zs sort\nmap zc cd\n", "menu open\nmenu copy\n",
          "menu open share\naction share S p\n", "map ab down\nmap a up\n", "map a down\nmap ab up\nunmap a\n", "  # indented comment\nset font A # b\n"}) {
        const QString source = QString::fromUtf8(text);
        const ConfigReport report = config::analyze(source, commands, defaults);
        QJsonArray lines;
        for (const ConfigLine &l : report.lines)
            lines << QJsonObject{{"number", l.number}, {"text", l.text}, {"run", l.run}};
        out << QJsonObject{{"text", source}, {"lines", lines}, {"errors", strings(report.errors)}, {"notes", strings(report.notes)},
                           {"report", report.format("/home/you/.config/scout/scout.conf")}};
    }
    return out;
}

QJsonArray actionLines() {
    QJsonArray out;
    for (const char *line : {"share 'Share it' prog", "share 'Share it' --icon ~/i.svg --files-only --confirm --copy-output prog -x 'a b'",
                             "share Share --confirm", "share", "", "1x X p", "_x X p", "open Open p", "actions A p", "x X --bogus p", "x X --icon",
                             "x X --icon rel.svg p", "x '  ' p", "x X -- p", "x X p --confirm", "x X ~/bin/p"}) {
        QString problem;
        const Action a = actions::parse(CommandRegistry::split(QString::fromUtf8(line)), &problem);
        out << QJsonObject{{"line", line},           {"problem", problem},     {"name", a.name},
                           {"label", a.label},       {"icon", a.icon},         {"files_only", a.filesOnly},
                           {"confirm", a.confirm},   {"copy_output", a.copyOutput}, {"command", strings(a.command)}};
    }
    return out;
}

QJsonArray menuLines() {
    QJsonArray out;
    for (const char *line : {"open", "open | copy", "| open", "open |", "open | | copy", "open open", "share", "share actions", "actions actions", "nope", ""}) {
        const QStringList items = QString::fromUtf8(line).split(u' ', Qt::SkipEmptyParts);
        out << QJsonObject{{"items", strings(items)}, {"problem", actions::checkMenu(items, {QStringLiteral("share")})}};
    }
    return out;
}

const QStringList &sampleNames() {
    static const QStringList names = {
        "file1.txt", "file10.txt", "file2.txt", "File3.txt", "file02.txt", "file002.txt", "a", "A", "b", ".hidden", ".Hidden2", "README.md", "readme",
        "archive.tar.gz", "photo.JPG", "photo.jpg", "no extension", "x.", "ä.txt", "z.txt", "Ä2.txt", "é1", "e1", "日本.txt", "1", "01", "10",
        "2", "a-b", "a_b", "a b", "a.b", "99999999999999999999", "99999999999999999998", "file.c", "file.cpp", "src", "Src", "node_modules"};
    return names;
}

QJsonObject naming() {
    QJsonArray compare;
    for (const QString &a : sampleNames())
        for (const QString &b : sampleNames()) {
            const int c = naturalCompare(a, b);
            compare << QJsonArray{a, b, c < 0 ? -1 : c > 0 ? 1 : 0};
        }
    QVector<FileEntry> entries;
    int i = 0;
    for (const QString &name : sampleNames()) {
        FileEntry e;
        e.name = name;
        e.path = "/x/" + name;
        e.isDir = i % 5 == 0;
        e.isRegular = !e.isDir;
        e.size = (i * 7919) % 11 * 1000;
        e.mtime = 1700000000 + (i * 104729) % 7;
        entries << e;
        ++i;
    }
    QJsonArray input;
    for (const FileEntry &e : entries)
        input << entryJson(e);
    QJsonArray sorted;
    for (const auto key : {ViewOptions::Name, ViewOptions::Size, ViewOptions::Modified, ViewOptions::Extension})
        for (const bool reverse : {false, true})
            for (const bool dirsFirst : {false, true}) {
                ViewOptions o;
                o.sort = key;
                o.reverse = reverse;
                o.dirsFirst = dirsFirst;
                QVector<FileEntry> list = entries;
                sortEntries(list, o);
                QStringList names;
                for (const FileEntry &e : list)
                    names << e.name;
                sorted << QJsonObject{{"key", int(key)}, {"reverse", reverse}, {"dirs_first", dirsFirst}, {"names", strings(names)}};
            }
    QJsonArray sizes;
    for (const qint64 n : {0LL, 1LL, 999LL, 1280LL, 1331LL, 1792LL, 10188LL, 10239LL, 10752LL, 11776LL, 1310720LL, 1000LL, 1023LL, 1024LL, 1025LL, 10239LL, 10240LL, 102400LL, 1048575LL, 1048576LL, 1572864LL, 1073741824LL,
                           123456789012LL, 1099511627776LL, 9007199254740991LL})
        sizes << QJsonArray{double(n), humanSize(n)};
    QJsonArray permissions;
    for (const mode_t mode : {0100644, 0100755, 0040755, 0120777, 0104755, 0102755, 0041777, 0100000, 0104644, 0041776, 0020620, 0060660, 0010644, 0140755}) {
        FileEntry e;
        e.mode = mode;
        e.isDir = S_ISDIR(mode);
        e.isSymlink = S_ISLNK(mode);
        permissions << QJsonArray{int(mode), permissionString(e)};
    }
    return {{"compare", compare}, {"entries", input}, {"sorted", sorted}, {"sizes", sizes}, {"permissions", permissions}};
}

QJsonArray matching() {
    QJsonArray out;
    for (const char *pattern : {"", "file", "File", "FILE", "*.txt", "*.TXT", "file?.txt", "[ab]", "[!a]*", "[", "a.b", "*", ".", "ä", "Ä", "e", "日", "file[0-9]*", "\\*", "a.b*", "+", "(", "^a", "file{1,2}*", "*[", "[]a]*", "?"}) {
        const NameMatcher m(QString::fromUtf8(pattern));
        for (const QString &name : sampleNames()) {
            const auto [start, length] = m.span(name);
            out << QJsonObject{{"pattern", QString::fromUtf8(pattern)}, {"glob", m.isGlob()}, {"name", name}, {"start", start}, {"length", length}};
        }
    }
    return out;
}

QJsonArray fuzzyScores() {
    const QStringList paths = sampleNames() + QStringList{"src/mainwindow.cpp", "src/main.cpp", "tests/test_scout.cpp", "docs/Main Window.md", "src/fooBarBaz.rs", "a+b(c)/$x^y.txt", "😀 grin/main.txt", "x😀main",
                                                          "a/b/c/main", "main/", "build/main/", "domain.txt", "xmxaxixn", "Downloads/2026-12-24 report.pdf"};
    QJsonArray out;
    for (const char *query : {"", "main", "Main", "mw", "smc", "fbb", "f1", "rep", "txt", "日", "é", "srcmain", "zzz", "2026", " ", "main cpp", "src/m", "c/main", "+b(", "$x^", "😀", "😀m"})
        for (const QString &path : paths) {
            fuzzy::Match m;
            const bool ok = fuzzy::match(QString::fromUtf8(query), path, &m);
            QJsonArray positions;
            for (const int p : m.positions)
                positions << p;
            if (ok)
                out << QJsonObject{{"query", QString::fromUtf8(query)}, {"path", path}, {"score", m.score}, {"positions", positions}};
            else
                out << QJsonObject{{"query", QString::fromUtf8(query)}, {"path", path}, {"score", QJsonValue::Null}};
        }
    return out;
}

QJsonObject desktop() {
    QJsonArray split;
    for (const char *exec : {"app %f", "app %F", "app %u", "app %U", "app", "\"my app\" --open %f", "app \"a \\\"b\\\"\" %f", "app --name=%c %i %k %f", "app %%f %f",
                             "app 'x y' %U", "app \\\\ %f", "env A=1 app %F --end"})
        split << QJsonObject{{"exec", exec}, {"words", strings(DesktopApps::splitExec(QString::fromUtf8(exec)))}};
    QJsonArray expand;
    const QStringList files = {"/t/a.txt", "/t/b c#1.txt", "/t/50%.txt"};
    for (const char *exec : {"app %f", "app %F", "app %u", "app %U", "app", "app --name=%c %i %k %f", "app %%f %f", "app %d %n %v %m %F", "app --x=%f"})
        for (const bool one : {true, false}) {
            DesktopApp app;
            app.id = "app.desktop";
            app.name = "The App";
            app.icon = "the-icon";
            app.file = "/usr/share/applications/app.desktop";
            app.exec = QString::fromUtf8(exec);
            const QStringList paths = one ? files.mid(0, 1) : files;
            expand << QJsonObject{{"exec", exec}, {"paths", strings(paths)}, {"argv", lists(DesktopApps::commandLines(app, paths))}};
        }
    QJsonArray terminals;
    for (const char *name : {"ghostty", "kitty", "foot", "alacritty", "wezterm", "konsole", "gnome-terminal", "xterm", "/usr/bin/kitty", "unknown"})
        terminals << QJsonObject{{"terminal", name}, {"exec", strings(terminalExecArgs(name))}, {"folder", strings(terminalArgsForDirectory(name, "/t/a b"))}};
    return {{"split", split}, {"expand", expand}, {"terminals", terminals}};
}

QJsonArray mimeTypes() {
    QMimeDatabase db;
    QJsonArray out;
    for (const char *name :
         {"a.txt", "a.md", "a.rs", "a.cpp", "a.h", "a.c", "a.py", "a.js", "a.ts", "a.tsx", "a.json", "a.toml", "a.yaml", "a.yml", "a.nix", "a.lua", "a.go",
          "a.sh", "a.html", "a.css", "a.xml", "a.csv", "a.log", "a.conf", "a.ini", "a.patch", "a.diff", "a.png", "a.JPG", "a.jpeg", "a.webp", "a.gif", "a.svg",
          "a.svgz", "a.avif", "a.heic", "a.heif", "a.jxl", "a.tiff", "a.tif", "a.bmp", "a.ico", "a.psd", "a.xcf", "a.pdf", "a.epub", "a.zip", "a.tar",
          "a.tar.gz", "a.tgz", "a.tar.xz", "a.tar.zst", "a.7z", "a.rar", "a.gz", "a.zst", "a.iso", "a.deb", "a.rpm", "a.jar", "a.mp4", "a.mkv", "a.webm",
          "a.mov", "a.avi", "a.mp3", "a.flac", "a.ogg", "a.opus", "a.wav", "a.m4a", "a.docx", "a.xlsx", "a.odt", "a.ttf", "a.otf", "a.woff2", "a.sqlite",
          "a.desktop", "a.torrent", "a.blend", "a.glb", "a.stl", "Makefile", "CMakeLists.txt", "Dockerfile", "README", "LICENSE", ".gitignore", ".bashrc",
          "a.unknownext", "noext", "a.TXT", "a.ipynb", "a.tex", "a.bib", "a.sql", "a.java", "a.kt", "a.rb", "a.php", "a.swift", "a.vue"}) {
        const QMimeType type = db.mimeTypeForFile(QString::fromUtf8(name), QMimeDatabase::MatchExtension);
        out << QJsonObject{{"name", name}, {"mime", type.name()}, {"comment", type.comment()}, {"text", type.inherits("text/plain")},
                           {"parents", strings(type.allAncestors())}, {"aliases", strings(type.aliases())}};
    }
    return out;
}

QJsonArray clipboard() {
    QJsonArray out;
    const QStringList paths = {"/t/plain.txt", "/t/with space", "/t/ünï.txt", "/t/50%.txt", "/t/a#b?c", "/t/new\nline", "/t/tab\tx", "/t/!$&'()*+,;=:@[]{}|^`~\"<>\\"};
    for (const bool cut : {false, true})
        for (int n = 1; n <= paths.size() + 1; ++n) {
            const QStringList some = n > paths.size() ? paths : QStringList{paths[n - 1]};
            const std::unique_ptr<QMimeData> data(makeFileMimeData(some, cut));
            QJsonObject formats;
            for (const QString &format : data->formats())
                formats.insert(format, QString::fromUtf8(data->data(format)));
            out << QJsonObject{{"paths", strings(some)}, {"cut", cut}, {"formats", formats}};
        }
    return out;
}

QJsonArray redaction() {
    QJsonArray out;
    const auto add = [&out](const QString &home, const QString &line) {
        const QString config = home + QStringLiteral("/.config/scout/scout.conf");
        out << QJsonObject{{"home", home}, {"keep", QJsonArray{config}}, {"line", line}, {"redacted", report::redactHome(line, home, {config})}};
    };
    for (const char *line :
         {"no such directory: ~/nope", "opened /home/you/repos/scout", "'/home/you/my files/a.txt' failed", "/home/you", "/home/yourself/x", "file:///home/you/a%20b",
          "/home/you/.config/scout/scout.conf: 2 errors", "a, /home/you/x, /home/you/y", "%2Fhome%2Fyou%2Fx", "args [/home/you/Down loads/x, --y]",
          "/home/you/.config/scout/scout.conf.bak", "~/a b/c: denied", "copy /home/you/a to /mnt/b", "/home/you/Clients (2026)/Acme/Payroll: denied",
          "one /home/you/a/b\ntwo ~/c/d\nthree", "a~/b", "x/home/you/y", "~", "~root/x", "\"/home/you/a\", (/home/you/b)"})
        add("/home/you", QString::fromUtf8(line));
    for (const char *line : {"/home/you space/a", "file:///home/you%20space/a b", "/home/you/a"})
        add("/home/you space", QString::fromUtf8(line));
    for (const char *line : {"/home/you%/a", "file:///home/you%25/a"})
        add("/home/you%", QString::fromUtf8(line));
    for (const char *line : {"/etc/passwd", "~/x"})
        add("/", QString::fromUtf8(line));
    return out;
}

QJsonArray clipboardParsing() {
    using Formats = QList<std::pair<QString, QByteArray>>;
    const QString gnome = "x-special/gnome-copied-files", uris = "text/uri-list", kde = "application/x-kde-cutselection", plain = "text/plain";
    QJsonArray out;
    for (const Formats &formats : {
             Formats{{gnome, "cut\nfile:///t/a%20b\nfile:///t/c"}}, Formats{{gnome, "copy\nfile:///t/a\n"}}, Formats{{gnome, "copy"}, {uris, "file:///t/z\r\n"}},
             Formats{{gnome, "copy\nhttps://x.example/a"}, {uris, "file:///t/z\r\n"}}, Formats{{uris, "file:///t/a\r\nfile:///t/b%23\r\n"}},
             Formats{{uris, "# comment\r\nfile:///t/a\r\n"}}, Formats{{uris, "file:///t/a\r\n"}, {kde, "1"}}, Formats{{uris, "file:///t/a\r\n"}, {kde, "0"}},
             Formats{{uris, "https://x.example/a\r\nfile:///t/b\r\n"}}, Formats{{uris, "file://localhost/t/a\r\n"}}, Formats{{uris, "file://other/t/a\r\n"}},
             Formats{{plain, "/"}}, Formats{{plain, "/\nfile:///"}}, Formats{{plain, "/\nhello"}}, Formats{{plain, "/no/such/path"}}, Formats{{plain, "  /  \n\n"}}, Formats{}}) {
        QMimeData data;
        QJsonObject in;
        for (const auto &[format, bytes] : formats) {
            data.setData(format, bytes);
            in.insert(format, QString::fromUtf8(bytes));
        }
        const ClipboardFiles files = parseFileMimeData(&data);
        out << QJsonObject{{"formats", in}, {"paths", strings(files.paths)}, {"cut", files.cut}};
    }
    return out;
}

QJsonArray fileFilters() {
    QJsonArray out;
    using Rules = QList<QPair<uint, QString>>;
    for (const Rules &rules : {Rules{}, Rules{{0, "*.png"}}, Rules{{0, "*.PNG"}}, Rules{{0, "*.[pP][nN][gG]"}}, Rules{{0, "*"}}, Rules{{1, "image/*"}}, Rules{{1, "image/png"}},
                               Rules{{1, "text/plain"}}, Rules{{1, "text/*"}}, Rules{{1, "application/zip"}}, Rules{{1, "*/*"}}, Rules{{0, "*.md"}, {1, "image/svg+xml"}}, Rules{{2, "*"}}})
        for (const char *name : {"a.png", "a.PNG", "a.svg", "a.md", "a.rs", "a.docx", "a.jar", "noext", "folder"}) {
            FileEntry e;
            e.name = name;
            e.path = QStringLiteral("/t/") + name;
            e.isDir = e.name == QLatin1String("folder");
            e.isRegular = !e.isDir;
            QJsonArray in;
            for (const auto &[kind, pattern] : rules)
                in << QJsonArray{int(kind), pattern};
            out << QJsonObject{{"rules", in}, {"name", name}, {"dir", e.isDir}, {"accepts", FileFilter{"F", rules}.accepts(e)}};
        }
    return out;
}

QJsonArray shortestKeys(const CommandRegistry &commands, const KeyMap &keys) {
    QJsonArray out;
    for (const CommandDef *def : commands.all())
        out << QJsonArray{def->name, keys.keysFor(def->name)};
    return out;
}

QJsonObject paletteJson(const Palette &p) {
    QJsonObject colors;
    const std::pair<const char *, QColor> all[] = {{"base", p.base},     {"mantle", p.mantle}, {"crust", p.crust},   {"surface", p.surface}, {"overlay", p.overlay},
                                                   {"text", p.text},     {"subtext", p.subtext}, {"muted", p.muted}, {"accent", p.accent},   {"red", p.red},
                                                   {"green", p.green},   {"yellow", p.yellow}, {"orange", p.orange}, {"magenta", p.magenta}, {"cyan", p.cyan}};
    for (const auto &[name, color] : all)
        colors.insert(QString::fromLatin1(name), color.name());
    QJsonArray roles;
    for (const Palette::TextRole &r : p.textRoles())
        roles << QJsonObject{{"name", r.name}, {"fg", r.fg.name()}, {"bg", r.bg.name()}, {"contrast", Palette::contrast(r.fg, r.bg)}};
    return {{"name", p.name}, {"dark", p.dark}, {"colors", colors}, {"roles", roles},
            {"search_tint", p.searchTint(p.base).name()}, {"badge_tint", p.badgeTint(p.base, p.accent).name()}};
}

QJsonObject palettes() {
    const char *gruvbox[] = {"282828", "3c3836", "504945", "665c54", "bdae93", "d5c4a1", "ebdbb2", "fbf1c7",
                             "fb4934", "fe8019", "fabd2f", "b8bb26", "8ec07c", "83a598", "d3869b", "d65d0e"};
    const char *lowContrast[] = {"fafafa", "f0f0f0", "e5e5e5", "d0d0d0", "c0c0c0", "b0b0b0", "a0a0a0", "909090",
                                 "ffb0b0", "ffd0b0", "fff0b0", "b0ffb0", "b0ffff", "b0b0ff", "ffb0ff", "d0b0a0"};
    QJsonArray schemes;
    for (const char *const *scheme : {gruvbox, lowContrast}) {
        QJsonObject in;
        for (int i = 0; i < 16; ++i)
            in.insert(QStringLiteral("base0") + QString::number(i, 16).toUpper(), QString::fromLatin1(scheme[i]));
        schemes << QJsonObject{{"scheme", in}, {"palette", paletteJson(Palette::fromBase16(in, "Test"))}};
    }
    return {{"mocha", paletteJson(Palette::mocha())}, {"latte", paletteJson(Palette::latte())}, {"base16", schemes}};
}

QJsonArray skippedFolders() {
    QJsonArray out;
    for (const char *path : {"/t/node_modules", "/t/.git", "/t/target", "/t/.cache", "/t/src", "/proc", "/sys", "/dev", "/run", "/nix/store", "/t/proc", "/t/__pycache__",
                             "/t/.direnv", "/t/build", "/t/.hg", "/t/.svn", "/t/.venv", "/t/venv", "/tmp", "/t/tmp", "/t/.Trash-1000", "/home/you/.local/share/Trash", "/t/Trash", "/t/.jj", "/t/.cargo", "/t/.rustup", "/t/.npm", "/t/.mypy_cache",
                             "/t/.ruff_cache", "/t/.pytest_cache", "/t/.zig-cache", "/t/zig-cache", "/t/dist", "/t/vendor", "/t/.tox", "/t/.gradle", "/t/.next"}) {
        const QString text = QString::fromUtf8(path);
        out << QJsonArray{text, FileWalker::skipDirectory(text.section(u'/', -1), text)};
    }
    return out;
}

} // namespace

int main(int argc, char *argv[]) {
    QApplication app(argc, argv);
    if (argc != 2) {
        std::fprintf(stderr, "usage: qtdump OUT_DIR\n");
        return 2;
    }
    const MainWindow window(QDir::rootPath(), false);
    const QList<std::pair<QString, QJsonValue>> topics = {
        {"commands", commandTable(window.commands())},
        {"bindings", bindingTable(window.defaultKeys())},
        {"split", splitAndQuote()},
        {"key_sequences", keySequences()},
        {"key_feeds", keyFeeds(window.defaultKeys())},
        {"options", options()},
        {"configs", configs(window.commands(), window.defaultKeys())},
        {"actions", actionLines()},
        {"menus", menuLines()},
        {"naming", naming()},
        {"matching", matching()},
        {"fuzzy", fuzzyScores()},
        {"desktop", desktop()},
        {"mime", mimeTypes()},
        {"clipboard", clipboard()},
        {"clipboard_parsing", clipboardParsing()},
        {"file_filters", fileFilters()},
        {"shortest_keys", shortestKeys(window.commands(), window.defaultKeys())},
        {"redaction", redaction()},
        {"palettes", palettes()},
        {"skipped_folders", skippedFolders()},
    };
    for (const auto &[name, value] : topics) {
        QFile file(QString::fromLocal8Bit(argv[1]) + u'/' + name + QStringLiteral(".json"));
        const QJsonDocument doc = value.isArray() ? QJsonDocument(value.toArray()) : QJsonDocument(value.toObject());
        if (!file.open(QIODevice::WriteOnly) || file.write(doc.toJson(QJsonDocument::Indented)) < 0) {
            std::fprintf(stderr, "qtdump: %s\n", qPrintable(file.errorString()));
            return 1;
        }
    }
    return 0;
}
