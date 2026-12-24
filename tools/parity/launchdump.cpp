// launchdump TOPIC [ARGS]: what the Qt build answers for file types, installed
// apps, launching, pasted files and failure output, as JSON on stdout. launchdump.sh pins
// the environment and writes the results to rust/golden.
#include "clipboard.h"
#include "desktopentry.h"
#include "launcher.h"
#include "overlays.h"

#include <QApplication>
#include <QDir>
#include <QEventLoop>
#include <QFile>
#include <QFileInfo>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QMimeData>
#include <QMimeDatabase>
#include <QStandardPaths>
#include <QTemporaryDir>
#include <QTextStream>
#include <QUrl>

#include <cstdio>
#include <sys/stat.h>
#include <unistd.h>

using namespace Qt::StringLiterals;

namespace {

QJsonArray strings(const QStringList &list) { return QJsonArray::fromStringList(list); }

QString base64(const QByteArray &bytes) { return QString::fromLatin1(bytes.toBase64()); }

void write(const QString &path, const QByteArray &content) {
    QDir().mkpath(QFileInfo(path).absolutePath());
    QFile f(path);
    if (!f.open(QIODevice::WriteOnly) || f.write(content) != content.size())
        qFatal("cannot write %s", qPrintable(path));
}

struct Sample {
    const char *name;
    QByteArray data;
    const char *kind = "file"; // or symlink, dangling, fifo, unreadable, folder
};

QByteArray tar() {
    QByteArray block(1024, '\0');
    block.replace(0, 5, "a.txt");
    block.replace(100, 7, "0000644");
    block.replace(257, 8, QByteArray("ustar\00000", 8));
    return block;
}

QList<Sample> samples() {
    const QByteArray png("\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\1\0\0\0\1\x8\6\0\0\0", 29);
    const QByteArray elf = QByteArray("\x7f" "ELF\2\1\1\0\0\0\0\0\0\0\0\0", 16);
    const QByteArray elfProgram = elf + QByteArray("\2\0\x3e\0\1\0\0\0", 8) + QByteArray(40, '\0');
    const QByteArray elfLibrary = elf + QByteArray("\3\0\x3e\0\1\0\0\0", 8) + QByteArray(40, '\0');
    const QByteArray zip = QByteArray("PK\3\4\x14\0\0\0\0\0", 10) + QByteArray(20, '\0') + "a.txt";
    const QByteArray epub = QByteArray("PK\3\4\x14\0\0\0\0\0", 10) + QByteArray(16, '\0') + QByteArray("\x8\0\0\0", 4) + "mimetypeapplication/epub+zip";
    const QByteArray gzip = QByteArray("\x1f\x8b\x8\0\0\0\0\0\0\3", 10) + "x";
    const QByteArray sqlite = QByteArray("SQLite format 3\0", 16) + QByteArray(84, '\0');
    const QByteArray svg = "<?xml version=\"1.0\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"1\" height=\"1\"/>\n";
    const QByteArray ts = (QByteArray("\x47\x40\0\x10", 4) + QByteArray(184, '\xff')).repeated(6);
    QByteArray lateControl(200, 'a');
    lateControl[150] = '\1';
    QByteArray earlyControl(200, 'a');
    earlyControl[127] = '\1';
    return {
        {"text", "hello there\nsecond line\n"},
        {"utf8", "caf\xc3\xa9 \xe2\x82\xac\n"},
        {"latin1", "caf\xe9\n"},
        {"utf16le", QByteArray("\xff\xfeh\0i\0\n\0", 8)},
        {"utf16be", QByteArray("\xfe\xff\0h\0i\0\n", 8)},
        {"utf16-no-bom", QByteArray("h\0i\0\n\0", 6)},
        {"formfeed", "a\fb\n"},
        {"escape", "a\x1b[31mb\n"},
        {"delete", "a\x7f" "b\n"},
        {"late-control", lateControl},
        {"early-control", earlyControl},
        {"binary", QByteArray("\0\1\2\3\4\5\6\7", 8)},
        {"script-sh", "#!/bin/sh\necho hi\n"},
        {"script-bash", "#!/usr/bin/env bash\necho hi\n"},
        {"script-python", "#!/usr/bin/env python3\nprint(1)\n"},
        {"script-perl", "#!/usr/bin/perl\n"},
        {"script-node", "#!/usr/bin/env node\n"},
        {"script-unknown", "#!/opt/thing\n"},
        {"png", png},
        {"jpeg", QByteArray("\xff\xd8\xff\xe0\0\x10JFIF\0", 11)},
        {"gif", "GIF89a\1"},
        {"webp", QByteArray("RIFF\x10\0\0\0WEBPVP8 ", 16)},
        {"pdf", "%PDF-1.7\n%\xe2\xe3\xcf\xd3\n"},
        {"postscript", "%!PS-Adobe-3.0\n"},
        {"elf", elfProgram},
        {"elf-library", elfLibrary},
        {"zip", zip},
        {"epub", epub},
        {"gzip", gzip},
        {"xz", QByteArray("\xfd" "7zXZ\0\0", 7)},
        {"zstd", QByteArray("\x28\xb5\x2f\xfd\0\0", 6)},
        {"bzip2", "BZh91AY&SY"},
        {"7z", QByteArray("7z\xbc\xaf\x27\x1c\0\4", 8)},
        {"tar", tar()},
        {"sqlite", sqlite},
        {"svg", svg},
        {"svg-bare", "<svg xmlns=\"http://www.w3.org/2000/svg\"/>\n"},
        {"svg-doctype", "<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"x\">\n<svg/>\n"},
        {"xml", "<?xml version=\"1.0\"?>\n<root/>\n"},
        {"xml-comment", "<!-- hi -->\n<root/>\n"},
        {"html", "<!DOCTYPE html>\n<html></html>\n"},
        {"desktop", "[Desktop Entry]\nName=x\n"},
        {"diff", "diff --git a/x b/x\n--- a/x\n+++ b/x\n"},
        {"mail", "From: a\nTo: b\n"},
        {"json", "{\"a\": 1}\n"},
        {"ogg", QByteArray("OggS\0\2", 6) + QByteArray(22, '\0') + "\1vorbis"},
        {"mp3-id3", QByteArray("ID3\4\0\0\0\0\0\0", 10)},
        {"wav", QByteArray("RIFF\x24\0\0\0WAVEfmt ", 16)},
        {"mp4", QByteArray("\0\0\0\x18" "ftypmp42\0\0\0\0", 16)},
        // Decided by magic rules on 16 and 32 bit words in the host's byte order.
        {"old-executable-0410-big", QByteArray("\1\x8\0\0\0\0", 6)},
        {"old-executable-0410-little", QByteArray("\x8\1\0\0\0\0", 6)},
        {"host16-0110-big", QByteArray("\1\x10\0\0\0\0", 6)},
        {"host16-0110-little", QByteArray("\x10\1\0\0\0\0", 6)},
        {"host16-0111-big", QByteArray("\1\x11\0\0\0\0", 6)},
        {"host16-0111-little", QByteArray("\x11\1\0\0\0\0", 6)},
        {"cpio-big", QByteArray("\x71\xc7\0\0", 4)},
        {"cpio-little", QByteArray("\xc7\x71\0\0", 4)},
        {"pcap-big", QByteArray("\xa1\xb2\xc3\xd4\0\2", 6)},
        {"pcap-little", QByteArray("\xd4\xc3\xb2\xa1\2\0", 6)},
        {"pcapng-big", QByteArray("\x0a\x0d\x0d\x0a\0\0\0\x1c\x1a\x2b\x3c\x4d", 12)},
        {"pcapng-little", QByteArray("\x0a\x0d\x0d\x0a\x1c\0\0\0\x4d\x3c\x2b\x1a", 12)},
        {"empty", ""},
        {"empty.txt", ""},
        {"empty.ts", ""},
        {"empty.unknownext", ""},
        {"png.txt", png},
        {"text.png", "not a picture\n"},
        {"pdf.zip", "%PDF-1.7\n"},
        {"png.unknownext", png},
        {"text.unknownext", "hello\n"},
        {"binary.unknownext", QByteArray("\0\1\2", 3)},
        {"UPPER.PNG", png},
        {"code.ts", "export const a = 1;\n"},
        {"video.ts", ts},
        {"translation.ts", "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!DOCTYPE TS>\n<TS version=\"2.1\"/>\n"},
        {"binary.ts", QByteArray("\0\1\2", 3)},
        {"matrix.m", "x = [1 2 3];\n"},
        {"octave.m", "% comment\nfunction y = f(x)\n"},
        {"object.m", "#import <Foundation/Foundation.h>\n@implementation A\n@end\n"},
        {"binary.m", QByteArray("\0\1\2", 3)},
        {"c.h", "#include <stdio.h>\n"},
        {"objc.h", "#import <Foundation/Foundation.h>\n"},
        {"cpp.h", "class A {};\n"},
        {"empty.h", ""},
        {"model.obj", "v 0 0 0\n"},
        {"elf.obj", elfProgram},
        {"doc.doc", "plain\n"},
        {"rich.doc", "{\\rtf1 hi}\n"},
        {"ole.doc", QByteArray("\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1", 8) + QByteArray(504, '\0')},
        {"a.ogg", QByteArray("OggS\0\2", 6) + QByteArray(22, '\0') + QByteArray("\x80theora", 7)},
        {"a.asc", "-----BEGIN PGP SIGNATURE-----\n"},
        {"a.key", "-----BEGIN PGP PRIVATE KEY BLOCK-----\n"},
        {"a.pot", "msgid \"\"\n"},
        {"a.sub", "{1}{2}hello\n"},
        {"a.pl", "#!/usr/bin/perl\n"},
        {"a.tar.gz", gzip},
        {".txt", "hello\n"},
        {"txt", "hello\n"},
        {"a.", "hello\n"},
        {"..x", "hello\n"},
        {"~", "hello\n"},
        {"a~", "hello\n"},
        {"core", elfProgram},
        {"README.unknownext", "hello\n"},
        {"makefile", "all:\n"},
        {"Makefile.am", "all:\n"},
        {"A.C", "int a;\n"},
        {"a.C", "int a;\n"},
        {"a.c", "int a;\n"},
        {"caf\xc3\xa9.TXT", "hello\n"},
        {"\xc3\x89T\xc3\x89.unknownext", "hello\n"},
        {"folder.txt", "", "folder"},
        {"link", png, "symlink"},
        {"link.txt", png, "symlink"},
        {"dangling", "", "dangling"},
        {"dangling.txt", "", "dangling"},
        {"dangling.ts", "", "dangling"},
        {"fifo", "", "fifo"},
        {"fifo.txt", "", "fifo"},
        {"unreadable", png, "unreadable"},
        {"unreadable.txt", png, "unreadable"},
        {"unreadable.ts", png, "unreadable"},
    };
}

void place(const QString &path, const QString &target, const Sample &sample) {
    const QByteArray native = QFile::encodeName(path);
    if (qstrcmp(sample.kind, "folder") == 0) {
        QDir().mkpath(path);
    } else if (qstrcmp(sample.kind, "fifo") == 0) {
        ::mkfifo(native.constData(), 0600);
    } else if (qstrcmp(sample.kind, "dangling") == 0) {
        QFile::link(target, path);
    } else if (qstrcmp(sample.kind, "symlink") == 0) {
        write(target, sample.data);
        QFile::link(target, path);
    } else {
        write(path, sample.data);
        if (qstrcmp(sample.kind, "unreadable") == 0)
            ::chmod(native.constData(), 0);
    }
}

QJsonObject typeJson(const QMimeType &type) {
    return {{"mime", type.name()}, {"comment", type.comment()}, {"parents", strings(type.allAncestors())}, {"aliases", strings(type.aliases())}};
}

QJsonArray contents() {
    if (::geteuid() == 0)
        qFatal("run this as an ordinary user, or the unreadable files are readable");
    QTemporaryDir root;
    QMimeDatabase db;
    QJsonArray out;
    int i = 0;
    for (const Sample &sample : samples()) {
        const QString folder = root.path() + u"/%1"_s.arg(i++);
        QDir().mkpath(folder);
        const QString path = folder + u'/' + QString::fromUtf8(sample.name);
        place(path, folder + u"/target"_s, sample);
        QJsonObject row = typeJson(db.mimeTypeForFile(path));
        row.insert("name", QString::fromUtf8(sample.name));
        row.insert("kind", sample.kind);
        row.insert("data", base64(sample.data));
        out << row;
    }
    return out;
}

QJsonObject layers(const QString &mimeFolder) {
    QJsonObject files;
    for (const char *name : {"mime.cache", "types", "globs2", "text/plain.xml", "text/x-layered.xml", "text/x-layered-child.xml", "text/x-chdr.xml", "image/png.xml"}) {
        QFile f(mimeFolder + u'/' + QLatin1String(name));
        if (!f.open(QIODevice::ReadOnly))
            qFatal("%s is missing", name);
        files.insert(QLatin1String(name), base64(f.readAll()));
    }
    QMimeDatabase db;
    QJsonArray types;
    for (const char *name : {"text/plain", "text/x-layered", "text/x-layered-child", "text/x-layered-alias", "text/x-chdr", "image/png", "text/x-csrc", "no/such-type"}) {
        const QMimeType type = db.mimeTypeForName(QLatin1String(name));
        QJsonObject row = typeJson(type);
        row.insert("asked", name);
        row.insert("valid", type.isValid());
        types << row;
    }
    return {{"files", files}, {"rows", contents()}, {"types", types}};
}

QJsonArray urls() {
    QStringList paths{u"/"_s, u"/t/plain"_s, u"/t/a b/c d"_s, u"/t/%20"_s, u"/t/100%"_s, u"/t/%zz%41"_s, u"/t/a?b#c"_s, u"/t/caf\u00e9 \u4e2d \U0001F600"_s,
                      u"/t/nbsp\u00a0x"_s, u"/t/zero\u200bwidth"_s, u"/t/line\u2028sep"_s, u"/t/c1\u0085x"_s, u"/t/bidi\u202ex"_s, u"/t/bom\ufeffx"_s, u"/t/private\ue000x"_s,
                      u"/t/combining e\u0301"_s, u"/t/soft\u00adhyphen"_s, u"/t/replacement\ufffdx"_s, u"/t/nonchar\ufffex"_s, u"/t/ideographic\u3000space"_s};
    for (char16_t c = 1; c < 128; ++c)
        paths << u"/t/x"_s + QChar(c) + u"y"_s;
    QJsonArray out;
    for (const QString &path : paths) {
        const QUrl url = QUrl::fromLocalFile(path);
        out << QJsonObject{{"path", path}, {"shown", url.toString()}, {"encoded", QString::fromLatin1(url.toEncoded())}};
    }
    return out;
}

QJsonArray failureOutput() {
    QJsonArray out;
    const QString x399(399, u'x'), smile = u"\U0001F600"_s;
    for (const QString &text : {
             QString(), u"\n\n  \n"_s, u"one"_s, u"1\n2\n3\n4\n5\n6\n7\n8\n"_s, u"a\r\nb\rc\n"_s, u"10%\r20%\r100%\n"_s, u"\x1b[31mred\x1b[0m\n"_s,
             u"\x1b[1;38;5;12mx\x1b[?25l\x1b[2Ky\n"_s, u"\x1b]0;title\x07text\n"_s, u"\x1b]8;;http://x\x1b\\link\x1b]8;;\x1b\\\n"_s, u"odd \x1b]name\nnext\n"_s,
             u"\x1b[12"_s, u"\x1b[\u00e9m\n"_s, u"\x1b[1 qz\n"_s, u"\x1b(Bplain\x1b=\n"_s, u"\x1b"_s, u"a\x1b\n"_s, u"\x1b\x1b[0mx\n"_s, u"\x1b[[Az\n"_s, u"\x1b[0;1!pz\n"_s,
             u"tab\there\n"_s, u"bell\x07" "back\x08" "del\x7f.\n"_s, u"\u0085c1\u009b31m\n"_s, u"\u00a0nbsp\u00a0\n"_s, u"a\vb\fc\n"_s, u"nul"_s + QChar(0) + u"nul\n"_s,
             QString(400, u'x'), QString(401, u'x'), QString(500, u'x') + u" permission denied"_s, x399 + smile, smile + x399, u"a"_s + smile + x399, QString(u"\u00e9"_s).repeated(450),
             u"   "_s + QString(400, u'x') + u"   "_s, QString(200, u'x') + QString(300, u' ') + u"end"_s}) {
        FailureCard card(nullptr);
        card.setContent(u"t"_s, {}, text);
        out << QJsonObject{{"output", text}, {"lines", strings(card.lines())}};
    }
    return out;
}

QByteArray app(const char *name, const char *mimes, const char *extra = "") {
    return QByteArray("[Desktop Entry]\nType=Application\nName=") + name + "\nExec=" + name + " %f\nMimeType=" + mimes + "\n" + extra;
}

// Each folder adds at most one unlisted app per type, because Qt lists a folder in no fixed order.
QJsonObject associations(const QString &mimeData) {
    const QList<std::pair<QString, QByteArray>> files = {
        {u"config1/mimeapps.list"_s,
         "[Default Applications]\ntext/plain=missing.desktop;editor.desktop;viewer.desktop;\nimage/png=viewer.desktop\nx/spaces = editor.desktop; viewer.desktop;\nx/hidden=hidden.desktop;\n"
         "[Added Associations]\ntext/x-chdr=ide.desktop;hidden.desktop;\nx/readd=viewer.desktop;\nx/twice=editor.desktop;\n[Added Associations]\nx/twice=viewer.desktop;\nx/twice2=viewer.desktop;\n"
         "[Removed Associations]\nx/both=sys.desktop;\nx/readd=sys.desktop;\nimage/png=sys.desktop;\n"},
        {u"config1/niri-mimeapps.list"_s, "# desktop\n[Default Applications]\nimage/png=niri-viewer.desktop;\n[Removed Associations]\nx/desktop-removed=editor.desktop;\n"},
        {u"config1/gnome-mimeapps.list"_s, "[Default Applications]\nimage/png=ide.desktop;\n"},
        {u"config2/mimeapps.list"_s,
         "[Default Applications]\ntext/plain=ide.desktop;\nx/low=editor.desktop;\n[Added Associations]\nx/desktop-removed=editor.desktop;viewer.desktop;\nx/readd=sys.desktop;ide.desktop;\n"},
        {u"data1/applications/mimeapps.list"_s, "[Default Applications]\nx/data=viewer.desktop;\n[Added Associations]\nx/both=sys.desktop;ide.desktop;\n"},
        {u"data1/applications/defaults.list"_s, "[Default Applications]\nx/legacy=viewer.desktop;\n"},
        {u"data1/applications/editor.desktop"_s, app("editor", "text/plain;x/twice")},
        {u"data1/applications/viewer.desktop"_s, app("viewer", "image/png;x/parent", "NoDisplay=true\n")},
        {u"data1/applications/niri-viewer.desktop"_s, app("Niri viewer", "x/niri")},
        {u"data1/applications/hidden.desktop"_s, app("hidden", "x/hidden", "Hidden=true\n")},
        {u"data1/applications/link.desktop"_s, "[Desktop Entry]\nType=Link\nName=link\nExec=link\nMimeType=x/link\n"},
        {u"data1/applications/noexec.desktop"_s, "[Desktop Entry]\nType=Application\nName=noexec\nMimeType=x/noexec\n"},
        {u"data1/applications/notype.desktop"_s, "[Desktop Entry]\nName=notype\nExec=notype\nMimeType=x/notype\n"},
        {u"data1/applications/sub/dir/nested.desktop"_s, app("nested", "x/nested")},
        {u"data1/applications/.secret.desktop"_s, app("secret", "x/secret")},
        {u"data1/applications/.dir/inside.desktop"_s, app("inside", "x/inside")},
        {u"data1/applications/LOUD.DESKTOP"_s, app("Loud", "x/loud")},
        {u"data1/applications/readme.txt"_s, app("readme", "x/readme")},
        {u"data1/applications/tryexec.desktop"_s, app("tryexec", "x/tryexec", "TryExec=/no/such/program\n")},
        {u"data1/applications/term.desktop"_s, app("term", "x/term", "Terminal=true\nIcon=term-icon\n")},
        {u"data1/applications/words.desktop"_s,
         "\xef\xbb\xbf# first\r\nName=outside\r\n[Desktop Entry]\r\nType = Application\r\nName = \xc3\x89 words \r\nName=second\r\nName[de]=Worte\r\nExec = words \"a b\" %F\r\nMimeType=;x/words;;x/words2\r\nTerminal=TRUE\r\nHidden=True\r\n[Desktop Action new]\r\nName=New\r\nExec=words --new\r\n"},
        {u"data2/applications/hidden.desktop"_s, app("resurrected", "x/hidden")},
        {u"data2/applications/link.desktop"_s, app("resurrected-link", "x/link")},
        {u"data2/applications/editor.desktop"_s, app("other-editor", "text/plain;x/other")},
        {u"data2/applications/sys.desktop"_s, app("sys", "text/plain;image/png;x/both;x/readd;application/octet-stream;text/x-csrc;text/x-markdown")},
        {u"data2/applications/ide.desktop"_s, app("Ide", "text/x-chdr")},
    };
    QTemporaryDir root;
    QJsonObject fixtures;
    for (const auto &[name, content] : files) {
        write(root.path() + u'/' + name, content);
        fixtures.insert(name, base64(content));
    }
    const auto at = [&](const char *name) { return root.path() + u'/' + QLatin1String(name); };
    qputenv("XDG_DATA_HOME", at("data1").toUtf8());
    qputenv("XDG_DATA_DIRS", (at("data2") + u':' + at("data1") + u':' + mimeData).toUtf8());
    qputenv("XDG_CONFIG_HOME", at("config1").toUtf8());
    qputenv("XDG_CONFIG_DIRS", at("config2").toUtf8());
    QJsonArray cases;
    for (const char *desktops : {"", "niri", "GNOME", "niri:GNOME"}) {
        qputenv("XDG_CURRENT_DESKTOP", desktops);
        DesktopApps::instance().reload();
        QJsonArray queries;
        for (const QStringList &mimes : QList<QStringList>{
                 {}, {"text/plain"}, {"text/x-chdr"}, {"text/x-csrc"}, {"text/markdown"}, {"text/x-markdown"}, {"image/png"}, {"image/svg+xml"}, {"application/json"}, {"inode/directory"},
                 {"x/spaces"}, {"x/hidden"}, {"x/readd"}, {"x/twice"}, {"x/twice2"}, {"x/both"}, {"x/desktop-removed"}, {"x/low"}, {"x/data"}, {"x/legacy"}, {"x/link"}, {"x/noexec"},
                 {"x/notype"}, {"x/nested"}, {"x/secret"}, {"x/inside"}, {"x/loud"}, {"x/readme"}, {"x/tryexec"}, {"x/term"}, {"x/words"}, {"x/words2"}, {"x/other"}, {"x/parent"},
                 {"text/plain", "image/png"}, {"image/png", "text/plain"}, {"text/plain", "text/x-chdr"}, {"text/x-chdr", "text/plain"}, {"text/plain", "x/none"}}) {
            QStringList ids;
            for (const DesktopApp &a : DesktopApps::instance().appsFor(mimes))
                ids << a.id;
            queries << QJsonObject{{"mimes", strings(mimes)}, {"ids", strings(ids)}};
        }
        cases << QJsonObject{{"desktops", desktops}, {"queries", queries}};
    }
    QJsonArray all;
    for (const DesktopApp &a : DesktopApps::instance().all())
        all << QJsonObject{{"id", a.id}, {"name", a.name}, {"exec", a.exec}, {"icon", a.icon}, {"terminal", a.terminal}, {"mimes", strings(a.mimeTypes)},
                           {"file", QDir(root.path()).relativeFilePath(a.file)}};
    return {{"files", fixtures}, {"cases", cases}, {"all", all}};
}

// Pastes beyond those in clipboard_parsing.json: which branch answers, and what counts as a path in plain text.
QJsonArray pastes() {
    using Formats = QList<std::pair<QString, QByteArray>>;
    const QString gnome = "x-special/gnome-copied-files", uris = "text/uri-list", kde = "application/x-kde-cutselection", plain = "text/plain";
    QJsonArray out;
    for (const Formats &formats : {
             Formats{{gnome, "cut"}, {plain, "/"}}, Formats{{gnome, "cut\nhttps://x.example/a"}, {plain, "/"}}, Formats{{gnome, "cut"}, {uris, "file:///t/a\r\n"}},
             Formats{{gnome, "cut"}, {uris, "https://x.example/a\r\n"}, {plain, "/"}}, Formats{{uris, "https://x.example/a\r\n"}, {kde, "1"}, {plain, "/"}},
             Formats{{kde, "1"}, {plain, "/"}}, Formats{{gnome, "copy\nfile:///t/a"}, {uris, "file:///t/b\r\n"}, {kde, "1"}}, Formats{{uris, "/\r\n"}},
             Formats{{uris, "/\r\n"}, {kde, "1"}}, Formats{{uris, "/\r\n/\r\n"}}, Formats{{uris, "/\r\nhttps://x.example/a\r\n"}}, Formats{{uris, "/\r\n"}, {plain, "hello"}},
             Formats{{plain, "file:/"}}, Formats{{plain, "FILE:///"}}, Formats{{plain, "File:///"}}, Formats{{plain, "file:///"}}, Formats{{plain, "file:///?x"}},
             Formats{{plain, "file:///#x"}}, Formats{{plain, "file:///usr/../"}}, Formats{{plain, "\t/\r\n/ "}}, Formats{{plain, " \n/"}}, Formats{{plain, "/\nfile:/"}},
             Formats{{plain, "\xc2\xa0/\xc2\xa0"}}, Formats{{plain, "//"}}, Formats{{plain, "~"}}, Formats{{plain, "."}}, Formats{{plain, ""}}, Formats{{plain, "\n\n"}},
             Formats{{plain, "'/'"}}, Formats{{plain, "https://x.example/"}}}) {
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

QJsonArray downloads() {
    qputenv("HOME", "/home/you");
    QTemporaryDir config;
    qputenv("XDG_CONFIG_HOME", config.path().toUtf8());
    QJsonArray out;
    for (const QByteArray line : {"", "\"\"", "\"", "\"x", "x\"", "\"$HOME\"", "$HOME", "\"$HOME/\"", "\"$HOME/a b\"", "\"$HOMES/x\"", "\"$HOMEx\"", "x", "\"x/y\"", "\"./x/\"", "\"/\"", "\"//\"",
                                  "\"/a/\"", "\"/a//\"", "/plain", "'/single'", "\"${HOME}/x\"", "\"~/x\"", "\"/a\" # note", " \"/a\"", "\"/a\\\"b\""}) {
        const QByteArray content = "XDG_DOWNLOAD_DIR=" + line + "\n";
        write(config.path() + u"/user-dirs.dirs"_s, content);
        out << QJsonObject{{"content", QString::fromUtf8(content)}, {"folder", QStandardPaths::writableLocation(QStandardPaths::DownloadLocation)}};
    }
    for (const QByteArray content : {"", "XDG_DESKTOP_DIR=\"/d\"\n", "#XDG_DOWNLOAD_DIR=\"/a\"\n", " XDG_DOWNLOAD_DIR=\"/a\"\n", "XDG_DOWNLOAD_DIR =\"/a\"\n", "XDG_DOWNLOAD_DIR=\"/a\"\r\n",
                                     "XDG_DOWNLOAD_DIR=\"/a\"", "XDG_DOWNLOAD_DIR=\"/a\"\nXDG_DOWNLOAD_DIR=\"/b\"\n", "XDG_DOWNLOAD_DIR=\"/a\"\nXDG_DOWNLOAD_DIR=\n"}) {
        write(config.path() + u"/user-dirs.dirs"_s, content);
        out << QJsonObject{{"content", QString::fromUtf8(content)}, {"folder", QStandardPaths::writableLocation(QStandardPaths::DownloadLocation)}};
    }
    return out;
}

// Programs that don't start. "%1" stands for a folder with these entries; it is never in a message.
QJsonArray startFailures() {
    QTemporaryDir root;
    write(root.path() + u"/file"_s, "x");
    write(root.path() + u"/program"_s, "x");
    QFile::setPermissions(root.path() + u"/program"_s, QFile::ReadOwner | QFile::ExeOwner);
    QDir(root.path()).mkdir(u"folder"_s);
    QDir(root.path()).mkdir(u"closed"_s);
    ::chmod(QFile::encodeName(root.path() + u"/closed"_s).constData(), 0600);
    QJsonArray out;
    for (const auto &[program, folder] : QList<std::pair<QString, QString>>{
             {"scout-no-such-program", "%1"}, {"scout-no-such-program", "%1/missing"}, {"%1/missing", "%1"}, {"%1/missing", "%1/missing"}, {"%1/file", "%1"}, {"%1/folder", "%1"},
             {"%1/program", "%1/missing"}, {"%1/program", "%1/file"}, {"%1/program", "%1/program"}, {"%1/program", "%1/closed"}, {"%1/program/x", "%1"}}) {
        QEventLoop loop;
        launcher::RunResult result;
        bool done = false;
        const auto real = [&](const QString &path) { return path.contains(u'%') ? path.arg(root.path()) : path; };
        launcher::run(real(program), {}, real(folder), [&](const launcher::RunResult &r) {
            result = r;
            done = true;
            loop.quit();
        });
        if (!done)
            loop.exec();
        out << QJsonObject{{"program", program}, {"folder", folder}, {"started", result.started}, {"error", QString::fromUtf8(result.err)}};
    }
    ::chmod(QFile::encodeName(root.path() + u"/closed"_s).constData(), 0700);
    return out;
}

// Paths on stdin, "type<TAB>path" on stdout: for comparing real folders, which stay out of rust/golden.
void typesOfPaths() {
    QMimeDatabase db;
    QTextStream in(stdin), out(stdout);
    for (QString line = in.readLine(); !line.isNull(); line = in.readLine())
        out << db.mimeTypeForFile(line).name() << '\t' << line << '\n';
}

} // namespace

int main(int argc, char **argv) {
    QApplication application(argc, argv);
    const QStringList args = application.arguments();
    const QString topic = args.value(1);
    QJsonDocument doc;
    if (topic == "mime_content"_L1)
        doc.setArray(contents());
    else if (topic == "mime_layers"_L1)
        doc.setObject(layers(args.value(2)));
    else if (topic == "launch_urls"_L1)
        doc.setArray(urls());
    else if (topic == "failure_output"_L1)
        doc.setArray(failureOutput());
    else if (topic == "pastes"_L1)
        doc.setArray(pastes());
    else if (topic == "downloads"_L1)
        doc.setArray(downloads());
    else if (topic == "start_failures"_L1)
        doc.setArray(startFailures());
    else if (topic == "associations"_L1)
        doc.setObject(associations(args.value(2)));
    else if (topic == "paths"_L1)
        return typesOfPaths(), 0;
    else
        return std::fprintf(stderr, "launchdump: no topic \"%s\"\n", qPrintable(topic)), 2;
    const QByteArray json = doc.toJson();
    return std::fwrite(json.constData(), 1, size_t(json.size()), stdout) == size_t(json.size()) ? 0 : 1;
}
