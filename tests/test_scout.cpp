#include "actions.h"
#include "clipboard.h"
#include "commands.h"
#include "config.h"
#include "desktopentry.h"
#include "dirmodel.h"
#include "fileops.h"
#include "fuzzy.h"
#include "keymap.h"
#include "launcher.h"
#include "logging.h"
#include "mainwindow.h"
#include "preview.h"
#include "report.h"
#include "service.h"
#include "startup.h"
#include "state.h"
#include "theme.h"

#include <QApplication>
#include <QClipboard>
#include <QDBusVariant>
#include <QDBusArgument>
#include <QDateTime>
#include <QDir>
#include <QDirIterator>
#include <QElapsedTimer>
#include <QFile>
#include <QFontDatabase>
#include <QImageReader>
#include <QJsonDocument>
#include <QJsonObject>
#include <QMenu>
#include <QMimeData>
#include <QPainter>
#include <QPdfWriter>
#include <QProcess>
#include <QRegularExpression>
#include <QScopeGuard>
#include <QSignalSpy>
#include <QStandardPaths>
#include <QTemporaryDir>
#include <QTest>
#include <QThreadPool>
#include <QTimer>
#include <QUrl>
#include <QtEndian>

#include <KSyntaxHighlighting/Repository>
#include <KSyntaxHighlighting/Theme>

#include <array>
#include <atomic>
#include <cerrno>
#include <cstring>
#include <fcntl.h>
#include <grp.h>
#include <mutex>
#include <optional>
#include <csignal>
#include <dirent.h>
#include <dlfcn.h>
#include <linux/landlock.h>
#include <random>
#include <sched.h>
#include <sys/mount.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/syscall.h>
#include <sys/xattr.h>
#include <thread>
#include <unistd.h>

namespace {

// Holds worker threads inside a system call, so tests can act in the middle of a task.
struct Gate {
    std::atomic_bool closed = false;
    std::atomic_int waiting = 0;
    void pass() {
        ++waiting;
        while (closed)
            usleep(1000);
        --waiting;
    }
};
Gate copyGate, unlinkGate;
// Holds lstat() of paths in a folder named "stalled" on other threads, as a dead network mount would.
Gate lookupGate;
// Holds reading folders named "unlisted" on other threads, as a slow disk would.
Gate listingGate;
std::function<int()> syncHook; // returns an errno
std::atomic_int fileSyncs = 0; // fsync() and fdatasync() calls
std::function<int(const char *name)> setxattrHook; // the errno for an attribute a copy can't get, or 0
std::function<int(gid_t group)> chownHook; // the errno for a group a copy can't get, or 0
// The errno for a mode a copy can't get, 0 to let it through, or -1 to change
// nothing and report success, as vfat does with a mode it can't show.
std::function<int(mode_t mode)> chmodHook;
// Files named "capable" list file capabilities, which only root can give.
std::atomic_bool fakeCapabilities = false;
std::atomic_bool breakReaddir = false; // reading any folder named "broken" fails after one entry
std::function<void(const char *to)> renameHook; // runs just before each renameat2(), as another program could
// A nonzero errno makes that renameat2() fail. Set only while no task runs.
std::function<int(const QString &from, const QString &to)> renameFault;
// While set, every second flistxattr() that fills a list gives the names in reverse order.
std::atomic_bool reverseAttributeLists = false;
std::atomic_int attributeLists = 0;
std::atomic_bool hideBirthTimes = false; // statx() answers as on a file system without birth times

// Image previews of files named slow-*: each takes `delay` ms longer to load, as a large photo does, and waits while
// its name is held.
struct LoadGate {
    std::atomic_int delay = 0;
    std::atomic_int begun = 0;
    std::mutex mutex;
    QSet<QString> held;

    void hold(const QStringList &names) {
        const std::lock_guard lock(mutex);
        for (const QString &name : names)
            held.insert(name);
    }
    void release(const QString &name) {
        const std::lock_guard lock(mutex);
        held.remove(name);
    }
    void releaseAll() {
        const std::lock_guard lock(mutex);
        held.clear();
    }
    bool isHeld(const QString &name) {
        const std::lock_guard lock(mutex);
        return held.contains(name);
    }
    static void pass(const QString &path);
};
LoadGate loadGate;

void LoadGate::pass(const QString &path) {
    const QString name = QFileInfo(path).fileName();
    if (!name.startsWith(QLatin1String("slow-")))
        return;
    ++loadGate.begun;
    if (const int ms = loadGate.delay)
        usleep(useconds_t(ms) * 1000);
    while (loadGate.isHeld(name))
        usleep(1000);
}

} // namespace

// These replace the libc functions for the whole test binary.
extern "C" ssize_t copy_file_range(int in, off64_t *inOffset, int out, off64_t *outOffset, size_t size, unsigned flags) {
    copyGate.pass();
    return syscall(SYS_copy_file_range, in, inOffset, out, outOffset, size, flags);
}

extern "C" int lstat(const char *path, struct stat *st) noexcept {
    static const auto real = reinterpret_cast<int (*)(const char *, struct stat *)>(dlsym(RTLD_NEXT, "lstat"));
    if (lookupGate.closed && strstr(path, "/stalled/") && gettid() != getpid())
        lookupGate.pass();
    return real(path, st);
}

extern "C" int unlinkat(int dir, const char *path, int flags) noexcept {
    unlinkGate.pass();
    return int(syscall(SYS_unlinkat, dir, path, flags));
}

extern "C" int renameat2(int fromDir, const char *from, int toDir, const char *to, unsigned int flags) noexcept {
    if (renameHook)
        renameHook(to);
    if (renameFault) {
        if (const int err = renameFault(QFile::decodeName(from), QFile::decodeName(to))) {
            errno = err;
            return -1;
        }
    }
    return int(syscall(SYS_renameat2, fromDir, from, toDir, to, flags));
}

// These never sync: on a busy machine that takes minutes, and no test cuts the power.
extern "C" int syncfs(int) noexcept {
    errno = syncHook ? syncHook() : 0;
    return errno == 0 ? 0 : -1;
}

extern "C" int fsync(int) noexcept {
    ++fileSyncs;
    return 0;
}

extern "C" int fdatasync(int) noexcept {
    ++fileSyncs;
    return 0;
}

extern "C" int fsetxattr(int fd, const char *name, const void *value, size_t size, int flags) noexcept {
    errno = setxattrHook ? setxattrHook(name) : 0;
    if (errno != 0)
        return -1;
    return int(syscall(SYS_fsetxattr, fd, name, value, size, flags));
}

extern "C" int fchown(int fd, uid_t owner, gid_t group) noexcept {
    errno = chownHook ? chownHook(group) : 0;
    if (errno != 0)
        return -1;
    return int(syscall(SYS_fchown, fd, owner, group));
}

extern "C" int fchmod(int fd, mode_t mode) noexcept {
    const int verdict = chmodHook ? chmodHook(mode) : 0;
    if (verdict == -1)
        return 0;
    errno = verdict;
    if (errno != 0)
        return -1;
    return int(syscall(SYS_fchmod, fd, mode));
}

extern "C" ssize_t flistxattr(int fd, char *list, size_t size) noexcept {
    ssize_t n = syscall(SYS_flistxattr, fd, list, size);
    const int err = errno;
    char path[4096];
    ssize_t length = 0;
    // Also where the file system has no attributes, as in the Nix build sandbox.
    if ((n >= 0 || err == EOPNOTSUPP) && fakeCapabilities &&
        (length = readlink(qPrintable(QStringLiteral("/proc/self/fd/%1").arg(fd)), path, sizeof path)) > 0 &&
        QByteArray(path, length).endsWith("/capable")) {
        static constexpr char capability[] = "security.capability";
        n = std::max<ssize_t>(n, 0);
        if (size != 0 && size_t(n) + sizeof capability > size) {
            errno = ERANGE;
            return -1;
        }
        if (size != 0)
            memcpy(list + n, capability, sizeof capability);
        n += ssize_t(sizeof capability);
    }
    if (n > 1 && list && reverseAttributeLists && ++attributeLists % 2 == 0) {
        QList<QByteArray> names = QByteArray(list, n - 1).split('\0');
        std::reverse(names.begin(), names.end());
        memcpy(list, (names.join('\0') + '\0').constData(), size_t(n));
    }
    if (n < 0)
        errno = err;
    return n;
}

extern "C" int statx(int dir, const char *path, int flags, unsigned int mask, struct statx *buffer) noexcept {
    const int result = int(syscall(SYS_statx, dir, path, flags, mask, buffer));
    if (result == 0 && hideBirthTimes) {
        buffer->stx_mask &= ~unsigned(STATX_BTIME);
        buffer->stx_btime = {};
    }
    return result;
}

extern "C" dirent *readdir(DIR *dir) {
    static const auto real = reinterpret_cast<dirent *(*)(DIR *)>(dlsym(RTLD_NEXT, "readdir"));
    if (breakReaddir || listingGate.closed) {
        char path[4096];
        const ssize_t n = readlink(qPrintable(QStringLiteral("/proc/self/fd/%1").arg(dirfd(dir))), path, sizeof path);
        const QByteArray folder(path, std::max<ssize_t>(n, 0));
        if (breakReaddir && folder.endsWith("/broken") && telldir(dir) != 0) {
            errno = EIO;
            return nullptr;
        }
        if (folder.endsWith("/unlisted") && gettid() != getpid())
            listingGate.pass();
    }
    return real(dir);
}

namespace {

void writeFile(const QString &path, const QByteArray &content = "hello\n") {
    QDir().mkpath(QFileInfo(path).absolutePath());
    QFile f(path);
    QVERIFY(f.open(QIODevice::WriteOnly));
    f.write(content);
}

mode_t modeOf(const QString &path) {
    struct stat st {};
    return lstat(QFile::encodeName(path).constData(), &st) == 0 ? st.st_mode & 07777 : mode_t(-1);
}

gid_t groupOf(const QString &path) {
    struct stat st {};
    return lstat(QFile::encodeName(path).constData(), &st) == 0 ? st.st_gid : gid_t(-1);
}

QString groupName(gid_t gid) {
    const group *g = getgrgid(gid);
    return g ? QString::fromLocal8Bit(g->gr_name) : QString::number(gid);
}

// A group this user belongs to besides their own, which files can be given.
std::optional<gid_t> secondGroup() {
    gid_t groups[256];
    const int count = getgroups(256, groups);
    const auto end = groups + std::max(count, 0);
    const auto found = std::find_if(groups, end, [](gid_t g) { return g != getegid(); });
    return found == end ? std::nullopt : std::optional<gid_t>(*found);
}

bool setGroup(const QString &path, gid_t gid) { return lchown(QFile::encodeName(path).constData(), uid_t(-1), gid) == 0; }

// 0, or the errno.
int setAttribute(const QString &path, const char *name, const QByteArray &value) {
    return setxattr(QFile::encodeName(path).constData(), name, value.constData(), size_t(value.size()), 0) == 0 ? 0 : errno;
}

std::optional<QByteArray> attribute(const QString &path, const char *name) {
    QByteArray value(1 << 16, Qt::Uninitialized);
    const ssize_t n = lgetxattr(QFile::encodeName(path).constData(), name, value.data(), size_t(value.size()));
    if (n < 0)
        return std::nullopt;
    value.truncate(int(n));
    return value;
}

constexpr const char *kAccessList = "system.posix_acl_access";
constexpr const char *kDefaultList = "system.posix_acl_default";

// An access control list as the kernel stores it, from what each entry is for,
// its rights, and whose they are.
QByteArray listOf(std::initializer_list<std::tuple<quint16, quint16, quint32>> entries) {
    QByteArray bytes;
    auto put = [&bytes](auto value) {
        value = qToLittleEndian(value);
        bytes.append(reinterpret_cast<const char *>(&value), sizeof value);
    };
    put(quint32(2));
    for (const auto &[tag, rights, id] : entries) {
        put(tag);
        put(rights);
        put(id);
    }
    return bytes;
}

constexpr quint32 kNoId = 0xffffffff;

// The rights of the owner, of one more user, of the group, the most any of
// these may have, and of everybody else.
QByteArray accessList(uint user, std::array<quint16, 5> rights) {
    return listOf({{0x01, rights[0], kNoId}, {0x02, rights[1], user}, {0x04, rights[2], kNoId}, {0x10, rights[3], kNoId}, {0x20, rights[4], kNoId}});
}

// Without named users or groups, a list has no mask: the rights of the owner,
// the group and everybody else. `setfacl -d -m g::rwx,o::-` gives a folder one.
QByteArray listWithoutMask(std::array<quint16, 3> rights) {
    return listOf({{0x01, rights[0], kNoId}, {0x04, rights[1], kNoId}, {0x20, rights[2], kNoId}});
}

// From here on this process may only create, change or remove files below
// `root` (and write to /dev/null), and may not exec anything. False when the
// kernel has no Landlock.
QString readAll(const QString &path) {
    QFile f(path);
    return f.open(QIODevice::ReadOnly) ? QString::fromUtf8(f.readAll()) : QString();
}

// `scout_tests --crash-child <log>`: crashes with the handler installed.
[[noreturn]] void crashChild(const char *logPath) {
    const rlimit noCore{0, 0};
    setrlimit(RLIMIT_CORE, &noCore);
    prctl(PR_SET_DUMPABLE, 0, 0, 0, 0);
    logging::open(QString::fromLocal8Bit(logPath));
    logging::installCrashHandler();
    logging::info(QStringLiteral("about to crash"));
    raise(SIGSEGV);
    _exit(3);
}

// `scout_tests --mount-child <root>`: deletes and moves folders that other file
// systems are mounted in, inside a mount namespace of its own. Prints what is
// left. Exits with 77 where such a namespace isn't allowed.
int mountChild(const QString &root) {
    auto write = [](const char *path, const QByteArray &text) {
        QFile f(QString::fromLatin1(path));
        return f.open(QIODevice::WriteOnly) && f.write(text) == text.size();
    };
    const QByteArray uid = QByteArray::number(getuid()), gid = QByteArray::number(getgid());
    if (unshare(CLONE_NEWUSER | CLONE_NEWNS) != 0 || !write("/proc/self/setgroups", "deny") ||
        !write("/proc/self/uid_map", "0 " + uid + " 1") || !write("/proc/self/gid_map", "0 " + gid + " 1"))
        return 77;
    auto encoded = [&](const QString &name) { return QFile::encodeName(root + name); };
    for (const char *dir : {"/doomed/sub/disk", "/doomed/sub/bound", "/kept", "/away/disk", "/other"})
        QDir().mkpath(root + QLatin1String(dir));
    writeFile(root + QStringLiteral("/kept/bound.txt"));
    if (mount("none", "/", nullptr, MS_REC | MS_PRIVATE, nullptr) != 0 ||
        mount("tmpfs", encoded(QStringLiteral("/doomed/sub/disk")).constData(), "tmpfs", 0, nullptr) != 0 ||
        mount("tmpfs", encoded(QStringLiteral("/away/disk")).constData(), "tmpfs", 0, nullptr) != 0 ||
        mount("tmpfs", encoded(QStringLiteral("/other")).constData(), "tmpfs", 0, nullptr) != 0 ||
        // The same file system, so its device number is no different.
        mount(encoded(QStringLiteral("/kept")).constData(), encoded(QStringLiteral("/doomed/sub/bound")).constData(), nullptr, MS_BIND, nullptr) != 0)
        return 77;
    writeFile(root + QStringLiteral("/doomed/plain.txt"));
    writeFile(root + QStringLiteral("/doomed/sub/disk/mounted.txt"));
    writeFile(root + QStringLiteral("/away/disk/mounted.txt"));

    Task remove(Task::Delete, {root + QStringLiteral("/doomed")}, {});
    remove.run();
    Task removeMount(Task::Delete, {root + QStringLiteral("/doomed/sub/disk")}, {});
    removeMount.run();
    Task move(Task::Move, {root + QStringLiteral("/away")}, root + QStringLiteral("/other"));
    move.run();
    for (const char *file : {"/doomed/plain.txt", "/doomed/sub/disk/mounted.txt", "/kept/bound.txt", "/away/disk/mounted.txt"})
        printf("%s %s\n", file, QFileInfo::exists(root + QLatin1String(file)) ? "exists" : "gone");
    for (const Task *task : {&remove, &removeMount, &move})
        for (const QString &error : task->progress().errors)
            printf("%s\n", qPrintable(error));
    return 0;
}

bool confineWritesTo(const QString &root) {
    const long abi = syscall(SYS_landlock_create_ruleset, nullptr, 0, LANDLOCK_CREATE_RULESET_VERSION);
    if (abi < 1)
        return false;
    __u64 write = LANDLOCK_ACCESS_FS_WRITE_FILE | LANDLOCK_ACCESS_FS_REMOVE_DIR | LANDLOCK_ACCESS_FS_REMOVE_FILE |
                  LANDLOCK_ACCESS_FS_MAKE_CHAR | LANDLOCK_ACCESS_FS_MAKE_DIR | LANDLOCK_ACCESS_FS_MAKE_REG |
                  LANDLOCK_ACCESS_FS_MAKE_SOCK | LANDLOCK_ACCESS_FS_MAKE_FIFO | LANDLOCK_ACCESS_FS_MAKE_BLOCK |
                  LANDLOCK_ACCESS_FS_MAKE_SYM;
    if (abi >= 2)
        write |= LANDLOCK_ACCESS_FS_REFER;
    if (abi >= 3)
        write |= LANDLOCK_ACCESS_FS_TRUNCATE;
    landlock_ruleset_attr attr{};
    attr.handled_access_fs = write | LANDLOCK_ACCESS_FS_EXECUTE;
    const int ruleset = int(syscall(SYS_landlock_create_ruleset, &attr, sizeof attr, 0));
    if (ruleset < 0)
        return false;
    auto allow = [ruleset](const char *path, __u64 access) {
        landlock_path_beneath_attr rule{};
        rule.allowed_access = access;
        rule.parent_fd = open(path, O_PATH | O_CLOEXEC);
        const bool ok = rule.parent_fd >= 0 &&
                        syscall(SYS_landlock_add_rule, ruleset, LANDLOCK_RULE_PATH_BENEATH, &rule, 0) == 0;
        if (rule.parent_fd >= 0)
            close(rule.parent_fd);
        return ok;
    };
    const bool ok = allow(QFile::encodeName(root).constData(), write) &&
                    allow("/dev/null", LANDLOCK_ACCESS_FS_WRITE_FILE | (abi >= 3 ? LANDLOCK_ACCESS_FS_TRUNCATE : 0)) &&
                    prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0 && syscall(SYS_landlock_restrict_self, ruleset, 0) == 0;
    close(ruleset);
    return ok;
}

} // namespace

class ScoutTest : public QObject {
    Q_OBJECT

private:
    QTemporaryDir m_root;

    QString makeTree() {
        const QString base = m_root.path() + QStringLiteral("/tree-") + QString::number(++m_trees);
        QDir().mkpath(base + QStringLiteral("/alpha/inner"));
        QDir().mkpath(base + QStringLiteral("/beta"));
        writeFile(base + QStringLiteral("/alpha/inner/deep.txt"));
        writeFile(base + QStringLiteral("/alpha/one.md"), "# One\n");
        writeFile(base + QStringLiteral("/file10.txt"));
        writeFile(base + QStringLiteral("/file2.txt"));
        writeFile(base + QStringLiteral("/notes.md"), "# Notes\n\nsome text\n");
        writeFile(base + QStringLiteral("/.hidden"));
        return base;
    }

    // Every entry below `root`, hidden ones too, without following symlinks.
    static QStringList treeNames(const QString &root) {
        QStringList names;
        QDirIterator it(root, QDir::AllEntries | QDir::Hidden | QDir::System | QDir::NoDotAndDotDot, QDirIterator::Subdirectories);
        while (it.hasNext())
            names << it.next().mid(root.size() + 1);
        names.sort();
        return names;
    }

    static void keys(MainWindow &w, const QString &text) {
        for (QChar c : text) {
            QWidget *target = w.prompt()->isOpen() ? static_cast<QWidget *>(w.prompt()->edit()) : &w;
            QTest::keyClick(target, c.toLatin1());
        }
    }

    static void key(MainWindow &w, Qt::Key k, Qt::KeyboardModifiers mods = Qt::NoModifier) {
        QWidget *target = w.prompt()->isOpen() ? static_cast<QWidget *>(w.prompt()->edit()) : &w;
        QTest::keyClick(target, k, mods);
    }

    // Waits for running tasks and for the listing and preview they change.
    static void settle(MainWindow &w) {
        QTRY_COMPARE(w.tasks()->activeCount(), 0);
        QTest::qWait(20);
        QTRY_VERIFY(w.isIdle());
    }

    // Sends one event of a held key to the prompt, if one is open, or else to the window.
    static void sendHeld(MainWindow &w, QEvent::Type type, Qt::Key k, Qt::KeyboardModifiers mods, bool repeat) {
        QString text;
        if (k >= Qt::Key_A && k <= Qt::Key_Z && !(mods & Qt::ControlModifier))
            text = (mods & Qt::ShiftModifier) ? QString(QChar(char16_t(k))) : QString(QChar(char16_t(k))).toLower();
        else if (k == Qt::Key_Space)
            text = QStringLiteral(" ");
        else if (k == Qt::Key_Return)
            text = QStringLiteral("\r");
        else if (k == Qt::Key_Backspace)
            text = QStringLiteral("\b");
        else if (k == Qt::Key_Escape)
            text = QStringLiteral("\x1b");
        else if (k == Qt::Key_Delete)
            text = QStringLiteral("\x7f");
        else if (k > Qt::Key_Space && k < 0x7f)
            text = QString(QChar(char16_t(k)));
        QWidget *target = &w;
        if (w.prompt()->isOpen())
            target = w.prompt()->edit();
        else if (w.chooserBar() && w.chooserBar()->nameEdit() && w.chooserBar()->nameEdit()->hasFocus())
            target = w.chooserBar()->nameEdit();
        QKeyEvent event(type, k, mods, text, repeat);
        QApplication::sendEvent(target, &event);
    }

    // Presses a key and then repeats it as Qt does while it is held, or when its release comes late after a stall:
    // a release and a press, both marked as repeats. The window settles after each press.
    static void hold(MainWindow &w, Qt::Key k, int repeats, Qt::KeyboardModifiers mods = Qt::NoModifier) {
        sendHeld(w, QEvent::KeyPress, k, mods, false);
        settle(w);
        for (int i = 0; i < repeats; ++i) {
            sendHeld(w, QEvent::KeyRelease, k, mods, true);
            sendHeld(w, QEvent::KeyPress, k, mods, true);
            settle(w);
        }
        sendHeld(w, QEvent::KeyRelease, k, mods, false);
    }

    // home/alpha/deep/one and the files b to f, as in the Rust port's tests of held keys. Returns home.
    QString heldTree() {
        const QString home = m_root.path() + QStringLiteral("/held-") + QString::number(++m_trees) + QStringLiteral("/home");
        QDir().mkpath(home + QStringLiteral("/alpha/deep"));
        for (const char *file : {"alpha/deep/one", "b", "c", "d", "e", "f"})
            writeFile(home + u'/' + QLatin1String(file), "text");
        return home;
    }

    static QString currentName(MainWindow &w) {
        const FileEntry *e = w.currentEntry();
        return e ? e->name : QString();
    }

    // Opens the real context menu on `row` and hands it to `use`.
    static void withContextMenu(MainWindow &w, int row, const std::function<void(QMenu *)> &use) {
        bool ran = false;
        QTimer::singleShot(0, &w, [&] {
            auto *menu = qobject_cast<QMenu *>(QApplication::activePopupWidget());
            if (menu) {
                use(menu);
                ran = true;
                menu->close();
            }
        });
        emit w.currentView()->contextMenuRequested(row, w.mapToGlobal(QPoint(20, 20)));
        QVERIFY(ran);
    }

    // Labels without keys; "|" for dividers.
    static QStringList menuLabels(MainWindow &w, int row) {
        QStringList labels;
        withContextMenu(w, row, [&](QMenu *menu) {
            for (const QAction *a : menu->actions())
                labels << (a->isSeparator() ? QStringLiteral("|") : a->text().section(u'\t', 0, 0));
        });
        return labels;
    }

    static int rowOf(MainWindow &w, const QString &name) {
        for (int i = 0; i < w.currentModel()->rowCount(); ++i)
            if (w.currentModel()->entry(i)->name == name)
                return i;
        return -1;
    }

    QString script(const QString &name, const QByteArray &body) {
        const QString path = m_root.path() + QStringLiteral("/bin/") + name;
        writeFile(path, "#!/bin/sh\n" + body);
        QFile::setPermissions(path, QFile::ReadOwner | QFile::WriteOwner | QFile::ExeOwner);
        return path;
    }

    static QByteArray readBytes(const QString &path) {
        QFile f(path);
        return f.open(QIODevice::ReadOnly) ? f.readAll() : QByteArray();
    }

    static QStringList namesIn(const QString &dir) {
        return QDir(dir).entryList(QDir::AllEntries | QDir::Hidden | QDir::System | QDir::NoDotAndDotDot, QDir::Name);
    }

    static int modeOf(const QString &path) {
        struct stat st {};
        return lstat(QFile::encodeName(path).constData(), &st) == 0 ? int(st.st_mode & 07777) : -1;
    }

    // Points the home trash at `dataHome`/Trash while the guard lives.
    [[nodiscard]] static auto ownDataHome(const QString &dataHome) {
        const QByteArray saved = qgetenv("XDG_DATA_HOME");
        qputenv("XDG_DATA_HOME", QFile::encodeName(dataHome));
        return qScopeGuard([saved] { qputenv("XDG_DATA_HOME", saved); });
    }

    int m_trees = 0;
    QList<QStringList> m_launches;

private slots:
    void initTestCase() {
        QVERIFY(m_root.isValid());
        qputenv("XDG_DATA_HOME", (m_root.path() + QStringLiteral("/xdg-data")).toLocal8Bit());
        qputenv("XDG_CONFIG_HOME", (m_root.path() + QStringLiteral("/xdg-config")).toLocal8Bit());
        qputenv("XDG_STATE_HOME", (m_root.path() + QStringLiteral("/xdg-state")).toLocal8Bit());
        QDir().mkpath(m_root.path() + QStringLiteral("/xdg-data"));
        Theme::instance().init();
        // No test starts a real program: only stand-ins the tests write under m_root run.
        launcher::setHook([this](const QString &program, const QStringList &args, const QString &dir) {
            m_launches << (QStringList{program} + args);
            if (program.startsWith(m_root.path() + u'/'))
                return QProcess::startDetached(program, args, dir);
            return true;
        });
        launcher::setRunFilter([this](const QString &program, const QStringList &args, const QString &) {
            m_launches << (QStringList{program} + args);
            return program.startsWith(m_root.path() + u'/');
        });
        preview::setLoadHook(&LoadGate::pass);
    }

    void cleanupTestCase() {
        for (const QStringList &argv : std::as_const(m_launches))
            qInfo("launch: %s", qPrintable(argv.join(u' ')));
    }

    void fuzzyRanksBasenameAndBoundaries() {
        QVERIFY(fuzzy::match(u"mw", u"src/mainwindow.cpp"));
        QVERIFY(!fuzzy::match(u"xyz", u"src/mainwindow.cpp"));
        fuzzy::Match a, b;
        QVERIFY(fuzzy::match(u"launch", u"Documents/notes/launch-plan.md", &a));
        QVERIFY(fuzzy::match(u"launch", u"lib/a/u/n/c/h/readme", &b));
        QVERIFY(a.score > b.score);
        QCOMPARE(a.positions.size(), 6);
        // Smartcase: an uppercase query only matches uppercase text.
        QVERIFY(!fuzzy::match(u"Notes", u"docs/notes.md"));
        QVERIFY(fuzzy::match(u"notes", u"docs/Notes.md"));
        fuzzy::Match exact, scattered;
        QVERIFY(fuzzy::match(u"main", u"src/main.zig", &exact));
        QVERIFY(fuzzy::match(u"main", u"src/my_animation.zig", &scattered));
        QVERIFY(exact.score > scattered.score);
    }

    void keymapSequencesAndCounts() {
        KeyMap km;
        km.bind(QStringLiteral("gg"), QStringLiteral("top"));
        km.bind(QStringLiteral("gh"), QStringLiteral("cd ~"), QStringLiteral("Home"));
        km.bind(QStringLiteral("j"), QStringLiteral("down"));
        km.bind(QStringLiteral("<C-d>"), QStringLiteral("half-page-down"));
        QCOMPARE(km.feed(QStringLiteral("g")).kind, KeyMap::Result::Pending);
        const auto conts = km.continuations();
        QCOMPARE(conts.size(), 2);
        QCOMPARE(conts[1].label, QStringLiteral("Home"));
        auto r = km.feed(QStringLiteral("g"));
        QCOMPARE(r.kind, KeyMap::Result::Command);
        QCOMPARE(r.command, QStringLiteral("top"));
        km.feed(QStringLiteral("1"));
        km.feed(QStringLiteral("2"));
        r = km.feed(QStringLiteral("j"));
        QCOMPARE(r.command, QStringLiteral("down"));
        QCOMPARE(r.count, 12);
        QCOMPARE(km.feed(QStringLiteral("x")).kind, KeyMap::Result::None);
        QCOMPARE(km.feed(QStringLiteral("<c-d>")).command, QStringLiteral("half-page-down"));
        QCOMPARE(KeyMap::normalizeToken(QStringLiteral("<S-x>")), QStringLiteral("X"));
        QCOMPARE(KeyMap::normalizeToken(QStringLiteral("<a-enter>")), QStringLiteral("<A-CR>"));
        QCOMPARE(KeyMap::normalizeToken(QStringLiteral("<C-D>")), QStringLiteral("<C-S-d>"));
        QCOMPARE(KeyMap::parseSequence(QStringLiteral("d<Space>x")),
                 (QStringList{QStringLiteral("d"), QStringLiteral("<Space>"), QStringLiteral("x")}));
    }

    void keyEventTokens() {
        QKeyEvent ctrlD(QEvent::KeyPress, Qt::Key_D, Qt::ControlModifier, QStringLiteral("\x04"));
        QCOMPARE(KeyMap::tokenFor(&ctrlD), QStringLiteral("<C-d>"));
        QKeyEvent shiftG(QEvent::KeyPress, Qt::Key_G, Qt::ShiftModifier, QStringLiteral("G"));
        QCOMPARE(KeyMap::tokenFor(&shiftG), QStringLiteral("G"));
        QKeyEvent altEnter(QEvent::KeyPress, Qt::Key_Return, Qt::AltModifier, QStringLiteral("\r"));
        QCOMPARE(KeyMap::tokenFor(&altEnter), QStringLiteral("<A-CR>"));
        QKeyEvent space(QEvent::KeyPress, Qt::Key_Space, Qt::NoModifier, QStringLiteral(" "));
        QCOMPARE(KeyMap::tokenFor(&space), QStringLiteral("<Space>"));
        QKeyEvent colon(QEvent::KeyPress, Qt::Key_Colon, Qt::ShiftModifier, QStringLiteral(":"));
        QCOMPARE(KeyMap::tokenFor(&colon), QStringLiteral(":"));
        QKeyEvent ctrlTab(QEvent::KeyPress, Qt::Key_Tab, Qt::ControlModifier);
        QCOMPARE(KeyMap::tokenFor(&ctrlTab), QStringLiteral("<C-Tab>"));
        QKeyEvent ctrlShiftTab(QEvent::KeyPress, Qt::Key_Backtab, Qt::ControlModifier | Qt::ShiftModifier);
        QCOMPARE(KeyMap::tokenFor(&ctrlShiftTab), QStringLiteral("<C-S-Tab>"));
        QKeyEvent shiftTab(QEvent::KeyPress, Qt::Key_Backtab, Qt::ShiftModifier);
        QCOMPARE(KeyMap::tokenFor(&shiftTab), QStringLiteral("<S-Tab>"));
        QKeyEvent alt3(QEvent::KeyPress, Qt::Key_3, Qt::AltModifier, QStringLiteral("3"));
        QCOMPARE(KeyMap::tokenFor(&alt3), QStringLiteral("<A-3>"));
    }

    void naturalSortAndSizes() {
        QVERIFY(naturalCompare(u"file2.txt", u"file10.txt") < 0);
        QVERIFY(naturalCompare(u"Alpha", u"beta") < 0);
        QVERIFY(naturalCompare(u"a01", u"a1") != 0);
        QCOMPARE(humanSize(28), QStringLiteral("28 B"));
        QCOMPARE(humanSize(8000), QStringLiteral("7.8 K"));
        QCOMPARE(humanSize(352256), QStringLiteral("344 K"));
    }

    void commandLineSplitting() {
        QCOMPARE(CommandRegistry::split(QStringLiteral("cd \"my dir\"")),
                 (QStringList{QStringLiteral("cd"), QStringLiteral("my dir")}));
        QCOMPARE(CommandRegistry::split(QStringLiteral("map gw 'cd ~/work'")),
                 (QStringList{QStringLiteral("map"), QStringLiteral("gw"), QStringLiteral("cd ~/work")}));
        const QString tricky = QStringLiteral("it's here");
        QCOMPARE(CommandRegistry::split(QStringLiteral("x ") + CommandRegistry::quote(tricky)).value(1), tricky);
    }

    void clipboardEncoding() {
        std::unique_ptr<QMimeData> data(makeFileMimeData({QStringLiteral("/tmp/a b"), QStringLiteral("/tmp/c")}, true));
        QCOMPARE(data->urls().size(), 2);
        QVERIFY(data->data(QStringLiteral("x-special/gnome-copied-files")).startsWith("cut\nfile:///tmp/a%20b"));
        const ClipboardFiles parsed = parseFileMimeData(data.get());
        QVERIFY(parsed.cut);
        QCOMPARE(parsed.paths, (QStringList{QStringLiteral("/tmp/a b"), QStringLiteral("/tmp/c")}));
    }

    void desktopExecExpansion() {
        QCOMPARE(DesktopApps::splitExec(QStringLiteral("foo --title \"a b\" %F")),
                 (QStringList{QStringLiteral("foo"), QStringLiteral("--title"), QStringLiteral("a b"), QStringLiteral("%F")}));
        DesktopApp multi{QStringLiteral("m.desktop"), QStringLiteral("M"), QStringLiteral("m %F"), {}, {}, false, {}};
        QCOMPARE(DesktopApps::commandLines(multi, {QStringLiteral("/a"), QStringLiteral("/b")}).size(), 1);
        DesktopApp single{QStringLiteral("s.desktop"), QStringLiteral("S"), QStringLiteral("s --open=%u"), {}, {}, false, {}};
        const auto lines = DesktopApps::commandLines(single, {QStringLiteral("/a"), QStringLiteral("/b")});
        QCOMPARE(lines.size(), 2);
        QCOMPARE(lines[0], (QStringList{QStringLiteral("s"), QStringLiteral("--open=file:///a")}));
        DesktopApp bare{QStringLiteral("b.desktop"), QStringLiteral("B"), QStringLiteral("b"), {}, {}, false, {}};
        QCOMPARE(DesktopApps::commandLines(bare, {QStringLiteral("/a")}).first(),
                 (QStringList{QStringLiteral("b"), QStringLiteral("/a")}));
    }

    void fileOperations() {
        const QString base = makeTree();
        const QString dest = base + QStringLiteral("/beta");
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);

        Task *copy = tasks.start(Task::Copy, {base + QStringLiteral("/alpha"), base + QStringLiteral("/notes.md")}, dest);
        QTRY_COMPARE(finished.size(), 1);
        QCOMPARE(copy->progress().state, Task::Done);
        QVERIFY(QFile::exists(dest + QStringLiteral("/alpha/inner/deep.txt")));
        QVERIFY(QFile::exists(dest + QStringLiteral("/notes.md")));

        // Copying again never overwrites.
        tasks.start(Task::Copy, {base + QStringLiteral("/notes.md")}, dest);
        QTRY_COMPARE(finished.size(), 2);
        QVERIFY(QFile::exists(dest + QStringLiteral("/notes (2).md")));

        Task *intoSelf = tasks.start(Task::Copy, {base + QStringLiteral("/alpha")}, base + QStringLiteral("/alpha/inner"));
        QTRY_COMPARE(finished.size(), 3);
        QCOMPARE(intoSelf->progress().state, Task::Failed);

        tasks.start(Task::Move, {base + QStringLiteral("/file2.txt")}, dest);
        QTRY_COMPARE(finished.size(), 4);
        QVERIFY(!QFile::exists(base + QStringLiteral("/file2.txt")));
        QVERIFY(QFile::exists(dest + QStringLiteral("/file2.txt")));

        Task *trash = tasks.start(Task::Trash, {base + QStringLiteral("/file10.txt")});
        QTRY_COMPARE(finished.size(), 5);
        QCOMPARE(trash->progress().state, Task::Done);
        QVERIFY(!QFile::exists(base + QStringLiteral("/file10.txt")));

        tasks.start(Task::Delete, {dest + QStringLiteral("/alpha")});
        QTRY_COMPARE(finished.size(), 6);
        QVERIFY(!QFileInfo::exists(dest + QStringLiteral("/alpha")));
    }

    void textPreviewsShowLineNumbers() {
        const QString base = makeTree();
        writeFile(base + QStringLiteral("/blob.bin"), QByteArray("\x00\x01\x02\xff\xfe", 5));
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        w.cd(base + QStringLiteral("/notes.md"));
        QTRY_VERIFY(w.isIdle());
        QTRY_COMPARE(w.preview()->kind(), Preview::Kind::Text);
        QVERIFY(w.preview()->lineNumbersShown());
        // Hex dumps keep their own offsets and get no gutter.
        w.cd(base + QStringLiteral("/blob.bin"));
        QTRY_VERIFY(w.isIdle());
        QTRY_VERIFY(w.preview()->text().contains(QStringLiteral("00000000")));
        QVERIFY(!w.preview()->lineNumbersShown());
        w.cd(base + QStringLiteral("/notes.md"));
        QTRY_VERIFY(w.isIdle());
        QTRY_VERIFY(w.preview()->lineNumbersShown());
        QVERIFY(w.runCommandLine(QStringLiteral("set line-numbers false")));
        QVERIFY(!w.preview()->lineNumbersShown());
        QVERIFY(w.preview()->text().contains(QStringLiteral("Notes")));
        QVERIFY(w.runCommandLine(QStringLiteral("set line-numbers toggle")));
        QVERIFY(w.preview()->lineNumbersShown());
    }

    void switchingHighlightedPreviewsIsSafe() {
        // Changing the syntax definition re-highlights the old text and queues work
        // that points into it; replacing the text must not leave that work dangling.
        const QString base = makeTree();
        QByteArray cpp, md, py;
        for (int i = 0; i < 200; ++i) {
            cpp += "/* comment " + QByteArray::number(i) + "\nstill comment */ int x" + QByteArray::number(i) + " = 1;\n";
            md += "# Heading " + QByteArray::number(i) + "\n\n```\ncode\n```\n";
            py += "s = \"\"\"doc " + QByteArray::number(i) + "\nmore\"\"\"\n";
        }
        writeFile(base + QStringLiteral("/a.cpp"), cpp);
        writeFile(base + QStringLiteral("/b.md"), md);
        writeFile(base + QStringLiteral("/c.py"), py);
        Marks marks;
        Preview preview(&marks);
        preview.resize(600, 400);
        preview.show();
        const QStringList files = {QStringLiteral("/a.cpp"), QStringLiteral("/b.md"), QStringLiteral("/c.py")};
        for (int round = 0; round < 30; ++round) {
            preview.showEntry(statEntry(base + files[round % 3]));
            if (round % 2)
                QCoreApplication::processEvents();
        }
        QTest::qWait(50);
        QVERIFY(preview.text().contains(QStringLiteral("Heading")) || preview.text().contains(QStringLiteral("doc")) ||
                preview.text().contains(QStringLiteral("comment")));
    }

    void pdfPreviewRendersWithoutWritingFiles() {
        // Given an output root, even "-", pdftoppm writes "<root>.png" into its
        // working directory, which for scout is usually the user's home.
        if (QStandardPaths::findExecutable(QStringLiteral("pdftoppm")).isEmpty())
            QSKIP("pdftoppm is not installed");
        const QString base = makeTree();
        const QString pdf = base + QStringLiteral("/doc.pdf");
        {
            QPdfWriter writer(pdf);
            QPainter painter(&writer);
            painter.drawText(QPointF(200, 200), QStringLiteral("page one"));
        }
        const QString work = base + QStringLiteral("/work");
        QVERIFY(QDir().mkpath(work));
        const QString previous = QDir::currentPath();
        QVERIFY(QDir::setCurrent(work));
        const auto restore = qScopeGuard([&] { QDir::setCurrent(previous); });

        Marks marks;
        Preview preview(&marks);
        preview.resize(600, 400);
        preview.show();
        preview.showEntry(statEntry(pdf));
        QCOMPARE(preview.kind(), Preview::Kind::Image);
        QTRY_VERIFY_WITH_TIMEOUT(preview.imageShown() || preview.kind() != Preview::Kind::Image, 15000);
        QVERIFY(preview.imageShown());
        QCOMPARE(QDir(work).entryList(QDir::AllEntries | QDir::Hidden | QDir::System | QDir::NoDotAndDotDot), QStringList());
    }

    static QColor centerPixel(const QImage &image) { return image.pixelColor(image.width() / 2, image.height() / 2); }

    static bool near(const QColor &a, const QColor &b) {
        return std::abs(a.red() - b.red()) < 40 && std::abs(a.green() - b.green()) < 40 && std::abs(a.blue() - b.blue()) < 40;
    }

    void svgPreviewsFillThePane() {
        QVERIFY2(QImageReader::supportedImageFormats().contains("svg"), "Qt's SVG image plugin is missing");
        const QString base = makeTree();
        writeFile(base + QStringLiteral("/icon.svg"),
                  "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"12\" viewBox=\"0 0 24 12\">"
                  "<rect width=\"24\" height=\"12\" fill=\"#00ff00\"/></svg>");
        Marks marks;
        Preview preview(&marks);
        preview.resize(600, 400);
        preview.show();
        preview.showEntry(statEntry(base + QStringLiteral("/icon.svg")));
        QCOMPARE(preview.kind(), Preview::Kind::Image);
        QTRY_VERIFY(!preview.imageView()->image().isNull());
        const QImage image = preview.imageView()->image();
        QVERIFY2(image.width() >= 400, qPrintable(QString::number(image.width())));
        QCOMPARE(image.width(), image.height() * 2);
        QVERIFY(preview.imageView()->caption().contains(QStringLiteral("24×12")));
    }

    void transparentImagesSitOnACheckerboard() {
        const QString base = makeTree();
        QImage clear(64, 64, QImage::Format_ARGB32);
        clear.fill(Qt::transparent);
        QVERIFY(clear.save(base + QStringLiteral("/clear.png")));
        Marks marks;
        Preview preview(&marks);
        preview.resize(600, 400);
        preview.show();
        preview.showEntry(statEntry(base + QStringLiteral("/clear.png")));
        QTRY_VERIFY(!preview.imageView()->image().isNull());
        const QImage shot = preview.imageView()->grab().toImage();
        const QPoint center(shot.width() / 2, (shot.height() - 40) / 2);
        QSet<QRgb> colors;
        for (int y = -16; y < 16; ++y)
            for (int x = -16; x < 16; ++x)
                colors.insert(shot.pixel(center + QPoint(x, y)));
        QCOMPARE(colors.size(), 2);
        QVERIFY(!colors.contains(Theme::p().base.rgb()));
    }

    void animatedGifsPlayWhilePreviewed() {
        const QString base = makeTree();
        // Two 8×8 frames, red then blue, 50 ms each, looping.
        writeFile(base + QStringLiteral("/two.gif"),
                  QByteArray("\x47\x49\x46\x38\x39\x61\x08\x00\x08\x00\xf0\x00\x00\xff\x00\x00\x00\x00\x00\x21\xff\x0b\x4e"
                             "\x45\x54\x53\x43\x41\x50\x45\x32\x2e\x30\x03\x01\x00\x00\x00\x21\xf9\x04\x00\x05\x00\x00\x00"
                             "\x2c\x00\x00\x00\x00\x08\x00\x08\x00\x00\x02\x07\x84\x8f\xa9\xcb\xed\x5d\x00\x00\x21\xf9\x04"
                             "\x00\x05\x00\x00\x00\x2c\x00\x00\x00\x00\x08\x00\x08\x00\x80\x00\x00\xff\x00\x00\x00\x02\x07"
                             "\x84\x8f\xa9\xcb\xed\x5d\x00\x00\x3b",
                             101));
        Marks marks;
        Preview preview(&marks);
        preview.resize(600, 400);
        preview.show();
        preview.showEntry(statEntry(base + QStringLiteral("/two.gif")));
        QTRY_VERIFY(preview.isAnimating());
        QVERIFY(preview.imageView()->caption().contains(QStringLiteral("2 frames")));
        QTRY_VERIFY(near(centerPixel(preview.imageView()->image()), Qt::red));
        QTRY_VERIFY(near(centerPixel(preview.imageView()->image()), Qt::blue));
        QTRY_VERIFY(near(centerPixel(preview.imageView()->image()), Qt::red));

        preview.hide();
        QVERIFY(!preview.isAnimating());
        preview.show();
        QVERIFY(preview.isAnimating());

        preview.showEntry(statEntry(base + QStringLiteral("/notes.md")));
        QVERIFY(!preview.isAnimating());
        QCOMPARE(preview.kind(), Preview::Kind::Text);
    }

    void pdfPreviewsTurnPagesWithJK() {
        QVERIFY2(!QStandardPaths::findExecutable(QStringLiteral("pdftoppm")).isEmpty(), "pdftoppm (poppler-utils) is not on PATH");
        QVERIFY2(!QStandardPaths::findExecutable(QStringLiteral("pdfinfo")).isEmpty(), "pdfinfo (poppler-utils) is not on PATH");
        const QString base = makeTree();
        const QString pdf = base + QStringLiteral("/doc.pdf");
        const QList<QColor> pages = {Qt::red, Qt::green, Qt::blue};
        {
            QPdfWriter writer(pdf);
            QPainter painter(&writer);
            for (qsizetype i = 0; i < pages.size(); ++i) {
                if (i > 0)
                    writer.newPage();
                painter.fillRect(painter.viewport(), pages[i]);
            }
        }
        // Closing while pdftoppm and pdfinfo still run must not call back into the preview.
        for (int i = 0; i < 5; ++i) {
            Marks marks;
            Preview closing(&marks);
            closing.resize(600, 400);
            closing.show();
            closing.showEntry(statEntry(pdf));
            QVERIFY(closing.turnPage(1) || closing.pdfPages() == 0);
        }

        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        w.cd(pdf);
        QTRY_VERIFY(w.isIdle());
        Preview *preview = w.preview();
        QCOMPARE(preview->kind(), Preview::Kind::Image);
        QTRY_VERIFY(!preview->imageView()->image().isNull());
        QVERIFY(near(centerPixel(preview->imageView()->image()), Qt::red));
        QTRY_COMPARE(preview->pdfPages(), 3);
        QVERIFY(preview->imageView()->caption().endsWith(QStringLiteral("page 1 of 3")));

        keys(w, QStringLiteral("J"));
        QCOMPARE(preview->pdfPage(), 2);
        QTRY_VERIFY(near(centerPixel(preview->imageView()->image()), Qt::green));
        keys(w, QStringLiteral("5J"));
        QCOMPARE(preview->pdfPage(), 3);
        QTRY_VERIFY(near(centerPixel(preview->imageView()->image()), Qt::blue));
        QVERIFY(preview->imageView()->caption().endsWith(QStringLiteral("page 3 of 3")));
        // Turns faster than pdftoppm renders: only the last one may land.
        keys(w, QStringLiteral("KKJK"));
        QCOMPARE(preview->pdfPage(), 1);
        QTRY_VERIFY(near(centerPixel(preview->imageView()->image()), Qt::red));
        QTest::qWait(300);
        QVERIFY(near(centerPixel(preview->imageView()->image()), Qt::red));
        QCOMPARE(preview->kind(), Preview::Kind::Image);

        // Another file starts over; coming back opens on page 1.
        keys(w, QStringLiteral("J"));
        QCOMPARE(preview->pdfPage(), 2);
        w.cd(base + QStringLiteral("/notes.md"));
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(preview->pdfPages(), 0);
        QVERIFY(!preview->turnPage(1));
        w.cd(pdf);
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(preview->pdfPage(), 1);
    }

    void navigationAndPreview() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(w.cwd(), base);
        QCOMPARE(currentName(w), QStringLiteral("alpha"));
        QCOMPARE(w.preview()->kind(), Preview::Kind::Directory);
        QCOMPARE(w.currentModel()->rowCount(), 5); // .hidden is hidden

        keys(w, QStringLiteral("j"));
        QCOMPARE(currentName(w), QStringLiteral("beta"));
        keys(w, QStringLiteral("G"));
        QCOMPARE(currentName(w), QStringLiteral("notes.md"));
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(w.preview()->kind(), Preview::Kind::Text);
        QVERIFY(w.preview()->text().contains(QStringLiteral("some text")));
        keys(w, QStringLiteral("gg"));
        QCOMPARE(currentName(w), QStringLiteral("alpha"));
        keys(w, QStringLiteral("3j"));
        QCOMPARE(currentName(w), QStringLiteral("file10.txt"));
        keys(w, QStringLiteral("k"));
        QCOMPARE(currentName(w), QStringLiteral("file2.txt")); // natural order

        keys(w, QStringLiteral("ggl"));
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(w.cwd(), base + QStringLiteral("/alpha"));
        keys(w, QStringLiteral("h"));
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(w.cwd(), base);
        QCOMPARE(currentName(w), QStringLiteral("alpha"));

        keys(w, QStringLiteral("zh"));
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(w.currentModel()->rowCount(), 6);

        keys(w, QStringLiteral("H"));
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(w.cwd(), base + QStringLiteral("/alpha"));
    }

    void copyPasteRenameCreate() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());

        keys(w, QStringLiteral("G"));
        QCOMPARE(currentName(w), QStringLiteral("notes.md"));
        keys(w, QStringLiteral("yy"));
        QVERIFY(w.statusBar()->message().contains(QStringLiteral("copied")));
        keys(w, QStringLiteral("ggjl")); // into beta
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(w.cwd(), base + QStringLiteral("/beta"));
        keys(w, QStringLiteral("pp"));
        QTRY_VERIFY(QFile::exists(base + QStringLiteral("/beta/notes.md")));
        QTRY_COMPARE(currentName(w), QStringLiteral("notes.md"));

        keys(w, QStringLiteral("r"));
        QVERIFY(w.prompt()->isOpen());
        QCOMPARE(w.prompt()->edit()->selectedText(), QStringLiteral("notes"));
        keys(w, QStringLiteral("renamed"));
        key(w, Qt::Key_Return);
        QTRY_VERIFY(QFile::exists(base + QStringLiteral("/beta/renamed.md")));
        QTRY_COMPARE(currentName(w), QStringLiteral("renamed.md"));

        keys(w, QStringLiteral("a"));
        keys(w, QStringLiteral("sub/"));
        key(w, Qt::Key_Return);
        QTRY_VERIFY(QFileInfo(base + QStringLiteral("/beta/sub")).isDir());
        QTRY_COMPARE(currentName(w), QStringLiteral("sub"));

        // Marks + cut + paste moves several files.
        keys(w, QStringLiteral("gg"));
        key(w, Qt::Key_Space);
        key(w, Qt::Key_Space);
        QCOMPARE(w.marks()->size(), 2);
        keys(w, QStringLiteral("dd"));
        QCOMPARE(w.marks()->size(), 0);
        keys(w, QStringLiteral("h"));
        QTRY_VERIFY(w.isIdle());
        keys(w, QStringLiteral("pp"));
        QTRY_VERIFY(QFile::exists(base + QStringLiteral("/renamed.md")));
        QTRY_VERIFY(QFileInfo(base + QStringLiteral("/sub")).isDir());
        QVERIFY(!QFileInfo::exists(base + QStringLiteral("/beta/sub")));

        // Trash
        QTRY_VERIFY(w.isIdle());
        QTRY_COMPARE(w.currentModel()->rowOf(QStringLiteral("renamed.md")) >= 0, true);
        w.runCommandLine(QStringLiteral("cd ") + base, 0);
        QTRY_VERIFY(w.isIdle());
        keys(w, QStringLiteral("/renamed"));
        key(w, Qt::Key_Return);
        QCOMPARE(currentName(w), QStringLiteral("renamed.md"));
        keys(w, QStringLiteral("dD"));
        QTRY_VERIFY(!QFile::exists(base + QStringLiteral("/renamed.md")));
    }

    void paletteMarksKeysFromConfig() {
        const QString conf = m_root.path() + QStringLiteral("/xdg-config/scout/scout.conf");
        writeFile(conf, "map zw cd /tmp\n");
        const QString base = makeTree();
        MainWindow w(base, true);
        QFile::remove(conf);
        w.show();
        QTRY_VERIFY(w.isIdle());
        key(w, Qt::Key_K, Qt::ControlModifier);
        QVERIFY(w.prompt()->isOpen());
        bool marked = false, plain = false;
        for (const PickerItem &item : w.picker()->items()) {
            if (item.keys.contains(QStringLiteral("•zw")))
                marked = true;
            if (item.description == QLatin1String("copy") && item.keys.contains(QStringLiteral("yy")) &&
                !item.keys.contains(u'•'))
                plain = true;
        }
        QVERIFY(marked);
        QVERIFY(plain);
        key(w, Qt::Key_Escape);
    }

    void filterFindAndCommands() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());

        keys(w, QStringLiteral("zf"));
        keys(w, QStringLiteral("file"));
        QTRY_COMPARE(w.currentModel()->rowCount(), 2);
        key(w, Qt::Key_Return);
        QCOMPARE(w.currentModel()->filter(), QStringLiteral("file"));
        key(w, Qt::Key_Escape);
        QTRY_COMPARE(w.currentModel()->rowCount(), 5);

        key(w, Qt::Key_F, Qt::ControlModifier);
        QVERIFY(w.prompt()->isOpen());
        keys(w, QStringLiteral("deep"));
        QTRY_VERIFY(!w.picker()->items().isEmpty());
        QCOMPARE(w.picker()->items().first().text, QStringLiteral("alpha/inner/deep.txt"));
        key(w, Qt::Key_Return);
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(w.cwd(), base + QStringLiteral("/alpha/inner"));
        QTRY_COMPARE(currentName(w), QStringLiteral("deep.txt"));

        key(w, Qt::Key_K, Qt::ControlModifier);
        keys(w, QStringLiteral("mkdir made"));
        key(w, Qt::Key_Return);
        QTRY_VERIFY(QFileInfo(base + QStringLiteral("/alpha/inner/made")).isDir());

        key(w, Qt::Key_K, Qt::ControlModifier);
        keys(w, QStringLiteral("hidd"));
        QTRY_VERIFY(!w.picker()->items().isEmpty());
        QCOMPARE(w.picker()->items().first().description, QStringLiteral("toggle-hidden"));
        key(w, Qt::Key_Return);
        QVERIFY(w.options().showHidden);

        QVERIFY(w.runCommandLine(QStringLiteral("map gw 'cd ") + base + QStringLiteral("/beta'")));
        keys(w, QStringLiteral("gw"));
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(w.cwd(), base + QStringLiteral("/beta"));
    }

    void themeSwitchRepaintsColumns() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.resize(900, 500);
        w.show();
        QTRY_VERIFY(w.isIdle());
        auto backgroundLightness = [&] {
            const QImage img = w.currentView()->viewport()->grab().toImage();
            return img.pixelColor(img.width() - 5, img.height() - 5).lightnessF();
        };
        QVERIFY(w.runCommandLine(QStringLiteral("set theme light")));
        QCoreApplication::processEvents();
        QVERIFY2(backgroundLightness() > 0.7, qPrintable(QString::number(backgroundLightness())));
        QVERIFY(w.runCommandLine(QStringLiteral("set theme dark")));
        QCoreApplication::processEvents();
        QVERIFY(backgroundLightness() < 0.3);
    }

    void textMeetsContrastInEveryTheme() {
        const QJsonObject stylix = QJsonDocument::fromJson(R"({
            "base00": "1e1e2e", "base01": "181825", "base02": "313244", "base03": "45475a",
            "base04": "585b70", "base05": "cdd6f4", "base06": "f5e0dc", "base07": "b4befe",
            "base08": "f38ba8", "base09": "fab387", "base0A": "f9e2af", "base0B": "a6e3a1",
            "base0C": "94e2d5", "base0D": "89b4fa", "base0E": "cba6f7", "base0F": "f2cdcd"})").object();
        QVERIFY(!stylix.isEmpty());
        for (const Palette &p : {Palette::fromBase16(stylix, QStringLiteral("stylix")), Palette::mocha(), Palette::latte(),
                                 Palette::layered(true), Palette::layered(false)}) {
            for (const Palette::TextRole &role : p.textRoles()) {
                const double ratio = Palette::contrast(role.fg, role.bg);
                QVERIFY2(ratio >= 4.5, qPrintable(QStringLiteral("%1: %2 %3 on %4 is %5:1")
                                                      .arg(p.name, role.name, role.fg.name(), role.bg.name())
                                                      .arg(ratio, 0, 'f', 2)));
            }
        }
        // Decorations keep the scheme's own colors.
        QCOMPARE(Palette::fromBase16(stylix, {}).overlay, QColor(QStringLiteral("#45475a")));
    }

    void layeredThemeFollowsThePortalAndPairsFonts() {
        Theme &theme = Theme::instance();
        const QFont before = theme.font();
        const auto portal = [&](uint scheme) {
            QVERIFY(QMetaObject::invokeMethod(&theme, "onPortalSettingChanged",
                                              Q_ARG(QString, QStringLiteral("org.freedesktop.appearance")),
                                              Q_ARG(QString, QStringLiteral("color-scheme")),
                                              Q_ARG(QDBusVariant, QDBusVariant(scheme))));
        };
        const auto restore = qScopeGuard([&] {
            portal(0);
            theme.setFontFamily({});
            theme.setMode(ThemeMode::Auto);
        });
        const QString base = makeTree();
        MainWindow w(base, false);
        QVERIFY(w.runCommandLine(QStringLiteral("set theme layered")));
        portal(1);
        QCOMPARE(Theme::p().name, QStringLiteral("layered-dark"));
        w.show();
        QTRY_VERIFY(w.isIdle());
        portal(2);
        QCOMPARE(Theme::p().name, QStringLiteral("layered-light"));
        // The status bar caches its segments' colors.
        auto *status = w.findChild<StatusBar *>();
        QVERIFY(status);
        const QImage switched = status->grab().toImage();
        QVERIFY(w.runCommandLine(QStringLiteral("set reverse false")));
        QCOMPARE(switched, status->grab().toImage());

        if (QFontDatabase::hasFamily(QStringLiteral("Inter")) && QFontDatabase::hasFamily(QStringLiteral("IBM Plex Mono"))) {
            QCOMPARE(theme.font().family(), QStringLiteral("Inter"));
            QCOMPARE(theme.codeFont().family(), QStringLiteral("IBM Plex Mono"));
        }
        QVERIFY(w.runCommandLine(QStringLiteral("set font Chosen")));
        QCOMPARE(theme.font().family(), QStringLiteral("Chosen"));
        QCOMPARE(theme.codeFont(), theme.font());

        theme.setFontFamily({});
        QVERIFY(w.runCommandLine(QStringLiteral("set theme auto")));
        QCOMPARE(theme.font(), before);
        QCOMPARE(theme.codeFont(), before);
    }

    void bareKeysAreNeverElidedAtTheirMeasuredWidth() {
        QVERIFY(!Theme::p().keyFill.isValid());
        const QString keys = QStringLiteral("Enter");
        const double size = Theme::instance().font().pointSizeF();
        const auto restore = qScopeGuard([&] { Theme::instance().setFontSize(size, true); });
        for (double points = 8; points <= 16; points += 0.5) {
            Theme::instance().setFontSize(points, true);
            QImage bare(200, 40, QImage::Format_RGB32), plain = bare;
            bare.fill(Qt::black);
            plain.fill(Qt::black);
            const QRect row(0, 0, card::keysWidth(keys), 40);
            QPainter p(&bare);
            card::paintKeys(p, row, keys);
            p.end();
            QPainter q(&plain);
            q.setFont(Theme::instance().font());
            q.setPen(Theme::p().key);
            q.drawText(row, Qt::AlignVCenter | Qt::AlignLeft, keys);
            q.end();
            QVERIFY2(bare == plain, qPrintable(QString::number(points)));
        }
    }

    void layeredSyntaxThemesLoadAndMeetContrast() {
        KSyntaxHighlighting::Repository repo;
        repo.addCustomSearchPath(QStringLiteral(":/scout/syntax"));
        for (const Palette &p : {Palette::layered(true), Palette::layered(false)}) {
            const KSyntaxHighlighting::Theme syntax = repo.theme(p.syntax);
            QVERIFY2(syntax.isValid(), qPrintable(p.syntax));
            QCOMPARE(QColor(syntax.editorColor(KSyntaxHighlighting::Theme::BackgroundColor)), p.base);
            for (int style = 0; style <= KSyntaxHighlighting::Theme::Others; ++style) {
                const QColor color(syntax.textColor(KSyntaxHighlighting::Theme::TextStyle(style)));
                QVERIFY2(Palette::contrast(color, p.base) >= 4.5,
                         qPrintable(QStringLiteral("%1 style %2: %3").arg(p.syntax).arg(style).arg(color.name())));
            }
        }
    }

    void deleteNeverFollowsSymlinks() {
        const QString base = makeTree();
        writeFile(base + QStringLiteral("/victim/keep.txt"));
        QDir().mkpath(base + QStringLiteral("/doomed"));
        QVERIFY(QFile::link(base + QStringLiteral("/victim"), base + QStringLiteral("/doomed/link")));
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *t = tasks.start(Task::Delete, {base + QStringLiteral("/doomed")});
        QTRY_COMPARE(finished.size(), 1);
        QCOMPARE(t->progress().state, Task::Done);
        QVERIFY(!QFileInfo::exists(base + QStringLiteral("/doomed")));
        QVERIFY(QFile::exists(base + QStringLiteral("/victim/keep.txt")));
    }

    void symlinkAliasCannotCopyIntoItself() {
        const QString base = makeTree();
        QVERIFY(QFile::link(base + QStringLiteral("/alpha"), base + QStringLiteral("/alias")));
        QVERIFY(isSameOrInside(base + QStringLiteral("/alias/inner"), base + QStringLiteral("/alpha")));
        QVERIFY(!isSameOrInside(base + QStringLiteral("/beta"), base + QStringLiteral("/alpha")));
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *t = tasks.start(Task::Copy, {base + QStringLiteral("/alpha")}, base + QStringLiteral("/alias/inner"));
        QTRY_COMPARE(finished.size(), 1);
        QCOMPARE(t->progress().state, Task::Failed);
        QVERIFY(!QFileInfo::exists(base + QStringLiteral("/alpha/inner/alpha")));
    }

    void renamesNeverReplace() {
        const QString base = makeTree();
        const QString a = base + QStringLiteral("/file2.txt");
        const QString b = base + QStringLiteral("/file10.txt");
        QCOMPARE(renameNoReplace(a, b), EEXIST);
        QVERIFY(QFile::exists(a));
        QVERIFY(QFile::link(base + QStringLiteral("/missing"), base + QStringLiteral("/dangling")));
        QCOMPARE(renameNoReplace(a, base + QStringLiteral("/dangling")), EEXIST);
        QCOMPARE(renameNoReplace(a, base + QStringLiteral("/fresh.txt")), 0);
        QCOMPARE(renameByReservation(base + QStringLiteral("/fresh.txt"), b), EEXIST);
        QCOMPARE(renameByReservation(base + QStringLiteral("/fresh.txt"), base + QStringLiteral("/dangling")), EEXIST);
        QCOMPARE(renameByReservation(base + QStringLiteral("/alpha"), base + QStringLiteral("/beta")), EEXIST);
        QVERIFY(QFileInfo(base + QStringLiteral("/alpha/one.md")).exists());
        QCOMPARE(renameByReservation(base + QStringLiteral("/alpha"), base + QStringLiteral("/gamma")), 0);
        QVERIFY(QFileInfo(base + QStringLiteral("/gamma/one.md")).exists());
        QCOMPARE(renameByReservation(base + QStringLiteral("/fresh.txt"), base + QStringLiteral("/fresh2.txt")), 0);
        QVERIFY(!QFileInfo::exists(base + QStringLiteral("/fresh.txt")));
        QCOMPARE(renameByReservation(base + QStringLiteral("/gamma"), base + QStringLiteral("/alpha")), 0);

        // Moving onto an existing name keeps both files.
        writeFile(base + QStringLiteral("/beta/notes.md"), "original\n");
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        tasks.start(Task::Move, {base + QStringLiteral("/notes.md")}, base + QStringLiteral("/beta"));
        QTRY_COMPARE(finished.size(), 1);
        QFile original(base + QStringLiteral("/beta/notes.md"));
        QVERIFY(original.open(QIODevice::ReadOnly));
        QCOMPARE(original.readAll(), QByteArray("original\n"));
        QVERIFY(QFile::exists(base + QStringLiteral("/beta/notes (2).md")));
    }

    void failedCopyLeavesNothingBehind() {
        if (geteuid() == 0)
            QSKIP("root can read unreadable files");
        const QString base = makeTree();
        writeFile(base + QStringLiteral("/src/ok.txt"));
        writeFile(base + QStringLiteral("/src/secret.txt"));
        QVERIFY(chmod(QFile::encodeName(base + QStringLiteral("/src/secret.txt")).constData(), 0) == 0);
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *t = tasks.start(Task::Copy, {base + QStringLiteral("/src")}, base + QStringLiteral("/beta"));
        QTRY_COMPARE(finished.size(), 1);
        QCOMPARE(t->progress().state, Task::Failed);
        QCOMPARE(QDir(base + QStringLiteral("/beta")).entryList(QDir::AllEntries | QDir::NoDotAndDotDot | QDir::Hidden),
                 QStringList());
    }

    void mimeRemovalOnlyAffectsLowerLevels() {
        const QString apps = m_root.path() + QStringLiteral("/xdg-data/applications");
        QDir().mkpath(apps);
        for (const char *id : {"scout-test-a", "scout-test-b"})
            writeFile(apps + QStringLiteral("/%1.desktop").arg(QLatin1String(id)),
                      QStringLiteral("[Desktop Entry]\nType=Application\nName=%1\nExec=%1 %f\nMimeType=text/x-scouttest;\n")
                          .arg(QLatin1String(id))
                          .toUtf8());
        const QString sysData = m_root.path() + QStringLiteral("/sys-data");
        writeFile(sysData + QStringLiteral("/applications/mimeapps.list"),
                  "[Removed Associations]\ntext/x-scouttest=scout-test-a.desktop;\n");
        writeFile(m_root.path() + QStringLiteral("/xdg-config/mimeapps.list"),
                  "[Default Applications]\ntext/x-scouttest=scout-test-b.desktop;\n"
                  "[Added Associations]\ntext/x-scouttest=scout-test-a.desktop;\n");
        qputenv("XDG_DATA_DIRS", sysData.toLocal8Bit());
        DesktopApps::instance().reload();
        const auto found = DesktopApps::instance().appsFor({QStringLiteral("text/x-scouttest")});
        QCOMPARE(found.size(), 2);
        QCOMPARE(found[0].id, QStringLiteral("scout-test-b.desktop"));
        QCOMPARE(found[1].id, QStringLiteral("scout-test-a.desktop"));
    }

    void filterKeepsRememberedCursor() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        keys(w, QStringLiteral("G"));
        QCOMPARE(currentName(w), QStringLiteral("notes.md"));
        keys(w, QStringLiteral("zffile"));
        key(w, Qt::Key_Return);
        QTRY_COMPARE(w.currentModel()->rowCount(), 2);
        key(w, Qt::Key_Escape);
        QTRY_COMPARE(w.currentModel()->rowCount(), 5);
        QCOMPARE(currentName(w), QStringLiteral("notes.md"));
    }

    void nameMatcherTakesSubstringsAndGlobs() {
        QVERIFY(NameMatcher(QStringLiteral("not")).matches(QStringLiteral("Notes.md")));
        QVERIFY(!NameMatcher(QStringLiteral("Not")).matches(QStringLiteral("notes.md")));
        QCOMPARE(NameMatcher(QStringLiteral("te")).span(QStringLiteral("notes.md")), (QPair<int, int>{2, 2}));
        const NameMatcher png(QStringLiteral("*.png"));
        QVERIFY(png.isGlob());
        QVERIFY(png.matches(QStringLiteral("cat.png")));
        QVERIFY(png.matches(QStringLiteral("CAT.PNG")));
        QVERIFY(!png.matches(QStringLiteral("cat.png.txt")));
        QCOMPARE(png.span(QStringLiteral("cat.png")), (QPair<int, int>{0, 7}));
        QVERIFY(!NameMatcher(QStringLiteral("*.PNG")).matches(QStringLiteral("cat.png")));
        QVERIFY(NameMatcher(QStringLiteral("file?.txt")).matches(QStringLiteral("file2.txt")));
        QVERIFY(!NameMatcher(QStringLiteral("file?.txt")).matches(QStringLiteral("file10.txt")));
        QVERIFY(NameMatcher(QStringLiteral("[ab]*")).matches(QStringLiteral("beta")));
        QVERIFY(!NameMatcher(QStringLiteral("[ab")).matches(QStringLiteral("[ab")));
    }

    void filterTakesGlobs() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        keys(w, QStringLiteral("f*.txt"));
        QTRY_COMPARE(w.currentModel()->rowCount(), 2);
        QCOMPARE(w.prompt()->style(), PromptSpec::Style::Bar);
        QCOMPARE(w.prompt()->info(), QStringLiteral("2 matches"));
        key(w, Qt::Key_Return);
        QCOMPARE(w.currentModel()->filter(), QStringLiteral("*.txt"));
        key(w, Qt::Key_Escape);
        QTRY_COMPARE(w.currentModel()->rowCount(), 5);
        keys(w, QStringLiteral("ffile?.txt"));
        QTRY_COMPARE(w.currentModel()->rowCount(), 1);
        QCOMPARE(currentName(w), QStringLiteral("file2.txt"));
        key(w, Qt::Key_Escape);
        QTRY_COMPARE(w.currentModel()->rowCount(), 5);
    }

    void searchBarCountsMatchesAndTakesGlobs() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        keys(w, QStringLiteral("/"));
        QVERIFY(w.prompt()->isOpen());
        QCOMPARE(w.prompt()->style(), PromptSpec::Style::Bar);
        // The bar sits above the status bar, which stays in view.
        QVERIFY(w.statusBar()->isVisible());
        QVERIFY(w.prompt()->geometry().bottom() < w.statusBar()->mapTo(&w, QPoint(0, 0)).y());
        keys(w, QStringLiteral("file"));
        QCOMPARE(currentName(w), QStringLiteral("file2.txt"));
        QCOMPARE(w.prompt()->info(), QStringLiteral("1 of 2"));
        QCOMPARE(w.currentView()->highlight().pattern(), QStringLiteral("file"));
        // The count follows the cursor when a click moves it.
        QTest::mouseClick(w.currentView()->viewport(), Qt::LeftButton, {},
                          w.currentView()->visualRect(w.currentModel()->index(3)).center());
        QCOMPARE(currentName(w), QStringLiteral("file10.txt"));
        QCOMPARE(w.prompt()->info(), QStringLiteral("2 of 2"));
        w.prompt()->edit()->setFocus();
        w.currentView()->setCurrentRow(2);
        key(w, Qt::Key_Return);
        keys(w, QStringLiteral("n"));
        QCOMPARE(currentName(w), QStringLiteral("file10.txt"));
        keys(w, QStringLiteral("N"));
        QCOMPARE(currentName(w), QStringLiteral("file2.txt"));

        // A glob matches whole names; Esc puts the cursor and the old search back.
        keys(w, QStringLiteral("/*.md"));
        QCOMPARE(currentName(w), QStringLiteral("notes.md"));
        QCOMPARE(w.prompt()->info(), QStringLiteral("1 of 1"));
        key(w, Qt::Key_Escape);
        QCOMPARE(currentName(w), QStringLiteral("file2.txt"));
        QCOMPARE(w.currentView()->highlight().pattern(), QStringLiteral("file"));
        keys(w, QStringLiteral("/*.MD"));
        QCOMPARE(w.prompt()->info(), QStringLiteral("no matches"));
        key(w, Qt::Key_Escape);
        key(w, Qt::Key_Escape);
        QVERIFY(w.currentView()->highlight().isEmpty());
    }

    void paletteMergesHelpAndRunsArguments() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(w.keymap()->keysFor(QStringLiteral("command")), QStringLiteral("<C-k>"));
        QCOMPARE(w.keymap()->keysFor(QStringLiteral("find")), QStringLiteral("<C-f>"));
        QVERIFY(w.keymap()->keysFor(QStringLiteral("help")).isEmpty());
        for (const Binding &b : w.keymap()->bindings()) {
            const QString keys = b.keys.join(u' ');
            QVERIFY2(!QStringList({QStringLiteral(":"), QStringLiteral("?"), QStringLiteral("<C-p>"), QStringLiteral("g f"),
                                   QStringLiteral("<C-b>")})
                          .contains(keys),
                     qPrintable(keys));
            if (keys == QLatin1String("<C-f>"))
                QCOMPARE(b.command, QStringLiteral("find"));
        }

        w.runCommandLine(QStringLiteral("map <A-q> leave"));
        key(w, Qt::Key_K, Qt::ControlModifier);
        QVERIFY(w.prompt()->isOpen());
        QCOMPARE(w.prompt()->style(), PromptSpec::Style::Palette);
        QVERIFY(w.picker()->isVisible());
        // One row per command with all of its keys, and one per binding that has arguments.
        auto row = [&](const QString &command) -> PickerItem {
            for (const PickerItem &item : w.picker()->items())
                if (item.description == command)
                    return item;
            return {};
        };
        QVERIFY(row(QStringLiteral("toggle-hidden")).keys.contains(QStringLiteral("zh")));
        QVERIFY(row(QStringLiteral("toggle-hidden")).keys.contains(QStringLiteral("Ctrl-h")));
        QCOMPARE(row(QStringLiteral("sort name")).text, QStringLiteral("Sort by name"));
        QCOMPARE(row(QStringLiteral("sort name")).keys, QStringLiteral("sn"));
        QVERIFY(row(QStringLiteral("command")).description.isEmpty());
        // Keys and several words are searchable.
        keys(w, QStringLiteral("zh"));
        QCOMPARE(w.picker()->items().first().description, QStringLiteral("toggle-hidden"));
        // Every key counts, however many a command has.
        w.prompt()->edit()->clear();
        keys(w, QStringLiteral("Alt-q"));
        QVERIFY(!w.picker()->items().isEmpty());
        QCOMPARE(w.picker()->items().first().description, QStringLiteral("leave"));
        w.prompt()->edit()->clear();
        keys(w, QStringLiteral("copy path"));
        QCOMPARE(w.picker()->items().first().description, QStringLiteral("copy-path"));
        // A command line with arguments runs as typed.
        w.prompt()->edit()->clear();
        keys(w, QStringLiteral("sort size"));
        key(w, Qt::Key_Return);
        QVERIFY(!w.prompt()->isOpen());
        QCOMPARE(w.options().sort, ViewOptions::Size);
        // Rows that need arguments fill in the name.
        key(w, Qt::Key_K, Qt::ControlModifier);
        keys(w, QStringLiteral("mkdir"));
        QCOMPARE(w.picker()->items().first().description, QStringLiteral("mkdir"));
        key(w, Qt::Key_Return);
        QTRY_VERIFY(w.prompt()->isOpen());
        QCOMPARE(w.prompt()->text(), QStringLiteral("mkdir "));
        key(w, Qt::Key_Escape);
        // Nothing found says so in a sentence.
        key(w, Qt::Key_K, Qt::ControlModifier);
        keys(w, QStringLiteral("qqxqz"));
        QVERIFY(w.picker()->items().isEmpty());
        QCOMPARE(w.picker()->emptyTitle(), QStringLiteral("No commands match “qqxqz”"));
        key(w, Qt::Key_Escape);
        // Enter on a search that matched nothing runs nothing, even if it starts with a command.
        const bool hidden = w.options().showHidden;
        key(w, Qt::Key_K, Qt::ControlModifier);
        keys(w, QStringLiteral("toggle-hidden xyz"));
        QVERIFY(w.picker()->items().isEmpty());
        key(w, Qt::Key_Return);
        QVERIFY(!w.prompt()->isOpen());
        QCOMPARE(w.options().showHidden, hidden);
        // The old command names open the same palette.
        for (const char *name : {"help", "command"}) {
            w.runCommandLine(QLatin1String(name));
            QVERIFY(w.prompt()->isOpen());
            QCOMPARE(w.picker()->header(), QStringLiteral("Commands"));
            key(w, Qt::Key_Escape);
            QVERIFY(!w.prompt()->isOpen());
        }
    }

    void keyMapSheetFollowsTheBindings() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        w.runCommandLine(QStringLiteral("map <C-y> copy"));
        w.runCommandLine(QStringLiteral("unmap yy"));
        w.runCommandLine(QStringLiteral("map <A-q> leave"));
        key(w, Qt::Key_K, Qt::ControlModifier);
        keys(w, QStringLiteral("keymap"));
        QCOMPARE(w.picker()->items().first().text, QStringLiteral("Show key map"));
        key(w, Qt::Key_Return);
        QVERIFY(w.keyMapSheet()->isVisible());
        QStringList titles;
        QString copyKeys, leaveKeys;
        for (const KeyMapSheet::Group &g : w.keyMapSheet()->groups()) {
            titles << g.title;
            for (const KeyMapSheet::Entry &e : g.entries) {
                if (e.description == QLatin1String("Copy to the clipboard"))
                    copyKeys = e.keys;
                if (e.description == QLatin1String("Go to the parent folder"))
                    leaveKeys = e.keys;
            }
        }
        // A fifth key for one command still shows.
        QVERIFY2(leaveKeys.contains(QStringLiteral("Alt-q")), qPrintable(leaveKeys));
        auto tabEntries = [&] {
            QStringList out;
            for (const KeyMapSheet::Group &g : w.keyMapSheet()->groups())
                for (const KeyMapSheet::Entry &e : g.entries)
                    if (e.description.startsWith(QLatin1String("Go to tab")))
                        out << e.keys + u' ' + e.description;
            return out;
        };
        QCOMPARE(tabEntries(), QStringList{QStringLiteral("Alt-1…Alt-9 Go to tab N")});
        key(w, Qt::Key_Escape);
        // A remapped tab key breaks the range up rather than hiding behind it.
        w.runCommandLine(QStringLiteral("unmap <A-5>"));
        w.runCommandLine(QStringLiteral("map X tab 5"));
        w.runCommandLine(QStringLiteral("keymap"));
        QVERIFY(tabEntries().contains(QStringLiteral("X Go to tab 5")));
        QVERIFY(!tabEntries().join(u' ').contains(QStringLiteral("Alt-5")));
        QCOMPARE(titles.mid(0, 9), (QStringList{QStringLiteral("Move"), QStringLiteral("Go"), QStringLiteral("Select"),
                                               QStringLiteral("Copy & move"), QStringLiteral("Remove & undo"),
                                               QStringLiteral("Open & change"), QStringLiteral("Find"), QStringLiteral("View"),
                                               QStringLiteral("Tabs")}));
        QVERIFY2(copyKeys.contains(QStringLiteral("Ctrl-y")) && !copyKeys.contains(QStringLiteral("yy")), qPrintable(copyKeys));
        QVERIFY(w.rect().contains(w.keyMapSheet()->geometry()));
        key(w, Qt::Key_Escape);
        QVERIFY(!w.keyMapSheet()->isVisible());
    }

    void propertiesShelfFollowsTheCursor() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.resize(1000, 600);
        w.show();
        QTRY_VERIFY(w.isIdle());
        const int fullHeight = w.preview()->height();
        key(w, Qt::Key_Return, Qt::AltModifier);
        PropertiesShelf *shelf = w.propertiesShelf();
        QTRY_VERIFY(shelf->isVisible());
        // The preview gives up the room rather than being covered.
        QTRY_VERIFY(w.preview()->height() < fullHeight);
        QVERIFY(w.preview()->geometry().bottom() < shelf->geometry().top());
        QCOMPARE(shelf->title(), QStringLiteral("alpha"));
        QTRY_VERIFY2(shelf->value(QStringLiteral("Total size")).contains(QStringLiteral("12 bytes")),
                     qPrintable(shelf->value(QStringLiteral("Total size"))));
        QCOMPARE(shelf->value(QStringLiteral("Contains")), QStringLiteral("2 items"));
        keys(w, QStringLiteral("G"));
        QTRY_COMPARE(shelf->title(), QStringLiteral("notes.md"));
        QVERIFY(shelf->value(QStringLiteral("Size")).contains(QStringLiteral("19 bytes")));
        QVERIFY(shelf->value(QStringLiteral("Access")).contains(QStringLiteral("-rw")));
        writeFile(base + QStringLiteral("/notes.md"), "# Notes, now longer\n");
        w.runCommandLine(QStringLiteral("reload"));
        QTRY_VERIFY(shelf->value(QStringLiteral("Size")).contains(QStringLiteral("20 bytes")));
        // One mark elsewhere doesn't pull the shelf away from the cursor; several marks get a summary.
        key(w, Qt::Key_Space);
        keys(w, QStringLiteral("gg"));
        QTRY_COMPARE(shelf->title(), QStringLiteral("alpha"));
        key(w, Qt::Key_Space);
        QTRY_COMPARE(shelf->title(), QStringLiteral("2 items"));
        QTRY_VERIFY(shelf->value(QStringLiteral("Total size")).contains(QStringLiteral("32 bytes")));
        key(w, Qt::Key_Escape);
        QVERIFY(shelf->isVisible());
        key(w, Qt::Key_Return, Qt::AltModifier);
        QVERIFY(!shelf->isVisible());
        QTRY_COMPARE(w.preview()->height(), fullHeight);
        // Esc closes it once nothing else is left to clear.
        key(w, Qt::Key_Return, Qt::AltModifier);
        QVERIFY(shelf->isVisible());
        key(w, Qt::Key_Escape);
        QVERIFY(!shelf->isVisible());
        // An empty folder shows nothing rather than the last item.
        w.cd(base + QStringLiteral("/beta"));
        QTRY_VERIFY(w.isIdle());
        key(w, Qt::Key_Return, Qt::AltModifier);
        QCOMPARE(shelf->title(), QStringLiteral("Nothing selected"));
    }

    void tabsShowEvenWhenThereIsOne() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(w.headerBar()->tabRects().size(), 1);
        w.runCommandLine(QStringLiteral("new-tab ") + base + QStringLiteral("/alpha"));
        QTRY_VERIFY(w.isIdle());
        const QList<QRect> tabs = w.headerBar()->tabRects();
        QCOMPARE(tabs.size(), 2);
        QVERIFY(tabs[0].right() < tabs[1].left());
        QTest::mouseClick(w.headerBar(), Qt::LeftButton, {}, tabs[0].center());
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(w.currentTab(), 0);
        QCOMPARE(w.cwd(), base);
    }

    void crossDeviceMoveCopiesThenRemoves() {
        struct stat shm {}, root {};
        if (stat("/dev/shm", &shm) != 0 || stat(QFile::encodeName(m_root.path()).constData(), &root) != 0 ||
            shm.st_dev == root.st_dev || access("/dev/shm", W_OK) != 0)
            QSKIP("needs /dev/shm on a separate, writable filesystem");
        QTemporaryDir other(QStringLiteral("/dev/shm/scout-test-XXXXXX"));
        QVERIFY(other.isValid());
        writeFile(other.path() + QStringLiteral("/pkg/a/one.txt"), "one\n");
        writeFile(other.path() + QStringLiteral("/pkg/two.txt"), "two\n");
        const QString base = makeTree();
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *t = tasks.start(Task::Move, {other.path() + QStringLiteral("/pkg")}, base + QStringLiteral("/beta"));
        QTRY_COMPARE(finished.size(), 1);
        QCOMPARE(t->progress().state, Task::Done);
        QVERIFY(QFile::exists(base + QStringLiteral("/beta/pkg/a/one.txt")));
        QVERIFY(QFile::exists(base + QStringLiteral("/beta/pkg/two.txt")));
        QVERIFY(!QFileInfo::exists(other.path() + QStringLiteral("/pkg")));
        QCOMPARE(QDir(base + QStringLiteral("/beta")).entryList(QDir::AllEntries | QDir::NoDotAndDotDot | QDir::Hidden),
                 QStringList{QStringLiteral("pkg")});
    }

    void unreadableFolderCopyCleansUp() {
        if (geteuid() == 0)
            QSKIP("root can read unreadable folders");
        const QString base = makeTree();
        writeFile(base + QStringLiteral("/src/ok.txt"));
        QDir().mkpath(base + QStringLiteral("/src/locked"));
        QVERIFY(chmod(QFile::encodeName(base + QStringLiteral("/src/locked")).constData(), 0) == 0);
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *t = tasks.start(Task::Copy, {base + QStringLiteral("/src")}, base + QStringLiteral("/beta"));
        QTRY_COMPARE(finished.size(), 1);
        chmod(QFile::encodeName(base + QStringLiteral("/src/locked")).constData(), 0700);
        QCOMPARE(t->progress().state, Task::Failed);
        QCOMPARE(QDir(base + QStringLiteral("/beta")).entryList(QDir::AllEntries | QDir::NoDotAndDotDot | QDir::Hidden),
                 QStringList());
    }

    void dropCopiesIntoFolder() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        // A drop onto a folder row is a copy unless the drag came from scout.
        emit w.currentView()->dropRequested({base + QStringLiteral("/notes.md")}, base + QStringLiteral("/beta"),
                                            Qt::CopyAction);
        QTRY_VERIFY(QFile::exists(base + QStringLiteral("/beta/notes.md")));
        QVERIFY(QFile::exists(base + QStringLiteral("/notes.md")));
    }
    void tabsKeepTheirOwnPlace() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        keys(w, QStringLiteral("G"));
        QCOMPARE(currentName(w), QStringLiteral("notes.md"));

        w.runCommandLine(QStringLiteral("new-tab ") + base + QStringLiteral("/alpha"));
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(w.tabCount(), 2);
        QCOMPARE(w.currentTab(), 1);
        QCOMPARE(w.cwd(), base + QStringLiteral("/alpha"));

        keys(w, QStringLiteral("gt"));
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(w.cwd(), base);
        QTRY_COMPARE(currentName(w), QStringLiteral("notes.md"));

        // A second tab in the same folder still restores its own cursor.
        w.runCommandLine(QStringLiteral("new-tab"));
        QTRY_VERIFY(w.isIdle());
        keys(w, QStringLiteral("gg"));
        QCOMPARE(w.tabCount(), 3);
        w.runCommandLine(QStringLiteral("tab 1"));
        QTRY_VERIFY(w.isIdle());
        QTRY_COMPARE(currentName(w), QStringLiteral("notes.md"));

        keys(w, QStringLiteral("q"));
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(w.tabCount(), 2);
        QVERIFY(w.isVisible());
        keys(w, QStringLiteral("uq"));
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(w.tabCount(), 3);
        QCOMPARE(w.cwd(), base);
    }

    void whichKeySkipsCountsAndFitsSmallWindows() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.resize(500, 300);
        w.show();
        QVERIFY(QTest::qWaitForWindowExposed(&w));
        QTRY_VERIFY(w.isIdle());

        keys(w, QStringLiteral("12"));
        QVERIFY(w.keymap()->isPending());
        QTest::qWait(500);
        QVERIFY(!w.whichKey()->isVisible());
        key(w, Qt::Key_Escape);
        QVERIFY(!w.keymap()->isPending());

        keys(w, QStringLiteral("g"));
        QTRY_VERIFY(w.whichKey()->isVisible());
        const QRect popup = w.whichKey()->geometry();
        QVERIFY2(w.rect().contains(popup), qPrintable(QStringLiteral("popup %1,%2 %3x%4 in %5x%6")
                                                          .arg(popup.x()).arg(popup.y()).arg(popup.width())
                                                          .arg(popup.height()).arg(w.width()).arg(w.height())));
        QVERIFY(popup.top() > w.statusBar()->height());
        QVERIFY(popup.bottom() < w.height() - w.statusBar()->height());
        QVERIFY(w.whichKey()->hiddenCount() > 0);

        // Any click drops the half-typed sequence, and Esc still reaches the window afterwards.
        QTest::mouseClick(w.currentView()->viewport(), Qt::LeftButton, {},
                          w.currentView()->visualRect(w.currentModel()->index(1)).center());
        QVERIFY(!w.whichKey()->isVisible());
        QVERIFY(!w.keymap()->isPending());
        QCOMPARE(currentName(w), QStringLiteral("beta"));
        QVERIFY(QTest::qWaitForWindowActive(&w));
        QCOMPARE(QApplication::focusWidget(), &w);
        keys(w, QStringLiteral("5g"));
        QTRY_VERIFY(w.whichKey()->isVisible());
        key(w, Qt::Key_Escape);
        QVERIFY(!w.whichKey()->isVisible());
        QVERIFY(!w.keymap()->isPending());

        w.resize(1200, 760);
        keys(w, QStringLiteral("g"));
        QTRY_VERIFY(w.whichKey()->isVisible());
        QVERIFY(w.rect().contains(w.whichKey()->geometry()));
        QCOMPARE(w.whichKey()->hiddenCount(), 0);
        QEvent deactivate(QEvent::WindowDeactivate);
        QCoreApplication::sendEvent(&w, &deactivate);
        QVERIFY(!w.whichKey()->isVisible());
        QVERIFY(!w.keymap()->isPending());
    }

    void visualModeMarksARange() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        auto marked = [&](const char *name) { return w.marks()->contains(base + u'/' + QLatin1String(name)); };

        keys(w, QStringLiteral("vjj"));
        QVERIFY(w.isVisualMode());
        QCOMPARE(w.statusBar()->mode(), QStringLiteral("VISUAL"));
        QCOMPARE(w.marks()->size(), 3);
        QVERIFY(marked("alpha") && marked("beta") && marked("file2.txt"));
        keys(w, QStringLiteral("k"));
        QCOMPARE(w.marks()->size(), 2);
        QVERIFY(!marked("file2.txt"));
        key(w, Qt::Key_Escape);
        QVERIFY(!w.isVisualMode());
        QVERIFY(w.statusBar()->mode().isEmpty());
        QCOMPARE(w.marks()->size(), 2);
        key(w, Qt::Key_Escape);
        QCOMPARE(w.marks()->size(), 0);

        // Marks from before stay put while the range grows and shrinks.
        keys(w, QStringLiteral("G"));
        key(w, Qt::Key_Space);
        keys(w, QStringLiteral("ggvj"));
        QCOMPARE(w.marks()->size(), 3);
        keys(w, QStringLiteral("k"));
        QCOMPARE(w.marks()->size(), 2);
        QVERIFY(marked("alpha") && marked("notes.md"));
        QTest::mouseClick(w.currentView()->viewport(), Qt::LeftButton, {},
                          w.currentView()->visualRect(w.currentModel()->index(2)).center());
        QCOMPARE(currentName(w), QStringLiteral("file2.txt"));
        QCOMPARE(w.marks()->size(), 4);
        keys(w, QStringLiteral("V"));
        QVERIFY(!w.isVisualMode());
        QCOMPARE(w.marks()->size(), 4);
        key(w, Qt::Key_Escape);

        // A command on the targets leaves visual mode and acts on the range.
        keys(w, QStringLiteral("ggjvj"));
        keys(w, QStringLiteral("yy"));
        QVERIFY(!w.isVisualMode());
        QCOMPARE(w.statusBar()->message(), QStringLiteral("copied 2 items"));
        QCOMPARE(clipboardFiles().paths, (QStringList{base + QStringLiteral("/beta"), base + QStringLiteral("/file2.txt")}));

        // Leaving the folder ends visual mode and keeps the marks.
        keys(w, QStringLiteral("ggvj"));
        keys(w, QStringLiteral("l"));
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(w.cwd(), base + QStringLiteral("/beta"));
        QVERIFY(!w.isVisualMode());
        QCOMPARE(w.marks()->size(), 2);
        keys(w, QStringLiteral("h"));
        QTRY_VERIFY(w.isIdle());
        key(w, Qt::Key_Escape);
        QCOMPARE(w.marks()->size(), 0);

        keys(w, QStringLiteral("gg"));
        key(w, Qt::Key_Space);
        keys(w, QStringLiteral("*"));
        QCOMPARE(w.marks()->size(), 4);
        QVERIFY(!marked("alpha"));
        key(w, Qt::Key_Escape);

        // Right-clicking another row ends visual mode with the range it had.
        auto closeMenuSoon = [&w] {
            QTimer::singleShot(0, &w, [] {
                for (QWidget *top : QApplication::topLevelWidgets())
                    if (auto *menu = qobject_cast<QMenu *>(top); menu && menu->isVisible())
                        menu->close();
            });
        };
        const QPoint fourth = w.currentView()->visualRect(w.currentModel()->index(3)).center();
        keys(w, QStringLiteral("ggvj"));
        const QSet<QString> range = w.marks()->pathSet();
        closeMenuSoon();
        QTest::mouseClick(w.currentView()->viewport(), Qt::RightButton, {}, fourth);
        QVERIFY(!w.isVisualMode());
        QCOMPARE(w.marks()->pathSet(), range);
        keys(w, QStringLiteral("ggvj"));
        closeMenuSoon();
        emit w.currentView()->customContextMenuRequested(fourth);
        QVERIFY(!w.isVisualMode());
        QCOMPARE(currentName(w), QStringLiteral("file10.txt"));
        QCOMPARE(w.marks()->pathSet(), range);
        key(w, Qt::Key_Escape);

        // Switching tabs clears the filter, which must not stretch the range over the rows it hid.
        keys(w, QStringLiteral("G"));
        w.runCommandLine(QStringLiteral("new-tab"));
        QTRY_VERIFY(w.isIdle());
        w.currentModel()->setFilter(QStringLiteral("l"));
        keys(w, QStringLiteral("ggvj"));
        QVERIFY(marked("alpha") && marked("file2.txt"));
        emit w.findChild<HeaderBar *>()->tabClicked(0);
        QTRY_VERIFY(w.isIdle());
        QVERIFY(!w.isVisualMode());
        QCOMPARE(w.marks()->size(), 2);
        QVERIFY(!marked("beta"));
    }

    void visualModeSurvivesRandomUse() {
        // Runs in a child confined to its own temporary folder, so random
        // navigation can never act on anything outside it.
        if (!qEnvironmentVariableIsSet("SCOUT_STRESS_CHILD")) {
            QProcess child;
            QProcessEnvironment env = QProcessEnvironment::systemEnvironment();
            const QString childTmp = m_root.path() + QStringLiteral("/stress-child");
            QVERIFY(QDir().mkpath(childTmp));
            env.insert(QStringLiteral("SCOUT_STRESS_CHILD"), QStringLiteral("1"));
            // The child's own temporary folder, which is all it may write to.
            env.insert(QStringLiteral("TMPDIR"), childTmp);
            child.setProcessEnvironment(env);
            child.setProcessChannelMode(QProcess::MergedChannels);
            child.start(QCoreApplication::applicationFilePath(), {QStringLiteral("visualModeSurvivesRandomUse")});
            QVERIFY(child.waitForFinished(10 * 60 * 1000));
            const QString output = QString::fromLocal8Bit(child.readAll());
            for (const QString &line : output.split(u'\n'))
                if (line.contains(QLatin1String("visual-mode checks")) || line.contains(QLatin1String("SKIP")))
                    qInfo("child: %s", qPrintable(line.trimmed()));
            QVERIFY2(child.exitStatus() == QProcess::NormalExit && child.exitCode() == 0, qPrintable(output));
            if (output.contains(QLatin1String("SKIP   : ScoutTest::visualModeSurvivesRandomUse")))
                QSKIP("Landlock is unavailable");
            return;
        }
        if (!confineWritesTo(QDir::tempPath()))
            QSKIP("Landlock is unavailable, and this test only runs confined");
        const QString outside = QFileInfo(QDir::tempPath()).absolutePath() + QStringLiteral("/scout-landlock-probe");
        const int probe = ::open(QFile::encodeName(outside).constData(), O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
        if (probe >= 0) {
            ::close(probe);
            ::unlink(QFile::encodeName(outside).constData());
        }
        QVERIFY2(probe < 0 && errno == EACCES, "Landlock did not confine the test");

        const QString base = m_root.path() + QStringLiteral("/stress");
        for (int i = 0; i < 60; ++i)
            writeFile(base + QStringLiteral("/f%1.txt").arg(i));
        for (int d = 0; d < 4; ++d)
            for (int i = 0; i < 15; ++i)
                writeFile(base + QStringLiteral("/dir%1/g%2").arg(d).arg(i));
        MainWindow w(base, false);
        w.resize(900, 500);
        w.show();
        QTRY_VERIFY(w.isIdle());

        bool seeded = false;
        const int seed = qEnvironmentVariableIntValue("SCOUT_STRESS_SEED", &seeded);
        std::mt19937 rng(seeded ? seed : 20261028);
        auto pick = [&rng](int n) { return int(std::uniform_int_distribution<int>(0, n - 1)(rng)); };
        static const char *motions[] = {"j", "k", "G", "gg", "5j", "3k", "12j", "2G"};
        int created = 0;
        int visualChecks = 0;
        QSignalSpy refreshes(w.currentModel(), &DirModel::refreshed);
        auto touchFiles = [&] {
            const QString dir = base + (pick(2) ? QString() : QStringLiteral("/dir%1").arg(pick(4)));
            if (pick(2)) {
                writeFile(dir + QStringLiteral("/new%1").arg(++created));
                return;
            }
            QString err;
            const QVector<FileEntry> entries = listDirectory(dir, &err);
            const FileEntry *victim = entries.isEmpty() ? nullptr : &entries[pick(int(entries.size()))];
            if (victim && !victim->isDir)
                QFile::remove(victim->path);
        };
        // Things that end visual mode, kept rarer so most steps run inside it.
        auto leaveVisual = [&] {
            switch (pick(8)) {
            case 0: key(w, Qt::Key_Space); break;
            case 1: {
                // Never above `base`, and never `l` on a file, which would launch its app.
                const FileEntry *e = w.currentEntry();
                if (e && e->isDir && (pick(3) || w.cwd() == base))
                    keys(w, QStringLiteral("l"));
                else if (w.cwd() != base)
                    keys(w, QStringLiteral("h"));
                break;
            }
            case 2: keys(w, QStringLiteral("H")); break;
            case 3:
                if (w.tabCount() < 4 && pick(2))
                    w.runCommandLine(QStringLiteral("new-tab"));
                else if (w.tabCount() > 1 && pick(2))
                    w.runCommandLine(QStringLiteral("close-tab"));
                else
                    w.runCommandLine(QStringLiteral("next-tab"));
                break;
            case 4: w.runCommandLine(pick(2) ? QStringLiteral("invert-marks") : QStringLiteral("unmark-all")); break;
            case 5: key(w, Qt::Key_Escape); break;
            case 6: w.runCommandLine(QStringLiteral("reload")); break;
            default: keys(w, QStringLiteral("V")); break;
            }
        };
        for (int step = 0; step < 3000; ++step) {
            switch (pick(20)) {
            case 0: case 1: case 2: case 3: case 4: case 5: case 6: case 7:
                keys(w, QLatin1String(motions[pick(int(std::size(motions)))]));
                break;
            case 8:
                key(w, pick(2) ? Qt::Key_D : Qt::Key_U, Qt::ControlModifier);
                break;
            case 9: case 10:
                if (!w.isVisualMode())
                    keys(w, pick(2) ? QStringLiteral("v") : QStringLiteral("V"));
                break;
            case 11:
                w.currentModel()->setFilter(pick(2) ? QString() : QString::number(pick(10)));
                break;
            case 12:
                // What the folder watcher does when something changes.
                w.currentModel()->reload();
                break;
            case 13: case 14:
                touchFiles();
                break;
            case 15:
                leaveVisual();
                break;
            default:
                QTest::qWait(pick(25));
                break;
            }
            QCoreApplication::processEvents();
            QVERIFY2(w.cwd() == base || w.cwd().startsWith(base + u'/'), qPrintable(w.cwd()));
            QVERIFY(w.isVisible());
            QVERIFY(w.tabCount() >= 1);
            QVERIFY(w.cursorRow() < w.currentModel()->rowCount());
            DirModel *model = w.currentModel();
            if (w.isVisualMode() && model->isLoaded() && !model->isLoading() && model->path() == w.cwd()) {
                if (const FileEntry *e = w.currentEntry()) {
                    QVERIFY2(w.marks()->contains(e->path), qPrintable(QStringLiteral("step %1: %2").arg(step).arg(e->path)));
                    ++visualChecks;
                }
            }
        }
        qInfo("visual-mode checks: %d, listing refreshes: %d", visualChecks, int(refreshes.size()));
        QVERIFY(visualChecks > 300);
        QVERIFY(refreshes.size() > 100);
        QVERIFY(m_launches.isEmpty());
    }

    void undoTrashMoveRenameAndCopy() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());

        w.cd(base + QStringLiteral("/notes.md"));
        QTRY_COMPARE(currentName(w), QStringLiteral("notes.md"));
        keys(w, QStringLiteral("dD"));
        QTRY_VERIFY(!QFile::exists(base + QStringLiteral("/notes.md")));
        QTRY_COMPARE(w.undoDepth(), 1);
        const QString trashFiles = QString::fromLocal8Bit(qgetenv("XDG_DATA_HOME")) + QStringLiteral("/Trash/files");
        const QString trashInfo = QString::fromLocal8Bit(qgetenv("XDG_DATA_HOME")) + QStringLiteral("/Trash/info");
        const int infosBefore = int(QDir(trashInfo).entryList(QDir::Files).size());
        keys(w, QStringLiteral("uu"));
        QTRY_VERIFY(QFile::exists(base + QStringLiteral("/notes.md")));
        QTRY_COMPARE(int(QDir(trashInfo).entryList(QDir::Files).size()), infosBefore - 1);
        QCOMPARE(w.undoDepth(), 0);

        // Move, then undo puts it back.
        w.tasks()->start(Task::Move, {base + QStringLiteral("/file2.txt")}, base + QStringLiteral("/beta"));
        QTRY_VERIFY(QFile::exists(base + QStringLiteral("/beta/file2.txt")));
        QTRY_COMPARE(w.undoDepth(), 1);
        w.runCommandLine(QStringLiteral("undo"));
        QTRY_VERIFY(QFile::exists(base + QStringLiteral("/file2.txt")));
        QVERIFY(!QFile::exists(base + QStringLiteral("/beta/file2.txt")));

        // Rename, then undo.
        QTRY_VERIFY(w.isIdle());
        w.cd(base + QStringLiteral("/file10.txt"));
        QTRY_COMPARE(currentName(w), QStringLiteral("file10.txt"));
        w.runCommandLine(QStringLiteral("rename ten.txt"));
        QVERIFY(QFile::exists(base + QStringLiteral("/ten.txt")));
        keys(w, QStringLiteral("uu"));
        QVERIFY(QFile::exists(base + QStringLiteral("/file10.txt")));
        QVERIFY(!QFile::exists(base + QStringLiteral("/ten.txt")));

        // Undoing a copy moves the copy to the trash.
        w.tasks()->start(Task::Copy, {base + QStringLiteral("/file10.txt")}, base + QStringLiteral("/beta"));
        QTRY_VERIFY(QFile::exists(base + QStringLiteral("/beta/file10.txt")));
        QTRY_COMPARE(w.undoDepth(), 1);
        w.runCommandLine(QStringLiteral("undo"));
        QTRY_VERIFY(!QFile::exists(base + QStringLiteral("/beta/file10.txt")));
        QVERIFY(QFile::exists(base + QStringLiteral("/file10.txt")));
        QVERIFY(QFile::exists(trashFiles));
    }

    void undoDoesNotReplaceANewFile() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        w.tasks()->start(Task::Move, {base + QStringLiteral("/file2.txt")}, base + QStringLiteral("/beta"));
        QTRY_COMPARE(w.undoDepth(), 1);
        writeFile(base + QStringLiteral("/file2.txt"), "newer\n");
        QSignalSpy finished(w.tasks(), &TaskManager::taskFinished);
        w.runCommandLine(QStringLiteral("undo"));
        QTRY_COMPARE(finished.size(), 1);
        QCOMPARE(finished.first().first().value<Task *>()->progress().state, Task::Failed);
        QFile f(base + QStringLiteral("/file2.txt"));
        QVERIFY(f.open(QIODevice::ReadOnly));
        QCOMPARE(f.readAll(), QByteArray("newer\n"));
        QVERIFY(QFile::exists(base + QStringLiteral("/beta/file2.txt")));
    }

    void restoreFromTrashFolder() {
        const QString base = makeTree();
        QString inTrash;
        QVERIFY(QFile::moveToTrash(base + QStringLiteral("/file2.txt"), &inTrash));
        QCOMPARE(trashOriginalPath(inTrash), base + QStringLiteral("/file2.txt"));
        MainWindow w(inTrash, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(currentName(w), QFileInfo(inTrash).fileName());
        keys(w, QStringLiteral("ur"));
        QTRY_VERIFY(QFile::exists(base + QStringLiteral("/file2.txt")));
        QVERIFY(!QFile::exists(inTrash));
        QVERIFY(trashInfoPath(inTrash).isEmpty());
        // Undoing the restore trashes it again.
        QTRY_COMPARE(w.undoDepth(), 1);
        w.runCommandLine(QStringLiteral("undo"));
        QTRY_VERIFY(!QFile::exists(base + QStringLiteral("/file2.txt")));
    }

    void trashingNeverReplacesWhatIsInTheTrash() {
        const QString base = makeTree(), trash = base + QStringLiteral("/data/Trash");
        const auto home = ownDataHome(base + QStringLiteral("/data"));
        // An entry without its info, as a program that crashed leaves it, and an info without its entry.
        writeFile(trash + QStringLiteral("/files/orphan.txt"), "old");
        const QByteArray lone = "[Trash Info]\nPath=/elsewhere/lone.txt\nDeletionDate=2020-01-01T00:00:00\n";
        writeFile(trash + QStringLiteral("/info/lone.txt.trashinfo"), lone);
        const QStringList sources = {base + QStringLiteral("/orphan.txt"), base + QStringLiteral("/lone.txt"),
                                     base + QStringLiteral("/alpha/same.txt"), base + QStringLiteral("/beta/same.txt")};
        const QByteArrayList contents = {"new", "mine", "alpha", "beta"};
        for (qsizetype i = 0; i < sources.size(); ++i)
            writeFile(sources[i], contents[i]);

        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *task = tasks.start(Task::Trash, sources);
        QTRY_COMPARE(finished.size(), 1);
        const Task::Progress p = task->progress();
        QCOMPARE(readBytes(trash + QStringLiteral("/files/orphan.txt")), QByteArray("old"));
        QCOMPARE(readBytes(trash + QStringLiteral("/info/lone.txt.trashinfo")), lone);
        QVERIFY2(p.errors.isEmpty(), qPrintable(p.errors.join(u'\n')));
        QCOMPARE(p.moved.size(), sources.size());
        QSet<QString> places;
        for (qsizetype i = 0; i < sources.size(); ++i) {
            const auto &[from, to] = p.moved[i];
            QCOMPARE(from, sources[i]);
            QCOMPARE(QFileInfo(to).absolutePath(), trash + QStringLiteral("/files"));
            QCOMPARE(readBytes(to), contents[i]);
            QCOMPARE(trashOriginalPath(to), from);
            places.insert(to);
        }
        QCOMPARE(places.size(), sources.size());
        QVERIFY(trashInfoPath(trash + QStringLiteral("/files/orphan.txt")).isEmpty());
        QCOMPARE(namesIn(trash + QStringLiteral("/files")).size(), sources.size() + 1);
        QCOMPARE(namesIn(trash + QStringLiteral("/info")).size(), sources.size() + 1);

        QList<QPair<QString, QString>> back;
        for (const auto &[from, to] : p.moved)
            back.append({to, from});
        Task *restore = tasks.startRestore(back);
        QTRY_COMPARE(finished.size(), 2);
        QVERIFY2(restore->progress().errors.isEmpty(), qPrintable(restore->progress().errors.join(u'\n')));
        for (qsizetype i = 0; i < sources.size(); ++i)
            QCOMPARE(readBytes(sources[i]), contents[i]);
        QCOMPARE(namesIn(trash + QStringLiteral("/files")), QStringList{QStringLiteral("orphan.txt")});
        QCOMPARE(namesIn(trash + QStringLiteral("/info")), QStringList{QStringLiteral("lone.txt.trashinfo")});
        QCOMPARE(readBytes(trash + QStringLiteral("/files/orphan.txt")), QByteArray("old"));
        QCOMPARE(readBytes(trash + QStringLiteral("/info/lone.txt.trashinfo")), lone);
    }

    void aNewProfileGetsAPrivateHomeTrash() {
        const QString base = makeTree(), trash = base + QStringLiteral("/new/share/Trash");
        QVERIFY2(QRegularExpression(QStringLiteral("^[A-Za-z0-9/._~-]+$")).match(base).hasMatch(), qPrintable(base));
        const auto home = ownDataHome(base + QStringLiteral("/new/share"));
        const QString source = base + QStringLiteral("/a b%ü.txt");
        writeFile(source, "odd");
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *task = tasks.start(Task::Trash, {source});
        QTRY_COMPARE(finished.size(), 1);
        const QString inTrash = trash + QStringLiteral("/files/a b%ü.txt");
        QCOMPARE(task->progress().moved, (QList<QPair<QString, QString>>{{source, inTrash}}));
        for (const char *folder : {"/new", "/new/share", "/new/share/Trash", "/new/share/Trash/files", "/new/share/Trash/info"})
            QVERIFY2(modeOf(base + QLatin1String(folder)) == 0700, folder);
        // Names and places of trashed files are nobody else's business.
        const QString info = trash + QStringLiteral("/info/a b%ü.txt.trashinfo");
        QCOMPARE(modeOf(info), 0600);
        const QStringList lines = QString::fromUtf8(readBytes(info)).split(u'\n');
        QCOMPARE(lines.value(0), QStringLiteral("[Trash Info]"));
        QCOMPARE(lines.value(1), QStringLiteral("Path=") + base + QStringLiteral("/a%20b%25%C3%BC.txt"));
        QVERIFY2(lines.value(2).startsWith(QStringLiteral("DeletionDate=")), qPrintable(lines.value(2)));
        const QDateTime deleted = QDateTime::fromString(lines.value(2).mid(13), QStringLiteral("yyyy-MM-ddTHH:mm:ss"));
        QVERIFY2(deleted.isValid(), qPrintable(lines.value(2)));
        QVERIFY(qAbs(deleted.secsTo(QDateTime::currentDateTime())) < 600);
        QCOMPARE(trashOriginalPath(inTrash), source);
    }

    void trashInfoIsReadAsTheSpecificationSays() {
        const QString base = makeTree();
        auto original = [&](const QString &trash, const QByteArray &info) {
            writeFile(base + u'/' + trash + QStringLiteral("/files/x"), "");
            writeFile(base + u'/' + trash + QStringLiteral("/info/x.trashinfo"), info);
            return trashOriginalPath(base + u'/' + trash + QStringLiteral("/files/x"));
        };
        QCOMPARE(original(QStringLiteral("Trash"), "[Trash Info]\nPath=/a%20b/../c\n"), QStringLiteral("/c"));
        QCOMPARE(original(QStringLiteral("Trash"), "Path=/no\n[Other]\nPath=/no\n[Trash Info]\r\n Path=/yes\r\n"), QStringLiteral("/yes"));
        QCOMPARE(original(QStringLiteral("Trash"), "[Trash Info]\nPath=\n"), QString());
        QCOMPARE(original(QStringLiteral("Trash"), "[Trash Info]\nPath=relative\n"), QString());
        QCOMPARE(original(QStringLiteral(".Trash-1000"), "[Trash Info]\nPath=a/b\n"), base + QStringLiteral("/a/b"));
        QCOMPARE(original(QStringLiteral(".Trash/1000"), "[Trash Info]\nPath=a/b\n"), base + QStringLiteral("/a/b"));
        // Restoring these would lead out of the mount, or to another name than the one shown.
        QCOMPARE(original(QStringLiteral(".Trash-1000"), "[Trash Info]\nPath=a/../../b\n"), QString());
        QCOMPARE(original(QStringLiteral("Trash"), "[Trash Info]\nPath=/a%00b\n"), QString());
        QCOMPARE(trashOriginalPath(base + QStringLiteral("/notes.md")), QString());
    }

    void trashingAtTheSameTimeKeepsEverything() {
        const QString base = makeTree(), trash = base + QStringLiteral("/Trash");
        const auto noTop = [](const QString &) { return QString(); };
        // Another program's leftovers under names scout is going to try.
        writeFile(trash + QStringLiteral("/files/same.txt"), "theirs");
        const QByteArray lone = "[Trash Info]\nPath=/theirs\n";
        writeFile(trash + QStringLiteral("/info/same (2).txt.trashinfo"), lone);
        constexpr int kThreads = 8, kEach = 25;
        auto source = [&](int t, int i) { return base + QStringLiteral("/src/%1-%2/same.txt").arg(t).arg(i); };
        for (int t = 0; t < kThreads; ++t)
            for (int i = 0; i < kEach; ++i)
                writeFile(source(t, i), QByteArray::number(t * kEach + i));
        std::vector<QStringList> trashed(kThreads), errors(kThreads);
        std::atomic_bool go = false;
        std::vector<std::thread> threads;
        for (int t = 0; t < kThreads; ++t)
            threads.emplace_back([&, t] {
                while (!go)
                    std::this_thread::yield();
                for (int i = 0; i < kEach; ++i) {
                    QString error;
                    trashed[t] << trashEntry(source(t, i), &error, trash, noTop);
                    if (!error.isEmpty())
                        errors[t] << error;
                }
            });
        go = true;
        for (std::thread &thread : threads)
            thread.join();
        QSet<QString> places;
        for (int t = 0; t < kThreads; ++t) {
            QVERIFY2(errors[t].isEmpty(), qPrintable(errors[t].join(u'\n')));
            for (int i = 0; i < kEach; ++i) {
                const QString to = trashed[t].value(i);
                QCOMPARE(QFileInfo(to).absolutePath(), trash + QStringLiteral("/files"));
                QCOMPARE(readBytes(to), QByteArray::number(t * kEach + i));
                QCOMPARE(trashOriginalPath(to), source(t, i));
                places.insert(to);
            }
        }
        QCOMPARE(places.size(), kThreads * kEach);
        QCOMPARE(readBytes(trash + QStringLiteral("/files/same.txt")), QByteArray("theirs"));
        QCOMPARE(readBytes(trash + QStringLiteral("/info/same (2).txt.trashinfo")), lone);
        QCOMPARE(namesIn(trash + QStringLiteral("/files")).size(), kThreads * kEach + 1);
        QCOMPARE(namesIn(trash + QStringLiteral("/info")).size(), kThreads * kEach + 1);

        // A "%1" in a name stays as it is in the numbered ones.
        for (const QByteArray text : {"first", "second"}) {
            writeFile(base + QStringLiteral("/100%1.txt"), text);
            QString error;
            trashEntry(base + QStringLiteral("/100%1.txt"), &error, trash, noTop);
            QVERIFY2(error.isEmpty(), qPrintable(error));
        }
        QCOMPARE(readBytes(trash + QStringLiteral("/files/100%1 (2).txt")), QByteArray("second"));

        // Nothing is left behind when trashing fails, and "a/.." is where the kernel says.
        QString error;
        QVERIFY(trashEntry(base + QStringLiteral("/missing"), &error, trash, noTop).isEmpty());
        QCOMPARE(error, QString::fromLocal8Bit(strerror(ENOENT)));
        // A name that cleaning would turn into its folder's is refused; relative ones are run from a folder of this test.
        const QString cwd = QDir::currentPath();
        const auto back = qScopeGuard([cwd] { QDir::setCurrent(cwd); });
        QVERIFY(QDir::setCurrent(base + QStringLiteral("/beta")));
        for (const QString &odd : {QString(), QStringLiteral("."), QStringLiteral("./"), base + QStringLiteral("/alpha/."),
                                   base + QStringLiteral("/alpha/./"), base + QStringLiteral("/alpha/inner/..")}) {
            error.clear();
            QVERIFY2(trashEntry(odd, &error, trash, noTop).isEmpty(), qPrintable(odd));
            QCOMPARE(error, QString::fromLocal8Bit(strerror(EINVAL)));
        }
        QVERIFY(QDir::setCurrent(cwd));
        QVERIFY(QFile::exists(base + QStringLiteral("/beta")) && QFile::exists(base + QStringLiteral("/alpha/inner/deep.txt")));
        QVERIFY(trashEntry(base + QStringLiteral("/alpha"), &error, base + QStringLiteral("/alpha/Trash"), noTop).isEmpty());
        QCOMPARE(namesIn(base + QStringLiteral("/alpha/Trash/files")), QStringList());
        QCOMPARE(namesIn(base + QStringLiteral("/alpha/Trash/info")), QStringList());
        QVERIFY(QFile::exists(base + QStringLiteral("/alpha/one.md")));
        QVERIFY(QFile::link(base + QStringLiteral("/alpha/inner"), base + QStringLiteral("/alias")));
        error.clear();
        const QString climbed = trashEntry(base + QStringLiteral("/alias/../one.md"), &error, trash, noTop);
        QVERIFY2(!climbed.isEmpty(), qPrintable(error));
        QCOMPARE(readBytes(climbed), QByteArray("# One\n"));
        QCOMPARE(trashOriginalPath(climbed), QFileInfo(base).canonicalFilePath() + QStringLiteral("/alpha/one.md"));
    }

    void aNameTakenWhileTrashingStaysWithItsOwner() {
        const QString base = makeTree(), data = base + QStringLiteral("/data"), trash = data + QStringLiteral("/Trash");
        const auto home = ownDataHome(data);
        writeFile(base + QStringLiteral("/racer.txt"), "ours");
        const QByteArray taken = QFile::encodeName(trash + QStringLiteral("/files/racer.txt"));
        const auto reset = qScopeGuard([] { renameHook = {}; });
        // Another program puts an entry without info there after scout's info claimed the name.
        std::atomic_bool claimedFirst = false;
        renameHook = [&](const char *to) {
            if (taken != to)
                return;
            claimedFirst = QFile::exists(trash + QStringLiteral("/info/racer.txt.trashinfo"));
            QFile theirs(trash + QStringLiteral("/files/racer.txt"));
            if (theirs.open(QIODevice::NewOnly))
                theirs.write("theirs");
        };
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *task = tasks.start(Task::Trash, {base + QStringLiteral("/racer.txt")});
        QTRY_COMPARE(finished.size(), 1);
        renameHook = {};
        QVERIFY(claimedFirst);
        const QString second = trash + QStringLiteral("/files/racer (2).txt");
        QCOMPARE(task->progress().moved, (QList<QPair<QString, QString>>{{base + QStringLiteral("/racer.txt"), second}}));
        QCOMPARE(readBytes(trash + QStringLiteral("/files/racer.txt")), QByteArray("theirs"));
        QCOMPARE(readBytes(second), QByteArray("ours"));
        // The claim on the first name went with the attempt.
        QVERIFY(trashInfoPath(trash + QStringLiteral("/files/racer.txt")).isEmpty());
        QCOMPARE(namesIn(trash + QStringLiteral("/info")), QStringList{QStringLiteral("racer (2).txt.trashinfo")});
        QCOMPARE(trashOriginalPath(second), base + QStringLiteral("/racer.txt"));
    }

    void otherMountsHaveTheirOwnTrash() {
        struct stat shm {}, root {};
        if (stat("/dev/shm", &shm) != 0 || stat(QFile::encodeName(m_root.path()).constData(), &root) != 0 ||
            shm.st_dev == root.st_dev || access("/dev/shm", W_OK) != 0)
            QSKIP("needs /dev/shm on a separate, writable filesystem");
        QTemporaryDir other(QStringLiteral("/dev/shm/scout-test-XXXXXX"));
        QVERIFY(other.isValid());
        // Stands in for the top of the mount, so nothing goes near the real one's trash.
        const QString top = QFileInfo(other.path()).canonicalFilePath();
        const auto topOf = [top](const QString &) { return top; };
        const QString base = makeTree(), home = base + QStringLiteral("/Trash"), user = QString::number(getuid());
        const QString shared = top + QStringLiteral("/.Trash"), own = top + QStringLiteral("/.Trash-") + user;
        const QString file = top + QStringLiteral("/sub/a b"), folder = top + QStringLiteral("/sub/folder");
        QString error;
        QVERIFY(!trashEntry(base + QStringLiteral("/notes.md"), &error, home, topOf).isEmpty());
        const QStringList inHome = namesIn(home + QStringLiteral("/files")) + namesIn(home + QStringLiteral("/info"));

        auto round = [&](const QString &trash) {
            writeFile(file, "file");
            writeFile(folder + QStringLiteral("/x"), "x");
            QList<QPair<QString, QString>> back;
            for (const QString &source : {file, folder}) {
                QString problem;
                const QString to = trashEntry(source, &problem, home, topOf);
                QVERIFY2(!to.isEmpty(), qPrintable(problem));
                QCOMPARE(to, trash + QStringLiteral("/files/") + QFileInfo(source).fileName());
                back.append({to, source});
            }
            QCOMPARE(namesIn(top + QStringLiteral("/sub")), QStringList());
            QCOMPARE(modeOf(trash), 0700);
            // The info gives the path below the mount, so it holds wherever that is mounted.
            QVERIFY(readBytes(trash + QStringLiteral("/info/a b.trashinfo")).contains("\nPath=sub/a%20b\n"));
            QCOMPARE(trashOriginalPath(back[0].first), file);
            QCOMPARE(trashOriginalPath(back[1].first), folder);
            TaskManager tasks;
            QSignalSpy finished(&tasks, &TaskManager::taskFinished);
            Task *restore = tasks.startRestore(back);
            QTRY_COMPARE(finished.size(), 1);
            QVERIFY2(restore->progress().errors.isEmpty(), qPrintable(restore->progress().errors.join(u'\n')));
            QCOMPARE(readBytes(file), QByteArray("file"));
            QCOMPARE(readBytes(folder + QStringLiteral("/x")), QByteArray("x"));
            QCOMPARE(namesIn(trash + QStringLiteral("/files")), QStringList());
            QCOMPARE(namesIn(trash + QStringLiteral("/info")), QStringList());
        };
        round(own);
        if (QTest::currentTestFailed())
            return;

        // Nothing opens what it trashes, which would wait for a writer here.
        QCOMPARE(mkfifo(QFile::encodeName(top + QStringLiteral("/pipe")).constData(), 0600), 0);
        QCOMPARE(trashEntry(top + QStringLiteral("/pipe"), &error, home, topOf), own + QStringLiteral("/files/pipe"));
        QVERIFY(QFile::remove(own + QStringLiteral("/files/pipe")));
        QVERIFY(QFile::remove(own + QStringLiteral("/info/pipe.trashinfo")));

        // The administrator's shared trash comes first, but only if it is a real folder with the sticky bit.
        QVERIFY(QDir().mkdir(shared));
        const auto openUp = qScopeGuard([&] { chmod(QFile::encodeName(shared).constData(), 01777); });
        chmod(QFile::encodeName(shared).constData(), 0777);
        round(own);
        QCOMPARE(namesIn(shared), QStringList());
        for (const mode_t mode : {01777, 01333, 01111}) {
            // Users need no right to list it, or to add to it once their own folder is there.
            chmod(QFile::encodeName(shared).constData(), mode);
            round(shared + u'/' + user);
            if (QTest::currentTestFailed())
                return;
        }
        chmod(QFile::encodeName(shared).constData(), 01777);
        QVERIFY(QDir(shared).removeRecursively());

        // A symlink would do in every other way: same mount, sticky, and the user's own.
        const QString trap = top + QStringLiteral("/trap");
        QVERIFY(QDir().mkdir(trap));
        chmod(QFile::encodeName(trap).constData(), 01777);
        QVERIFY(QFile::link(trap, shared));
        round(own);
        QCOMPARE(namesIn(trap), QStringList());

        // Without a place to go, the file stays.
        auto refused = [&] {
            writeFile(file, "file");
            QString problem;
            QVERIFY(trashEntry(file, &problem, home, topOf).isEmpty());
            QVERIFY2(problem.startsWith(QStringLiteral("can't trash it on this disk")), qPrintable(problem));
            QCOMPARE(readBytes(file), QByteArray("file"));
            QCOMPARE(namesIn(trap), QStringList());
        };
        for (const QString &inside : {QStringLiteral("/files"), QStringLiteral("/info")}) {
            QVERIFY(QDir(own + inside).removeRecursively());
            QVERIFY(QFile::link(trap, own + inside));
            refused();
            QVERIFY(QFile::remove(own + inside));
            QVERIFY(QDir().mkdir(own + inside));
        }
        QVERIFY(QDir(own).removeRecursively());
        QVERIFY(QFile::link(trap, own));
        refused();
        QCOMPARE(namesIn(home + QStringLiteral("/files")) + namesIn(home + QStringLiteral("/info")), inHome);
    }

    void trashingNeverCopiesToAnotherMount() {
        if (getuid() == 0)
            QSKIP("root ignores file permissions");
        struct stat shm {}, root {};
        if (stat("/dev/shm", &shm) != 0 || stat(QFile::encodeName(m_root.path()).constData(), &root) != 0 ||
            shm.st_dev == root.st_dev || access("/dev/shm", W_OK) != 0)
            QSKIP("needs /dev/shm on a separate, writable filesystem");
        QTemporaryDir other(QStringLiteral("/dev/shm/scout-test-XXXXXX"));
        QVERIFY(other.isValid());
        const QString top = QFileInfo(other.path()).canonicalFilePath(), file = top + QStringLiteral("/sub/file");
        const QString home = makeTree() + QStringLiteral("/Trash");
        writeFile(file, "file");
        // Nobody can make a trash at the top of this mount, or find it.
        const QList<std::function<QString(const QString &)>> tops = {[top](const QString &) { return top; },
                                                                     [](const QString &) { return QString(); }};
        for (const auto &topOf : tops) {
            chmod(QFile::encodeName(top).constData(), 0500);
            QString error;
            const QString to = trashEntry(file, &error, home, topOf);
            chmod(QFile::encodeName(top).constData(), 0700);
            QVERIFY(to.isEmpty());
            QVERIFY2(error.startsWith(QStringLiteral("can't trash it on this disk")), qPrintable(error));
            QCOMPARE(readBytes(file), QByteArray("file"));
            QVERIFY(!QFileInfo::exists(home));
            QVERIFY(!QFileInfo::exists(top + QStringLiteral("/.Trash-") + QString::number(getuid())));
        }
    }

    void theTopOfAMount() {
        QCOMPARE(mountTop(QStringLiteral("/")), QStringLiteral("/"));
        if (QFileInfo::exists(QStringLiteral("/proc/self/mountinfo")))
            QCOMPARE(mountTop(QStringLiteral("/proc/self")), QStringLiteral("/proc"));
        QCOMPARE(mountTop(m_root.path() + QStringLiteral("/missing")), QString());
        struct stat shm {}, root {};
        if (stat("/dev/shm", &shm) == 0 && stat("/dev", &root) == 0 && shm.st_dev != root.st_dev) {
            QTemporaryDir other(QStringLiteral("/dev/shm/scout-test-XXXXXX"));
            QVERIFY(other.isValid());
            QCOMPARE(mountTop(other.path()), QStringLiteral("/dev/shm"));
        }
        // Trashing waits for tasks that work on what is in the trash.
        const QString base = makeTree(), trash = homeTrash();
        Task trashing(Task::Trash, {base + QStringLiteral("/notes.md")}, {});
        Task emptying(Task::Delete, {trash + QStringLiteral("/files/notes.md")}, {});
        Task emptyingInfo(Task::Delete, {trash + QStringLiteral("/info/notes.md.trashinfo")}, {});
        Task unrelated(Task::Delete, {trash + QStringLiteral("/files/other.md")}, {});
        QVERIFY(tasksOverlap(trashing, emptying));
        QVERIFY(tasksOverlap(trashing, emptyingInfo));
        QVERIFY(!tasksOverlap(trashing, unrelated));
    }

    void renameAllHandlesSwapsAndRefusesCollisions() {
        const QString base = makeTree();
        writeFile(base + QStringLiteral("/a"), "A");
        writeFile(base + QStringLiteral("/b"), "B");
        QStringList errors;
        auto done = renameAll({{base + QStringLiteral("/a"), base + QStringLiteral("/b")},
                               {base + QStringLiteral("/b"), base + QStringLiteral("/a")}},
                              &errors);
        QVERIFY2(errors.isEmpty(), qPrintable(errors.join(u';')));
        QCOMPARE(done.size(), 2);
        QFile a(base + QStringLiteral("/a"));
        QVERIFY(a.open(QIODevice::ReadOnly));
        QCOMPARE(a.readAll(), QByteArray("B"));

        // A target that exists and isn't being renamed away stops everything.
        errors.clear();
        done = renameAll({{base + QStringLiteral("/a"), base + QStringLiteral("/c")},
                          {base + QStringLiteral("/b"), base + QStringLiteral("/notes.md")}},
                         &errors);
        QVERIFY(done.isEmpty());
        QCOMPARE(errors.size(), 1);
        QVERIFY(QFile::exists(base + QStringLiteral("/a")));
        QVERIFY(!QFile::exists(base + QStringLiteral("/c")));

        errors.clear();
        done = renameAll({{base + QStringLiteral("/a"), base + QStringLiteral("/same")},
                          {base + QStringLiteral("/b"), base + QStringLiteral("/same")}},
                         &errors);
        QVERIFY(done.isEmpty());
        QVERIFY(!errors.isEmpty());
        // Nothing is left behind under a staging name.
        for (const QString &name : QDir(base).entryList(QDir::AllEntries | QDir::Hidden | QDir::NoDotAndDotDot))
            QVERIFY2(!name.contains(QStringLiteral("scout-rename")), qPrintable(name));
    }

    void renameAllRefusesPathsThroughRenamedEntries() {
        const QString base = makeTree();
        const auto at = [&](const char *name) { return base + u'/' + QString::fromUtf8(name); };
        const auto pair = [&](const char *from, const char *to) { return QPair<QString, QString>(at(from), at(to)); };
        writeFile(at("src/file"), "F");
        writeFile(at("a"), "A");
        writeFile(at("b"), "B");
        // What renameAll said, once it is clear that it changed nothing.
        const auto refusal = [&](const QList<QPair<QString, QString>> &renames) {
            const QStringList before = treeNames(base);
            QStringList errors;
            const auto done = renameAll(renames, &errors);
            const QStringList after = treeNames(base);
            if (!done.isEmpty() || after != before)
                return QStringLiteral("changed things: %1 done, errors %2, now %3").arg(done.size()).arg(errors.join(u';'), after.join(u' '));
            return errors.join(u';');
        };
        const auto inside = [](const char *name, const char *folder) {
            return QStringLiteral("%1 is inside %2, which is being renamed too").arg(QLatin1String(name), QLatin1String(folder));
        };
        // src/file was staged as a hidden name in src, and then src was renamed: the file ended up hidden in moved/.
        QCOMPARE(refusal({pair("src/file", "src/new"), pair("src", "moved")}), inside("file", "src"));
        QCOMPARE(refusal({pair("src", "moved"), pair("src/file", "src/new")}), inside("file", "src"));
        // A new name inside a folder that is renamed too.
        QCOMPARE(refusal({pair("alpha", "omega"), pair("a", "alpha/a")}), inside("a", "alpha"));
        // The same through a symlink to that folder, or to one inside it.
        const auto link = [&](const QString &target, const char *name) {
            return symlink(QFile::encodeName(target).constData(), QFile::encodeName(at(name)).constData()) == 0;
        };
        QVERIFY(link(at("alpha"), "alias"));
        QVERIFY(link(at("alpha/inner"), "inner"));
        QCOMPARE(refusal({pair("alias/one.md", "alias/1.md"), pair("alpha", "omega")}), inside("one.md", "alpha"));
        QCOMPARE(refusal({pair("inner/deep.txt", "inner/d"), pair("alpha", "omega")}), inside("deep.txt", "alpha"));
        // Through a symlink that is renamed too: marks and undo would follow the path to another file afterwards.
        QVERIFY(QDir().mkdir(at("omega")));
        QVERIFY(link(at("omega"), "other"));
        QVERIFY(link(QStringLiteral("./alias"), "far"));
        QCOMPARE(refusal({pair("alias", "old"), pair("other", "alias"), pair("alias/one.md", "alias/1.md")}), inside("one.md", "alias"));
        QCOMPARE(refusal({pair("far/one.md", "far/1.md"), pair("alias", "old")}), inside("one.md", "alias"));
        QCOMPARE(refusal({pair("alpha/one.md", "far/1.md"), pair("alias", "old")}), inside("one.md", "alias"));
        // A file has one new name, however it is reached.
        QCOMPARE(refusal({pair("a", "x"), pair("a", "y"), pair("b", "a")}), QStringLiteral("a is listed twice"));
        QCOMPARE(refusal({pair("alpha/one.md", "x"), pair("alias/one.md", "y")}), QStringLiteral("one.md is listed twice"));
        QVERIFY(::link(QFile::encodeName(at("alpha/one.md")).constData(), QFile::encodeName(at("hard.md")).constData()) == 0);
        QCOMPARE(refusal({pair("alpha/one.md", "alpha/1.md"), pair("hard.md", "h.md")}), QStringLiteral("hard.md is the same file as one.md"));
        QVERIFY(QFile::remove(at("hard.md")));
        // Names that can't be one.
        QCOMPARE(refusal({pair("a", "..")}), QStringLiteral(".. is not a usable name"));
        QCOMPARE(refusal({{at("a"), at("n") + QChar(0) + u'c'}}), QStringLiteral("n?c is not a usable name"));
        QCOMPARE(refusal({{at("a"), QStringLiteral(":a")}}), QStringLiteral(":a is not a usable path"));
        QCOMPARE(refusal({{at("a"), at("x") + u'/'}}), at("x") + QStringLiteral("/ is not a usable path"));

        // Renaming the symlink itself moves nothing else.
        QStringList errors;
        const QList<QPair<QString, QString>> swap = {pair("alpha/one.md", "alpha/inner"), pair("alias/inner", "alias/one.md")};
        QCOMPARE(renameAll(swap, &errors), swap);
        const QList<QPair<QString, QString>> back = {pair("alias/one.md", "alias/inner"), pair("alpha/inner", "alpha/one.md")};
        QCOMPARE(renameAll(back, &errors), back);
        const QList<QPair<QString, QString>> beside = {pair("far/one.md", "far/1.md"), pair("other", "old")};
        QCOMPARE(renameAll(beside, &errors), beside);
        QCOMPARE(readAll(at("alpha/1.md")), QStringLiteral("# One\n"));
        QVERIFY(QFileInfo(at("old")).isSymLink());
        // Another way to say the same name, and a folder that keeps its name.
        QCOMPARE(renameAll({pair("alpha/1.md", "alias/1.md")}, &errors), (QList<QPair<QString, QString>>{}));
        const QList<QPair<QString, QString>> kept = {pair("alpha", "alpha"), pair("alpha/1.md", "alpha/one.md")};
        QCOMPARE(renameAll(kept, &errors), kept.mid(1));
        QCOMPARE(errors, QStringList{});
        QVERIFY2(!treeNames(base).join(u' ').contains(QStringLiteral("scout-rename")), qPrintable(treeNames(base).join(u' ')));
    }

    void renameAllHidesOneNameAtATimeAtMost() {
        const QString base = makeTree();
        const QString folder = base + QStringLiteral("/beta");
        const auto path = [&](int i) { return folder + QStringLiteral("/%1").arg(i, 2, 10, QLatin1Char('0')); };
        for (int i = 0; i < 30; ++i)
            writeFile(path(i), QByteArray::number(i));
        int hidden = 0, most = 0;
        renameFault = [&](const QString &from, const QString &to) {
            hidden += int(to.contains(QStringLiteral(".scout-rename-"))) - int(from.contains(QStringLiteral(".scout-rename-")));
            most = std::max(most, hidden);
            return 0;
        };
        const auto unhook = qScopeGuard([] { renameFault = nullptr; });
        // The most names hidden at once, or -1 if something went wrong.
        const auto run = [&](const QList<QPair<QString, QString>> &renames) {
            hidden = most = 0;
            QStringList errors;
            const auto done = renameAll(renames, &errors);
            return errors.isEmpty() && done == renames ? most : -1;
        };
        // Everything moves up by one: a free name is always found at the end.
        QList<QPair<QString, QString>> up, round, pairs;
        for (int i = 0; i < 30; ++i)
            up.append({path(i), path(i + 1)});
        QCOMPARE(run(up), 0);
        QCOMPARE(readAll(path(1)), QStringLiteral("0"));
        QCOMPARE(readAll(path(30)), QStringLiteral("29"));
        // One long circle, and many short ones.
        for (int i = 1; i <= 30; ++i) {
            round.append({path(i), path(i % 30 + 1)});
            pairs.append({path(i), path(((i - 1) ^ 1) + 1)});
        }
        QCOMPARE(run(round), 1);
        QCOMPARE(readAll(path(1)), QStringLiteral("29"));
        QCOMPARE(readAll(path(2)), QStringLiteral("0"));
        QCOMPARE(run(pairs), 1);
        QCOMPARE(readAll(path(1)), QStringLiteral("0"));
        QCOMPARE(readAll(path(2)), QStringLiteral("29"));
        QCOMPARE(QDir(folder).entryList(QDir::AllEntries | QDir::Hidden | QDir::System | QDir::NoDotAndDotDot).size(), 30);

        // A swap and a circle of three.
        const QString a = base + QStringLiteral("/a"), b = base + QStringLiteral("/b"), c = base + QStringLiteral("/c");
        writeFile(a, "A");
        writeFile(b, "B");
        writeFile(c, "C");
        QCOMPARE(run({{a, b}, {b, a}}), 1);
        QCOMPARE(readAll(a) + readAll(b), QStringLiteral("BA"));
        QCOMPARE(run({{a, b}, {b, c}, {c, a}}), 1);
        QCOMPARE(readAll(a) + readAll(b) + readAll(c), QStringLiteral("CBA"));

        // The longest names fit a hidden name too, without half a character.
        const char32_t smiley = 0x1F600;
        const QString longest[] = {QString(255, u'x'), QString(127, QChar(0xfc)),
                                   u'a' + QString::fromUcs4(&smiley, 1).repeated(63)};
        for (const QString &name : longest)
            writeFile(folder + u'/' + name, name.toUtf8());
        const QString x = folder + u'/' + longest[0], u = folder + u'/' + longest[1], s = folder + u'/' + longest[2];
        QCOMPARE(run({{x, u}, {u, s}, {s, x}}), 1);
        QCOMPARE(readAll(u), longest[0]);
        QCOMPARE(readAll(x), longest[2]);
        QVERIFY(!treeNames(base).join(u' ').contains(QStringLiteral("scout-rename")));
    }

    void failedRenamesArePutBack() {
        const QString base = makeTree();
        const QString folder = base + QStringLiteral("/beta");
        const auto at = [&](const char *name) { return folder + u'/' + QLatin1String(name); };
        const auto pair = [&](const char *from, const char *to) { return QPair<QString, QString>(at(from), at(to)); };
        const char *names[] = {"one", "two", "three", "four"};
        for (const char *name : names)
            writeFile(at(name), name);
        const QStringList before = treeNames(base);
        const auto intact = [&] {
            for (const char *name : names)
                if (readAll(at(name)) != QLatin1String(name))
                    return false;
            return treeNames(base) == before;
        };
        const auto unhook = qScopeGuard([] { renameFault = nullptr; });

        // By the time the last one fails, two has given its name to one.
        renameFault = [](const QString &, const QString &to) { return to.endsWith(QLatin1String("/fail")) ? EACCES : 0; };
        QStringList errors;
        auto done = renameAll({pair("one", "two"), pair("two", "five"), pair("three", "six"), pair("four", "fail")}, &errors);
        QCOMPARE(done.size(), 0);
        QCOMPARE(errors, QStringList{QStringLiteral("four → fail: Permission denied")});
        QVERIFY2(intact(), qPrintable(treeNames(base).join(u' ')));

        // A circle needs a hidden name, and that can't be had.
        renameFault = [](const QString &, const QString &to) { return to.contains(QLatin1String(".scout-rename-")) ? EACCES : 0; };
        errors.clear();
        done = renameAll({pair("one", "two"), pair("two", "one"), pair("three", "3")}, &errors);
        QCOMPARE(done.size(), 0);
        QCOMPARE(errors, QStringList{QStringLiteral("one: Permission denied")});
        QVERIFY2(intact(), qPrintable(treeNames(base).join(u' ')));

        // Another program replaces one while two is being renamed. Their file is left alone.
        renameFault = [&](const QString &, const QString &to) {
            if (to == at("five")) {
                writeFile(at("theirs"), "theirs");
                syscall(SYS_renameat2, AT_FDCWD, QFile::encodeName(at("one")).constData(), AT_FDCWD, QFile::encodeName(at("one-kept")).constData(), 0);
                syscall(SYS_renameat2, AT_FDCWD, QFile::encodeName(at("theirs")).constData(), AT_FDCWD, QFile::encodeName(at("one")).constData(), 0);
            }
            return 0;
        };
        errors.clear();
        done = renameAll({pair("one", "two"), pair("two", "five")}, &errors);
        QCOMPARE(done.size(), 0);
        QCOMPARE(errors, QStringList{QStringLiteral("one has changed since")});
        QCOMPARE(readAll(at("one")), QStringLiteral("theirs"));
        QCOMPARE(readAll(at("one-kept")), QStringLiteral("one"));
        QCOMPARE(readAll(at("two")), QStringLiteral("two"));
        QVERIFY(!QFileInfo::exists(at("five")));

        // Another program moves two away from its new name before a later rename fails. What is there now
        // isn't two, so marks and undo must not adopt it.
        renameFault = nullptr;
        QVERIFY(QFile::remove(at("one")));
        QVERIFY(QFile::rename(at("one-kept"), at("one")));
        renameFault = [&](const QString &, const QString &to) {
            if (!to.endsWith(QLatin1String("/fail")))
                return 0;
            syscall(SYS_renameat2, AT_FDCWD, QFile::encodeName(at("five")).constData(), AT_FDCWD, QFile::encodeName(at("two-kept")).constData(), 0);
            writeFile(at("five"), "theirs");
            return EACCES;
        };
        errors.clear();
        done = renameAll({pair("one", "two"), pair("two", "five"), pair("three", "fail")}, &errors);
        QCOMPARE(done.size(), 0);
        QCOMPARE(errors, (QStringList{QStringLiteral("three → fail: Permission denied"),
                                      QStringLiteral("recovery needed: %1 was moved to %2 and has changed there since").arg(at("two"), at("five"))}));
        QCOMPARE(readAll(at("one")), QStringLiteral("one"));
        QCOMPARE(readAll(at("two-kept")), QStringLiteral("two"));
        QCOMPARE(readAll(at("five")), QStringLiteral("theirs"));
        QCOMPARE(readAll(at("three")), QStringLiteral("three"));
    }

    void renamesThatCannotBePutBackAreFollowed() {
        const QString base = makeTree();
        const QString a = base + QStringLiteral("/a"), b = base + QStringLiteral("/b");
        writeFile(a, "A");
        writeFile(b, "B");
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        w.marks()->add({a, b});
        // Every rename from a hidden name fails: the swap gets halfway, and a can't come back.
        renameFault = [](const QString &from, const QString &) { return from.contains(QLatin1String(".scout-rename-")) ? EACCES : 0; };
        auto unhook = qScopeGuard([] { renameFault = nullptr; });
        QVERIFY(!w.applyRenames({{a, b}, {b, a}}));
        renameFault = nullptr;
        const QStringList hidden = QDir(base).entryList({QStringLiteral(".a.scout-rename-*")}, QDir::AllEntries | QDir::Hidden | QDir::System);
        QCOMPARE(hidden.size(), 1);
        const QString stranded = base + u'/' + hidden.first();
        QCOMPARE(readAll(stranded), QStringLiteral("A"));
        QCOMPARE(readAll(b), QStringLiteral("B"));
        QVERIFY(!QFileInfo::exists(a));
        // The error says where it is, and the marks and undo follow it there.
        QVERIFY(w.failureCard()->isVisible());
        const QString where = QStringLiteral("recovery needed: %1 is now at %2").arg(a, stranded);
        QVERIFY2(w.failureCard()->lines().join(u'\n').contains(where), qPrintable(w.failureCard()->lines().join(u'\n')));
        QVERIFY(w.marks()->contains(stranded));
        QVERIFY(w.marks()->contains(b));
        QVERIFY(!w.marks()->contains(a));
        QCOMPARE(w.undoDepth(), 1);
        w.runCommandLine(QStringLiteral("undo"));
        QCOMPARE(readAll(a), QStringLiteral("A"));
        QCOMPARE(readAll(b), QStringLiteral("B"));
        QVERIFY(w.marks()->contains(a));
        QVERIFY2(!treeNames(base).join(u' ').contains(QStringLiteral("scout-rename")), qPrintable(treeNames(base).join(u' ')));
    }

    void aFailedRollbackShowsTheStartOfItsListAndLogsAllOfIt() {
        const QString log = m_root.path() + QStringLiteral("/log-stranded/scout.log");
        QVERIFY(logging::open(log));
        const auto closeLog = qScopeGuard([] { logging::close(); });
        const QString base = makeTree() + QStringLiteral("/many");
        QList<QPair<QString, QString>> renames;
        QStringList stranded;
        for (int i = 1; i <= 9; ++i) {
            const QString from = base + QStringLiteral("/f%1").arg(i), to = base + QStringLiteral("/g%1").arg(i);
            writeFile(from);
            renames.append({from, to});
            stranded << QStringLiteral("recovery needed: %1 is now at %2").arg(from, to);
        }
        writeFile(base + QStringLiteral("/last"));
        renames.append({base + QStringLiteral("/last"), base + QStringLiteral("/fail")});
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        // The last rename fails, and so does putting back each one before it.
        renameFault = [](const QString &from, const QString &to) {
            return to.endsWith(QLatin1String("/fail")) || QFileInfo(from).fileName().startsWith(u'g') ? EACCES : 0;
        };
        auto unhook = qScopeGuard([] { renameFault = nullptr; });
        QVERIFY(!w.applyRenames(renames));
        renameFault = nullptr;
        // The card shows the start of the list, and says where all of it is.
        FailureCard *card = w.failureCard();
        QVERIFY(card->isVisible());
        QCOMPARE(card->lines(), stranded.mid(0, 6));
        QCOMPARE(card->meta(), QStringLiteral("9 files, all listed in scout.log"));
        const QString logged = readAll(log);
        for (const QString &line : std::as_const(stranded))
            QVERIFY2(logged.contains(line), qPrintable(line));
        // Two lines fit, until the card is too short for them.
        FailureCard two;
        two.setContent(QStringLiteral("rename failed"), QStringLiteral("2 files"), stranded.mid(0, 2).join(u'\n'),
                       FailureCard::Keep::First, QStringLiteral("2 files, all listed in scout.log"));
        QCOMPARE(two.lines(), stranded.mid(0, 2));
        two.resize(two.preferredSize(520, 2000));
        QCOMPARE(two.meta(), QStringLiteral("2 files"));
        two.resize(two.preferredSize(520, two.height() - 1));
        QCOMPARE(two.meta(), QStringLiteral("2 files, all listed in scout.log"));
        two.grab();
    }

    // A full disk may be why the rollback failed, and then the log can't take
    // the list either. The card doesn't send anyone to look for it there.
    void aFailedRollbackPointsToTheLogOnlyIfItsListGotThere() {
        if (!QFileInfo::exists(QStringLiteral("/dev/full")))
            QSKIP("needs /dev/full");
        // Every write to it fails, as on a full disk.
        const QString log = m_root.path() + QStringLiteral("/log-full/scout.log");
        QVERIFY(QDir().mkpath(QFileInfo(log).absolutePath()));
        QVERIFY(QFile::link(QStringLiteral("/dev/full"), log));
        QVERIFY(logging::open(log));
        const auto closeLog = qScopeGuard([] { logging::close(); });
        QVERIFY(!logging::error(QStringLiteral("nowhere to go")));
        const QString base = makeTree() + QStringLiteral("/many");
        QList<QPair<QString, QString>> renames;
        QStringList stranded;
        for (int i = 1; i <= 9; ++i) {
            const QString from = base + QStringLiteral("/f%1").arg(i), to = base + QStringLiteral("/g%1").arg(i);
            writeFile(from);
            renames.append({from, to});
            stranded << QStringLiteral("recovery needed: %1 is now at %2").arg(from, to);
        }
        writeFile(base + QStringLiteral("/last"));
        renames.append({base + QStringLiteral("/last"), base + QStringLiteral("/fail")});
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        renameFault = [](const QString &from, const QString &to) {
            return to.endsWith(QLatin1String("/fail")) || QFileInfo(from).fileName().startsWith(u'g') ? EACCES : 0;
        };
        auto unhook = qScopeGuard([] { renameFault = nullptr; });
        QVERIFY(!w.applyRenames(renames));
        renameFault = nullptr;
        FailureCard *card = w.failureCard();
        QVERIFY(card->isVisible());
        QCOMPARE(card->lines(), stranded.mid(0, 6));
        QCOMPARE(card->meta(), QStringLiteral("9 files"));
        // A log that takes lines says so.
        QVERIFY(logging::open(m_root.path() + QStringLiteral("/log-full/working.log")));
        QVERIFY(logging::error(QStringLiteral("written")));
    }

    void bulkRenameRefusesUnsafeEdits() {
        const QString base = makeTree();
        writeFile(base + QStringLiteral("/src/file"), "F");
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        const QStringList before = treeNames(base);
        // Marks in two folders: src, and a file inside it.
        w.marks()->add({base + QStringLiteral("/src"), base + QStringLiteral("/src/file")});
        w.bulkRenameWith([&](const QStringList &lines) {
            QStringList out;
            for (const QString &l : lines)
                out << (l == QLatin1String("src") ? QStringLiteral("moved") : l == base + QStringLiteral("/src/file") ? base + QStringLiteral("/src/new") : l);
            return out;
        });
        const bool asked = w.prompt()->isOpen();
        if (asked)
            keys(w, QStringLiteral("y"));
        QCOMPARE(treeNames(base), before);
        QVERIFY(!asked);
        QVERIFY2(w.statusBar()->message().contains(QStringLiteral("file is inside src")), qPrintable(w.statusBar()->message()));

        // A NUL would cut the name short.
        w.marks()->clear();
        w.bulkRenameWith([](const QStringList &lines) {
            QStringList out = lines;
            for (QString &l : out)
                if (l == QLatin1String("notes.md"))
                    l = QStringLiteral("n") + QChar(0) + QStringLiteral("c");
            return out;
        });
        QVERIFY(!w.prompt()->isOpen());
        QVERIFY2(w.statusBar()->message().contains(QStringLiteral("is not a usable name; nothing renamed")), qPrintable(w.statusBar()->message()));
        QCOMPARE(treeNames(base), before);

        // A file that another program replaces after the confirmation is left alone.
        w.bulkRenameWith([](const QStringList &lines) {
            QStringList out = lines;
            for (QString &l : out)
                if (l == QLatin1String("notes.md"))
                    l = QStringLiteral("notes2.md");
            return out;
        });
        QVERIFY(w.prompt()->isOpen());
        writeFile(base + QStringLiteral("/theirs"), "theirs");
        QVERIFY(::rename(QFile::encodeName(base + QStringLiteral("/theirs")).constData(), QFile::encodeName(base + QStringLiteral("/notes.md")).constData()) == 0);
        keys(w, QStringLiteral("y"));
        QTRY_VERIFY(!w.prompt()->isOpen());
        QVERIFY(!QFileInfo::exists(base + QStringLiteral("/notes2.md")));
        QCOMPARE(readAll(base + QStringLiteral("/notes.md")), QStringLiteral("theirs"));
        QVERIFY2(w.statusBar()->message().contains(QStringLiteral("notes.md has changed since")), qPrintable(w.statusBar()->message()));
        QCOMPARE(w.undoDepth(), 0);
    }

    void bulkRenameKeepsNamesStartingWithAColon() {
        const QString base = makeTree();
        writeFile(base + QStringLiteral("/:foo"), "foo");
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        // QDir::filePath takes ":foo" for a Qt resource, which made an untouched line look renamed.
        w.bulkRenameWith([](const QStringList &lines) {
            QStringList out = lines;
            for (QString &l : out)
                if (l == QLatin1String("notes.md"))
                    l = QStringLiteral(":bar");
            return out;
        });
        QVERIFY(w.prompt()->isOpen());
        QCOMPARE(w.picker()->items().size(), 1);
        keys(w, QStringLiteral("y"));
        QTRY_VERIFY(QFileInfo::exists(base + QStringLiteral("/:bar")));
        QCOMPARE(readAll(base + QStringLiteral("/:foo")), QStringLiteral("foo"));
        QVERIFY(!QFileInfo::exists(base + QStringLiteral("/notes.md")));
    }

    void bulkRenameThroughEditor() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        w.bulkRenameWith([](const QStringList &lines) {
            QStringList out = lines;
            for (QString &l : out)
                if (l == QLatin1String("file2.txt"))
                    l = QStringLiteral("file10.txt");
                else if (l == QLatin1String("file10.txt"))
                    l = QStringLiteral("file2.txt");
                else if (l == QLatin1String("notes.md"))
                    l = QStringLiteral("NOTES.md");
            return out;
        });
        QVERIFY(w.prompt()->isOpen());
        QCOMPARE(w.picker()->items().size(), 3);
        keys(w, QStringLiteral("y"));
        QTRY_VERIFY(QFile::exists(base + QStringLiteral("/NOTES.md")));
        QFile ten(base + QStringLiteral("/file10.txt"));
        QVERIFY(ten.open(QIODevice::ReadOnly));
        QCOMPARE(ten.size(), QFileInfo(base + QStringLiteral("/file2.txt")).size());
        QCOMPARE(w.undoDepth(), 1);
        w.runCommandLine(QStringLiteral("undo"));
        QVERIFY(QFile::exists(base + QStringLiteral("/notes.md")));
        QVERIFY(!QFile::exists(base + QStringLiteral("/NOTES.md")));

        // Wrong line counts and slashes rename nothing.
        w.bulkRenameWith([](const QStringList &lines) { return lines.mid(1); });
        QVERIFY(!w.prompt()->isOpen());
        w.bulkRenameWith([](const QStringList &lines) {
            QStringList out = lines;
            out.last() = QStringLiteral("x/y");
            return out;
        });
        QVERIFY(!w.prompt()->isOpen());
        QVERIFY(QFile::exists(base + QStringLiteral("/notes.md")));
    }

    void bulkRenameRunsEditorInTerminal() {
        const QString base = makeTree();
        // A stand-in terminal that runs its -e command line directly.
        const QString term = m_root.path() + QStringLiteral("/fake-term");
        writeFile(term, "#!/bin/sh\n[ \"$1\" = -e ] && shift\nexec \"$@\"\n");
        QVERIFY(chmod(QFile::encodeName(term).constData(), 0755) == 0);
        qputenv("TERMINAL", term.toLocal8Bit());
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        w.runCommandLine(QStringLiteral("set editor sed -i s/file/doc/"));
        w.runCommandLine(QStringLiteral("bulk-rename"));
        QTRY_VERIFY_WITH_TIMEOUT(w.prompt()->isOpen(), 10000);
        QCOMPARE(w.picker()->items().size(), 2);
        keys(w, QStringLiteral("y"));
        QTRY_VERIFY(QFile::exists(base + QStringLiteral("/doc2.txt")));
        QVERIFY(QFile::exists(base + QStringLiteral("/doc10.txt")));
        QVERIFY(!QFile::exists(base + QStringLiteral("/file2.txt")));

        // A failing editor renames nothing.
        w.runCommandLine(QStringLiteral("set editor false"));
        w.runCommandLine(QStringLiteral("bulk-rename"));
        QTRY_VERIFY_WITH_TIMEOUT(w.statusBar()->message().contains(QStringLiteral("status 1")), 10000);
        QVERIFY(!w.prompt()->isOpen());
        qunsetenv("TERMINAL");
    }

    void crossDeviceMoveKeepsLateArrivals() {
        struct stat shm {}, root {};
        if (stat("/dev/shm", &shm) != 0 || stat(QFile::encodeName(m_root.path()).constData(), &root) != 0 ||
            shm.st_dev == root.st_dev || access("/dev/shm", W_OK) != 0)
            QSKIP("needs /dev/shm on a separate, writable filesystem");
        struct statvfs vfs {};
        if (statvfs("/dev/shm", &vfs) != 0 || quint64(vfs.f_bavail) * vfs.f_frsize < (256ull << 20))
            QSKIP("needs 256 MiB free in /dev/shm");
        QTemporaryDir other(QStringLiteral("/dev/shm/scout-test-XXXXXX"));
        QVERIFY(other.isValid());
        const QByteArray chunk(4 << 20, 'x');
        for (int i = 0; i < 32; ++i)
            writeFile(other.path() + QStringLiteral("/pkg/f%1.bin").arg(i), chunk);
        QVERIFY(QDir().mkpath(other.path() + QStringLiteral("/pkg/dir")));
        const QString base = makeTree();
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *move = tasks.start(Task::Move, {other.path() + QStringLiteral("/pkg")}, base + QStringLiteral("/beta"));
        // Add a file to the source while the copy is under way.
        bool added = false;
        QElapsedTimer clock;
        clock.start();
        while (!added && finished.isEmpty() && clock.elapsed() < 10000) {
            const QStringList staging = QDir(base + QStringLiteral("/beta"))
                                            .entryList({QStringLiteral(".pkg.scout-partial-*")}, QDir::AllEntries | QDir::Hidden);
            if (!staging.isEmpty()) {
                writeFile(other.path() + QStringLiteral("/pkg/late.txt"), "late\n");
                // A folder replaced by a new one, which may reuse the old inode number.
                QVERIFY(QDir().rmdir(other.path() + QStringLiteral("/pkg/dir")));
                writeFile(other.path() + QStringLiteral("/pkg/dir/marker"), "new\n");
                added = true;
            }
            QCoreApplication::processEvents(QEventLoop::AllEvents, 1);
        }
        if (!added)
            QSKIP("the copy finished before the test could add a file");
        QTRY_COMPARE_WITH_TIMEOUT(finished.size(), 1, 20000);
        QVERIFY(QFile::exists(other.path() + QStringLiteral("/pkg/late.txt")));
        QVERIFY(QFile::exists(other.path() + QStringLiteral("/pkg/dir/marker")) ||
                QFile::exists(base + QStringLiteral("/beta/pkg/dir/marker")));
        const QStringList errors = move->progress().errors;
        if (!QFileInfo::exists(base + QStringLiteral("/beta/pkg"))) {
            // The copy reached "dir" in the instant it didn't exist and gave up:
            // the source must be whole and no partial copy left behind.
            QVERIFY2(errors.join(u';').contains(QStringLiteral("/pkg/dir")), qPrintable(errors.join(u';')));
            for (int i = 0; i < 32; ++i)
                QVERIFY(QFile::exists(other.path() + QStringLiteral("/pkg/f%1.bin").arg(i)));
            QCOMPARE(QDir(base + QStringLiteral("/beta")).entryList(QDir::AllEntries | QDir::NoDotAndDotDot | QDir::Hidden),
                     QStringList());
            return;
        }
        QVERIFY2(!QFile::exists(other.path() + QStringLiteral("/pkg/f0.bin")), qPrintable(errors.join(u';')));
        QVERIFY(QFile::exists(base + QStringLiteral("/beta/pkg/f31.bin")));
    }

    void undoLeavesReplacedFilesAlone() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        w.tasks()->start(Task::Copy, {base + QStringLiteral("/notes.md")}, base + QStringLiteral("/beta"));
        QTRY_COMPARE(w.undoDepth(), 1);
        QVERIFY(QFile::remove(base + QStringLiteral("/beta/notes.md")));
        writeFile(base + QStringLiteral("/beta/notes.md"), "someone else's file\n");
        w.runCommandLine(QStringLiteral("undo"));
        QVERIFY(w.statusBar()->message().contains(QStringLiteral("replaced")));
        QCOMPARE(w.tasks()->activeCount(), 0);
        QVERIFY(QFile::exists(base + QStringLiteral("/beta/notes.md")));

        // A renamed file that was renamed again by someone else stays put.
        w.cd(base + QStringLiteral("/file2.txt"));
        QTRY_COMPARE(currentName(w), QStringLiteral("file2.txt"));
        w.runCommandLine(QStringLiteral("rename two.txt"));
        QVERIFY(QFile::rename(base + QStringLiteral("/two.txt"), base + QStringLiteral("/elsewhere.txt")));
        writeFile(base + QStringLiteral("/two.txt"), "new\n");
        w.runCommandLine(QStringLiteral("undo"));
        QVERIFY(!QFile::exists(base + QStringLiteral("/file2.txt")));
        QVERIFY(QFile::exists(base + QStringLiteral("/two.txt")));
    }

    // Another program replaces the second file while undo moves the first back.
    void undoOfAMoveLeavesWhatIsReplacedMeanwhileAlone() {
        struct stat shm {}, root {};
        const bool otherDisk = stat("/dev/shm", &shm) == 0 && stat(QFile::encodeName(m_root.path()).constData(), &root) == 0 &&
                               shm.st_dev != root.st_dev && access("/dev/shm", W_OK) == 0;
        QTemporaryDir other(QStringLiteral("/dev/shm/scout-test-XXXXXX"));
        for (const bool acrossDisks : {false, true}) {
            if (acrossDisks && (!otherDisk || !other.isValid()))
                QSKIP("checked on one disk; across disks needs /dev/shm on a separate, writable filesystem");
            const QString base = makeTree(), beta = base + QStringLiteral("/beta");
            const QString from = acrossDisks ? other.path() : base, theirs = base + QStringLiteral("/theirs.txt");
            writeFile(from + QStringLiteral("/first.txt"), "first\n");
            writeFile(from + QStringLiteral("/second.txt"), "second\n");
            writeFile(theirs, "theirs\n");
            // The hook's captures outlive the window, whose tasks may still run.
            const QByteArray firstBack = QFile::encodeName(from + QStringLiteral("/first.txt"));
            const QByteArray swapFrom = QFile::encodeName(theirs), swapTo = QFile::encodeName(beta + QStringLiteral("/second.txt"));
            std::atomic_bool swapped = false;
            const auto reset = qScopeGuard([] { renameHook = {}; });
            MainWindow w(base, false);
            w.show();
            QTRY_VERIFY(w.isIdle());
            QSignalSpy finished(w.tasks(), &TaskManager::taskFinished);
            w.tasks()->start(Task::Move, {from + QStringLiteral("/first.txt"), from + QStringLiteral("/second.txt")}, beta);
            QTRY_COMPARE(w.undoDepth(), 1);
            renameHook = [&](const char *to) {
                if (firstBack == to && !swapped.exchange(true))
                    syscall(SYS_renameat2, AT_FDCWD, swapFrom.constData(), AT_FDCWD, swapTo.constData(), 0);
            };
            w.runCommandLine(QStringLiteral("undo"));
            QTRY_COMPARE(finished.size(), 2);
            renameHook = {};
            QVERIFY(swapped);
            const Task *undo = finished.last().first().value<Task *>();
            QCOMPARE(undo->progress().errors, QStringList{beta + QStringLiteral("/second.txt: changed since, so it was left alone")});
            QCOMPARE(undo->progress().state, Task::Failed);
            QCOMPARE(readBytes(from + QStringLiteral("/first.txt")), QByteArray("first\n"));
            QVERIFY(!QFileInfo::exists(beta + QStringLiteral("/first.txt")));
            QCOMPARE(readBytes(beta + QStringLiteral("/second.txt")), QByteArray("theirs\n"));
            QVERIFY(!QFileInfo::exists(from + QStringLiteral("/second.txt")));
            if (!acrossDisks)
                continue;

            // Replaced while it is being copied back, it stays where it is.
            writeFile(from + QStringLiteral("/third.txt"), "third\n");
            writeFile(theirs, "theirs\n");
            w.tasks()->start(Task::Move, {from + QStringLiteral("/third.txt")}, beta);
            QTRY_COMPARE(finished.size(), 3);
            QTRY_COMPARE(w.undoDepth(), 1);
            const auto open = qScopeGuard([] { copyGate.closed = false; });
            copyGate.closed = true;
            w.runCommandLine(QStringLiteral("undo"));
            QTRY_COMPARE(copyGate.waiting.load(), 1);
            QCOMPARE(rename(QFile::encodeName(theirs).constData(), QFile::encodeName(beta + QStringLiteral("/third.txt")).constData()), 0);
            copyGate.closed = false;
            QTRY_COMPARE(finished.size(), 4);
            const Task *across = finished.last().first().value<Task *>();
            QVERIFY2(across->progress().errors.value(0).startsWith(beta + QStringLiteral("/third.txt: ")),
                     qPrintable(across->progress().errors.join(u';')));
            QCOMPARE(across->progress().state, Task::Failed);
            QCOMPARE(readBytes(beta + QStringLiteral("/third.txt")), QByteArray("theirs\n"));
            QCOMPARE(readBytes(from + QStringLiteral("/third.txt")), QByteArray("third\n"));

            // A folder replaced while undo measures it, before copying it back, stays too.
            writeFile(from + QStringLiteral("/stalled/ours.txt"), "ours\n");
            writeFile(base + QStringLiteral("/theirs-folder/theirs.txt"), "theirs\n");
            w.tasks()->start(Task::Move, {from + QStringLiteral("/stalled")}, beta);
            QTRY_COMPARE(finished.size(), 5);
            QTRY_COMPARE(w.undoDepth(), 1);
            const auto reopen = qScopeGuard([] { lookupGate.closed = false; });
            lookupGate.closed = true;
            w.runCommandLine(QStringLiteral("undo"));
            QTRY_COMPARE(lookupGate.waiting.load(), 1);
            const QByteArray folder = QFile::encodeName(beta + QStringLiteral("/stalled"));
            QCOMPARE(rename(folder.constData(), QFile::encodeName(base + QStringLiteral("/ours-folder")).constData()), 0);
            QCOMPARE(rename(QFile::encodeName(base + QStringLiteral("/theirs-folder")).constData(), folder.constData()), 0);
            lookupGate.closed = false;
            QTRY_COMPARE(finished.size(), 6);
            const Task *measured = finished.last().first().value<Task *>();
            QCOMPARE(measured->progress().errors, QStringList{beta + QStringLiteral("/stalled: changed since, so it was left alone")});
            QCOMPARE(readBytes(beta + QStringLiteral("/stalled/theirs.txt")), QByteArray("theirs\n"));
            QVERIFY(!QFileInfo::exists(from + QStringLiteral("/stalled")));
        }
    }

    // Another program replaces the second copy while undo trashes the first.
    void undoOfACopyLeavesWhatIsReplacedMeanwhileAlone() {
        const QString base = makeTree(), beta = base + QStringLiteral("/beta"), theirs = base + QStringLiteral("/theirs.txt");
        writeFile(base + QStringLiteral("/copied-first.txt"), "first\n");
        writeFile(base + QStringLiteral("/copied-second.txt"), "second\n");
        writeFile(theirs, "theirs\n");
        // The hook's captures outlive the window, whose tasks may still run.
        const QByteArray trashedName = "/files/copied-first.txt";
        const QByteArray swapFrom = QFile::encodeName(theirs), swapTo = QFile::encodeName(beta + QStringLiteral("/copied-second.txt"));
        std::atomic_bool swapped = false;
        const auto reset = qScopeGuard([] { renameHook = {}; });
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        QSignalSpy finished(w.tasks(), &TaskManager::taskFinished);
        w.tasks()->start(Task::Copy, {base + QStringLiteral("/copied-first.txt"), base + QStringLiteral("/copied-second.txt")}, beta);
        QTRY_COMPARE(w.undoDepth(), 1);
        renameHook = [&](const char *to) {
            if (QByteArray(to).endsWith(trashedName) && !swapped.exchange(true))
                syscall(SYS_renameat2, AT_FDCWD, swapFrom.constData(), AT_FDCWD, swapTo.constData(), 0);
        };
        w.runCommandLine(QStringLiteral("undo"));
        QTRY_COMPARE(finished.size(), 2);
        renameHook = {};
        QVERIFY(swapped);
        const Task *undo = finished.last().first().value<Task *>();
        QCOMPARE(undo->kind(), Task::Trash);
        QCOMPARE(undo->progress().errors, QStringList{beta + QStringLiteral("/copied-second.txt: changed since, so it was left alone")});
        QCOMPARE(undo->progress().state, Task::Failed);
        QCOMPARE(undo->progress().moved.size(), 1);
        QVERIFY(!QFileInfo::exists(beta + QStringLiteral("/copied-first.txt")));
        QCOMPARE(readBytes(beta + QStringLiteral("/copied-second.txt")), QByteArray("theirs\n"));
        QCOMPARE(readBytes(base + QStringLiteral("/copied-second.txt")), QByteArray("second\n"));
    }

    void bulkRenameKeepsCarriageReturnNames() {
        const QString base = makeTree();
        writeFile(base + QStringLiteral("/odd\r"), "odd");
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        w.bulkRenameWith([](const QStringList &lines) { return lines; });
        QVERIFY(!w.prompt()->isOpen());
        QVERIFY(QFile::exists(base + QStringLiteral("/odd\r")));
        // An editor that writes CRLF adds a \r to every line, odd\r included.
        w.bulkRenameWith([](const QStringList &lines) {
            QStringList out;
            for (const QString &l : lines)
                out << l + u'\r';
            return out;
        });
        QVERIFY(!w.prompt()->isOpen());
        // ...and an edited name loses only the editor's \r.
        w.bulkRenameWith([](const QStringList &lines) {
            QStringList out;
            for (const QString &l : lines)
                out << (l == QLatin1String("notes.md") ? QStringLiteral("notes2.md") : l) + u'\r';
            return out;
        });
        QVERIFY(w.prompt()->isOpen());
        QCOMPARE(w.picker()->items().size(), 1);
        keys(w, QStringLiteral("y"));
        QTRY_VERIFY(QFile::exists(base + QStringLiteral("/notes2.md")));
        QVERIFY(QFile::exists(base + QStringLiteral("/odd\r")));
    }

    void crossDeviceMoveJudgesHardLinksByName() {
        struct stat shm {}, root {};
        if (stat("/dev/shm", &shm) != 0 || stat(QFile::encodeName(m_root.path()).constData(), &root) != 0 ||
            shm.st_dev == root.st_dev || access("/dev/shm", W_OK) != 0)
            QSKIP("needs /dev/shm on a separate, writable filesystem");
        // Two names for one file both go, and land as two copies.
        QTemporaryDir other(QStringLiteral("/dev/shm/scout-test-XXXXXX"));
        writeFile(other.path() + QStringLiteral("/pkg/a"), "same\n");
        QVERIFY(link(QFile::encodeName(other.path() + QStringLiteral("/pkg/a")).constData(),
                     QFile::encodeName(other.path() + QStringLiteral("/pkg/b")).constData()) == 0);
        const QString base = makeTree();
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *t = tasks.start(Task::Move, {other.path() + QStringLiteral("/pkg")}, base + QStringLiteral("/beta"));
        QTRY_COMPARE(finished.size(), 1);
        QCOMPARE(t->progress().state, Task::Done);
        QVERIFY(QFile::exists(base + QStringLiteral("/beta/pkg/a")));
        QVERIFY(QFile::exists(base + QStringLiteral("/beta/pkg/b")));
        QVERIFY(!QFileInfo::exists(other.path() + QStringLiteral("/pkg")));
    }

    void chooserOpenSaveAndFolders() {
        const QString base = makeTree();
        {
            ChooserRequest req;
            req.filters = {FileFilter{QStringLiteral("Markdown"), {{0u, QStringLiteral("*.md")}}},
                           FileFilter{QStringLiteral("Text"), {{1u, QStringLiteral("text/plain")}}}};
            req.currentFilter = 0;
            ChooserResult got;
            int calls = 0;
            MainWindow w(base, false);
            w.setChooser(req, [&](const ChooserResult &r) {
                got = r;
                ++calls;
            });
            w.show();
            QTRY_VERIFY(w.isIdle());
            QCOMPARE(w.currentModel()->rowOf(QStringLiteral("file2.txt")), -1);
            QVERIFY(w.currentModel()->rowOf(QStringLiteral("alpha")) >= 0);
            keys(w, QStringLiteral("G"));
            QCOMPARE(currentName(w), QStringLiteral("notes.md"));
            key(w, Qt::Key_Return);
            QCOMPARE(calls, 1);
            QVERIFY(got.accepted);
            QCOMPARE(got.paths, QStringList{base + QStringLiteral("/notes.md")});
            QCOMPARE(got.filter, 0);
            QTRY_VERIFY(!w.isVisible());
        }
        {
            ChooserRequest req;
            req.directory = true;
            ChooserResult got;
            MainWindow w(base, false);
            w.setChooser(req, [&](const ChooserResult &r) { got = r; });
            w.show();
            QTRY_VERIFY(w.isIdle());
            QCOMPARE(w.currentModel()->rowOf(QStringLiteral("notes.md")), -1);
            keys(w, QStringLiteral("l"));
            QTRY_VERIFY(w.isIdle());
            QCOMPARE(w.cwd(), base + QStringLiteral("/alpha"));
            key(w, Qt::Key_Return, Qt::ControlModifier);
            QVERIFY(got.accepted);
            QCOMPARE(got.paths, QStringList{base + QStringLiteral("/alpha")});
        }
        {
            ChooserRequest req;
            req.mode = ChooserRequest::Mode::Save;
            req.currentName = QStringLiteral("report.pdf");
            req.currentFolder = base + QStringLiteral("/beta");
            ChooserResult got;
            int calls = 0;
            MainWindow w(base, false);
            w.setChooser(req, [&](const ChooserResult &r) {
                got = r;
                ++calls;
            });
            w.show();
            QTRY_VERIFY(w.isIdle());
            QCOMPARE(w.cwd(), base + QStringLiteral("/beta"));
            QLineEdit *name = w.chooserBar()->nameEdit();
            QTRY_VERIFY(name->hasFocus());
            QCOMPARE(name->selectedText(), QStringLiteral("report"));
            // Saving over an existing file asks first.
            name->setText(QStringLiteral("../notes.md"));
            QTest::keyClick(name, Qt::Key_Return);
            QVERIFY(w.prompt()->isOpen());
            keys(w, QStringLiteral("n"));
            QCOMPARE(calls, 0);
            name->setText(QStringLiteral("fresh.txt"));
            QTest::keyClick(name, Qt::Key_Return);
            QCOMPARE(calls, 1);
            QCOMPARE(got.paths, QStringList{base + QStringLiteral("/beta/fresh.txt")});
        }
        {
            ChooserResult got;
            got.accepted = true;
            int calls = 0;
            auto *w = new MainWindow(base, false);
            w->setChooser(ChooserRequest{}, [&](const ChooserResult &r) {
                got = r;
                ++calls;
            });
            w->show();
            QTRY_VERIFY(w->isIdle());
            key(*w, Qt::Key_Escape);
            QCOMPARE(calls, 1);
            QVERIFY(!got.accepted);
            delete w;
            QCOMPARE(calls, 1);
        }
    }

    void portalOptionsAndResults() {
        service::registerTypes();
        QVariantMap options;
        options.insert(QStringLiteral("multiple"), true);
        options.insert(QStringLiteral("accept_label"), QStringLiteral("_Upload"));
        options.insert(QStringLiteral("current_folder"), QByteArray("/tmp\0", 5));
        const QList<FileFilter> filters = {FileFilter{QStringLiteral("Images"), {{1u, QStringLiteral("image/*")}}},
                                           FileFilter{QStringLiteral("All"), {{0u, QStringLiteral("*")}}}};
        options.insert(QStringLiteral("filters"), QVariant::fromValue(filters));
        options.insert(QStringLiteral("current_filter"), QVariant::fromValue(filters[1]));
        const ChooserRequest r = service::requestFromOptions(ChooserRequest::Mode::Open, QStringLiteral("Pick"), options);
        QVERIFY(r.multiple);
        QCOMPARE(r.currentFolder, QStringLiteral("/tmp"));
        QCOMPARE(r.filters.size(), 2);
        QCOMPARE(r.currentFilter, 1);
        QCOMPARE(r.acceptLabel, QStringLiteral("_Upload"));

        // Filters are identified by their whole definition, not just the label.
        QVariantMap same;
        const QList<FileFilter> twins = {FileFilter{QStringLiteral("Images"), {{0u, QStringLiteral("*.png")}}},
                                         FileFilter{QStringLiteral("Images"), {{0u, QStringLiteral("*.jpg")}}}};
        same.insert(QStringLiteral("filters"), QVariant::fromValue(twins));
        same.insert(QStringLiteral("current_filter"), QVariant::fromValue(twins[0]));
        QCOMPARE(service::requestFromOptions(ChooserRequest::Mode::Open, {}, same).currentFilter, 0);

        FileEntry png;
        png.name = QStringLiteral("cat.PNG");
        QVERIFY(r.filters[0].accepts(png));
        FileEntry txt;
        txt.name = QStringLiteral("notes.txt");
        QVERIFY(!r.filters[0].accepts(txt));

        ChooserResult result;
        result.accepted = true;
        result.paths = {QStringLiteral("/tmp/a b.png")};
        result.filter = 0;
        const QVariantMap out = service::resultsFromChooser(r, result);
        QCOMPARE(out.value(QStringLiteral("uris")).toStringList(), QStringList{QStringLiteral("file:///tmp/a%20b.png")});
        QVERIFY(out.contains(QStringLiteral("current_filter")));
        QVERIFY(service::resultsFromChooser(r, ChooserResult{}).isEmpty());
    }

    void goKeysAndRemovedBindings() {
        const QString downloads = m_root.path() + QStringLiteral("/my downloads");
        QVERIFY(QDir().mkpath(downloads));
        writeFile(qEnvironmentVariable("XDG_CONFIG_HOME") + QStringLiteral("/user-dirs.dirs"),
                  "XDG_DOWNLOAD_DIR=\"" + downloads.toUtf8() + "\"\n");
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        keys(w, QStringLiteral("gd"));
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(w.cwd(), downloads);

        for (const char *gone : {"!", "gT", "gD", "gv", "gM", "gm"}) {
            const QStringList seq = KeyMap::parseSequence(QLatin1String(gone));
            const QList<Binding> all = w.keymap()->bindings();
            QVERIFY2(std::none_of(all.begin(), all.end(), [&](const Binding &b) { return b.keys == seq; }), gone);
        }
        QVERIFY(!w.runCommandLine(QStringLiteral("shell true")));

        w.runCommandLine(QStringLiteral("cd ") + base);
        w.runCommandLine(QStringLiteral("new-tab ") + base + QStringLiteral("/alpha"));
        w.runCommandLine(QStringLiteral("new-tab ") + base + QStringLiteral("/beta"));
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(w.currentTab(), 2);
        keys(w, QStringLiteral("gp"));
        QCOMPARE(w.currentTab(), 1);
        keys(w, QStringLiteral("gp"));
        QCOMPARE(w.currentTab(), 0);
        QTRY_VERIFY(w.isIdle());
        QCOMPARE(w.cwd(), base);

        const double size = Theme::instance().font().pointSizeF();
        key(w, Qt::Key_Equal, Qt::ControlModifier);
        key(w, Qt::Key_Equal, Qt::ControlModifier);
        QCOMPARE(Theme::instance().font().pointSizeF(), size + 2);
        key(w, Qt::Key_0, Qt::ControlModifier);
        QCOMPARE(Theme::instance().font().pointSizeF(), Theme::instance().defaultFontSize());
        QFile::remove(qEnvironmentVariable("XDG_CONFIG_HOME") + QStringLiteral("/user-dirs.dirs"));
    }

    void zoomIsRememberedAndReset() {
        Theme &theme = Theme::instance();
        const double systemSize = theme.defaultFontSize();
        theme.resetZoom();
        QVERIFY(!state::fontSize());
        const QString conf = qEnvironmentVariable("XDG_CONFIG_HOME") + QStringLiteral("/scout/scout.conf");
        writeFile(conf, "set font-size 9\n");
        const QString base = makeTree();
        {
            MainWindow w(base, true);
            QCOMPARE(theme.font().pointSizeF(), 9.0);
            w.runCommandLine(QStringLiteral("zoom-in"));
            w.runCommandLine(QStringLiteral("zoom-in"));
            QCOMPARE(theme.font().pointSizeF(), 11.0);
            QCOMPARE(state::fontSize(), std::optional<double>(11.0));
        }
        // The next start: the remembered size beats the config's default.
        theme.setFontSize(systemSize);
        theme.restoreZoom();
        {
            MainWindow w(base, true);
            QCOMPARE(theme.font().pointSizeF(), 11.0);
            QCOMPARE(theme.defaultFontSize(), 9.0);
            key(w, Qt::Key_0, Qt::ControlModifier);
            QCOMPARE(theme.font().pointSizeF(), 9.0);
            QVERIFY(!state::fontSize());
            // Typing `set font-size` replaces a remembered zoom.
            w.runCommandLine(QStringLiteral("zoom-out"));
            QVERIFY(state::fontSize());
            w.runCommandLine(QStringLiteral("set font-size 14"));
            QCOMPARE(theme.font().pointSizeF(), 14.0);
            QVERIFY(!state::fontSize());
            // Even a zoom saved by another scout process.
            state::setFontSize(15.0);
            w.runCommandLine(QStringLiteral("set font-size 13"));
            QVERIFY(!state::fontSize());
        }
        QVERIFY(QFile::remove(conf));
        theme.setFontSize(systemSize, true);
    }

    // On a busy disk a sync takes seconds, and a window that is closing or zooming hangs for them.
    void savingStateNeverWaitsForTheDisk() {
        const QString base = makeTree();
        const int before = fileSyncs;
        state::setFontSize(12.0);
        {
            MainWindow w(base, false);
            w.show();
            w.close();
        }
        QCOMPARE(fileSyncs.load(), before);
        QCOMPARE(state::fontSize(), std::optional<double>(12.0));
        QCOMPARE(state::session()->tabs, QStringList{base});
        state::setFontSize(std::nullopt);
    }

    void stateFileKeepsItsLinkAndMode() {
        const QByteArray xdgState = qgetenv("XDG_STATE_HOME");
        const auto restore = qScopeGuard([xdgState] { qputenv("XDG_STATE_HOME", xdgState); });
        const QString root = m_root.path() + QStringLiteral("/state-link");
        qputenv("XDG_STATE_HOME", QFile::encodeName(root));
        QVERIFY(QDir().mkpath(root + QStringLiteral("/scout")));
        const QByteArray real = QFile::encodeName(root + QStringLiteral("/real.json"));
        QCOMPARE(symlink("../real.json", QFile::encodeName(state::path()).constData()), 0);
        state::setFontSize(9.0);
        QCOMPARE(chmod(real.constData(), 0640), 0);
        state::setFontSize(8.0);
        QVERIFY(QFileInfo(state::path()).isSymLink());
        struct stat st {};
        QCOMPARE(stat(real.constData(), &st), 0);
        QCOMPARE(st.st_mode & 07777, mode_t(0640));
        QCOMPARE(state::fontSize(), std::optional<double>(8.0));

        QCOMPARE(chmod(real.constData(), 0440), 0);
        if (access(real.constData(), W_OK) == 0)
            QSKIP("running as root, so a read-only file can't be tested");
        QTest::ignoreMessage(QtWarningMsg, QRegularExpression(QStringLiteral("^could not write ")));
        state::setFontSize(7.0);
        QCOMPARE(state::fontSize(), std::optional<double>(8.0));
        // No temporary file stays behind.
        const QDir::Filters all = QDir::AllEntries | QDir::NoDotAndDotDot | QDir::Hidden | QDir::System;
        QCOMPARE(QDir(root).entryList(all, QDir::Name), (QStringList{QStringLiteral("real.json"), QStringLiteral("scout")}));
        QCOMPARE(QDir(root + QStringLiteral("/scout")).entryList(all, QDir::Name),
                 (QStringList{QStringLiteral("state.json"), QStringLiteral("state.json.lock")}));
    }

    // scout -> elsewhere/folder and state.json -> ../real.json: the kernel reads
    // elsewhere/real.json, and folding ".." away would write xdg/real.json instead.
    void stateFileFollowsLinksAsTheKernelDoes() {
        const QByteArray xdgState = qgetenv("XDG_STATE_HOME");
        const auto restore = qScopeGuard([xdgState] { qputenv("XDG_STATE_HOME", xdgState); });
        const QString root = m_root.path() + QStringLiteral("/state-folder-link");
        QVERIFY(QDir().mkpath(root + QStringLiteral("/xdg")));
        QVERIFY(QDir().mkpath(root + QStringLiteral("/elsewhere/folder")));
        qputenv("XDG_STATE_HOME", QFile::encodeName(root + QStringLiteral("/xdg")));
        QCOMPARE(symlink("../elsewhere/folder", QFile::encodeName(root + QStringLiteral("/xdg/scout")).constData()), 0);
        QCOMPARE(symlink("../real.json", QFile::encodeName(state::path()).constData()), 0);
        writeFile(root + QStringLiteral("/xdg/real.json"), "someone else's\n");
        state::setFontSize(6.5);
        QCOMPARE(state::fontSize(), std::optional<double>(6.5));
        QVERIFY(QFileInfo(state::path()).isSymLink());
        QVERIFY(readAll(root + QStringLiteral("/elsewhere/real.json")).contains(QStringLiteral("6.5")));
        QCOMPARE(readAll(root + QStringLiteral("/xdg/real.json")), QStringLiteral("someone else's\n"));
    }

    void tabsRestoredOnlyWithoutAPath() {
        const QString base = makeTree();
        const QString alpha = base + QStringLiteral("/alpha"), beta = base + QStringLiteral("/beta");
        state::setSession({{alpha, base + QStringLiteral("/gone"), beta}, 2});
        {
            const auto w = startup::openWindow({}, false);
            QCOMPARE(w->tabCount(), 2);
            QCOMPARE(w->currentTab(), 1);
            QCOMPARE(w->cwd(), beta);
            w->runCommandLine(QStringLiteral("tab 1"));
            QCOMPARE(w->cwd(), alpha);
            w->runCommandLine(QStringLiteral("new-tab ") + base);
            QCOMPARE(w->currentTab(), 1);
            w->show();
            w->close();
        }
        // Closing saved the window's tabs.
        QCOMPARE(state::session()->tabs, (QStringList{alpha, base, beta}));
        QCOMPARE(state::session()->active, 1);
        {
            const auto w = startup::openWindow({beta}, false);
            QCOMPARE(w->tabCount(), 1);
            QCOMPARE(w->cwd(), beta);
        }
        // FileManager1 windows open just their folder.
        const QList<MainWindow *> shown = service::showItems({alpha}, true);
        QCOMPARE(shown.size(), 1);
        QCOMPARE(shown[0]->tabCount(), 1);
        QCOMPARE(shown[0]->cwd(), alpha);
        qDeleteAll(shown);
        // A chooser leaves the saved tabs alone.
        {
            MainWindow chooser(base, false);
            ChooserRequest request;
            request.currentFolder = alpha;
            chooser.setChooser(request, [](const ChooserResult &) {});
            chooser.show();
            chooser.close();
        }
        QCOMPARE(state::session()->tabs, (QStringList{alpha, base, beta}));

        state::setSession({{base + QStringLiteral("/gone")}, 0});
        const auto w = startup::openWindow({}, false);
        QCOMPARE(w->tabCount(), 1);
        QCOMPARE(w->cwd(), QDir::homePath());
    }

    void defaultBindingsNeverShadowEachOther() {
        MainWindow w(m_root.path(), false);
        const QList<Binding> all = w.defaultKeys().bindings();
        for (const Binding &a : all)
            for (const Binding &b : all)
                QVERIFY2(a.keys == b.keys || b.keys.mid(0, a.keys.size()) != a.keys,
                         qPrintable(a.keys.join(QString()) + QStringLiteral(" / ") + b.keys.join(QString())));
        QVERIFY(std::none_of(all.begin(), all.end(), [](const Binding &b) { return b.fromConfig; }));
        QVERIFY(config::analyze(QString(), w.commands(), w.defaultKeys()).errors.isEmpty());
    }

    // The Rust port's commands::runs_while_held has the same list, with enter as a rule of its own.
    void onlyMovingScrollingZoomingAndMarkingRunWhileAKeyIsHeld() {
        MainWindow w(heldTree(), false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        QStringList held;
        for (const CommandDef *def : w.commands().all())
            if (def->runsWhileHeld)
                held << def->name;
        held.sort();
        QCOMPARE(held, (QStringList{
                           QStringLiteral("back"),         QStringLiteral("bottom"),       QStringLiteral("down"),
                           QStringLiteral("enter"),        QStringLiteral("forward"),      QStringLiteral("half-page-down"),
                           QStringLiteral("half-page-up"), QStringLiteral("leave"),        QStringLiteral("next-tab"),
                           QStringLiteral("page-down"),    QStringLiteral("page-up"),      QStringLiteral("prev-tab"),
                           QStringLiteral("preview-down"), QStringLiteral("preview-up"),   QStringLiteral("search-next"),
                           QStringLiteral("search-prev"),  QStringLiteral("toggle-mark"),  QStringLiteral("top"),
                           QStringLiteral("up"),           QStringLiteral("zoom-in"),      QStringLiteral("zoom-out"),
                       }));
        // A binding with arguments, such as gh for "cd ~", needs a fresh press like cd itself.
        w.keymap()->bind(QStringLiteral("x"), QStringLiteral("down 2"));
        hold(w, Qt::Key_X, 2);
        QCOMPARE(currentName(w), QStringLiteral("b"));
    }

    void movesGoOnWhileAKeyIsHeld() {
        const QString home = heldTree();
        MainWindow w(home, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        hold(w, Qt::Key_J, 3);
        QCOMPARE(currentName(w), QStringLiteral("e"));
        hold(w, Qt::Key_Up, 1);
        QCOMPARE(currentName(w), QStringLiteral("c"));
        keys(w, QStringLiteral("2"));
        hold(w, Qt::Key_J, 1);
        QCOMPARE(currentName(w), QStringLiteral("f")); // a count is for the press alone
        keys(w, QStringLiteral("gg"));
        hold(w, Qt::Key_Space, 2);
        QCOMPARE(w.marks()->size(), 3);

        Theme &theme = Theme::instance();
        const auto restore = qScopeGuard([&theme] { theme.resetZoom(); });
        const double size = theme.font().pointSizeF();
        hold(w, Qt::Key_Equal, 2, Qt::ControlModifier);
        QCOMPARE(theme.font().pointSizeF(), size + 3);
        hold(w, Qt::Key_Minus, 1, Qt::ControlModifier);
        QCOMPARE(theme.font().pointSizeF(), size + 1);
    }

    void onePressTrashesOnce() {
        const QString home = heldTree(), trash = home + QStringLiteral("/../data/Trash/files");
        const auto data = ownDataHome(home + QStringLiteral("/../data"));
        MainWindow w(home, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        keys(w, QStringLiteral("j"));
        hold(w, Qt::Key_Delete, 3);
        QCOMPARE(namesIn(trash), QStringList{QStringLiteral("b")});
        QCOMPARE(namesIn(home), (QStringList{QStringLiteral("alpha"), QStringLiteral("c"), QStringLiteral("d"),
                                             QStringLiteral("e"), QStringLiteral("f")}));
        hold(w, Qt::Key_Delete, 0);
        QCOMPARE(namesIn(trash).size(), 2); // each press counts
    }

    void aRepeatFinishesNoSequence() {
        const QString home = heldTree(), trash = home + QStringLiteral("/../data/Trash/files");
        const auto data = ownDataHome(home + QStringLiteral("/../data"));
        MainWindow w(home, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        keys(w, QStringLiteral("G"));
        hold(w, Qt::Key_G, 2);
        QCOMPARE(currentName(w), QStringLiteral("f")); // no gg
        key(w, Qt::Key_Escape);
        QVERIFY(!w.keymap()->isPending());

        w.cd(home + QStringLiteral("/b"));
        settle(w);
        keys(w, QStringLiteral("yy"));
        hold(w, Qt::Key_Delete, 0);
        QCOMPARE(namesIn(trash).size(), 1);
        hold(w, Qt::Key_U, 2);
        QCOMPARE(namesIn(trash).size(), 1); // u alone undoes nothing
        keys(w, QStringLiteral("u"));
        settle(w);
        QCOMPARE(namesIn(trash).size(), 0); // a second press does

        w.cd(home + QStringLiteral("/alpha"));
        settle(w);
        hold(w, Qt::Key_P, 2);
        QCOMPARE(namesIn(home + QStringLiteral("/alpha")), QStringList{QStringLiteral("deep")}); // p alone pastes nothing
        keys(w, QStringLiteral("p"));
        settle(w);
        QCOMPARE(namesIn(home + QStringLiteral("/alpha")), (QStringList{QStringLiteral("b"), QStringLiteral("deep")}));
    }

    void undoAndPasteHappenOncePerPress() {
        const QString home = heldTree(), trash = home + QStringLiteral("/../data/Trash/files");
        const auto data = ownDataHome(home + QStringLiteral("/../data"));
        MainWindow w(home, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        keys(w, QStringLiteral("j"));
        hold(w, Qt::Key_Delete, 0);
        hold(w, Qt::Key_Delete, 0);
        QCOMPARE(namesIn(trash).size(), 2);
        hold(w, Qt::Key_Z, 3, Qt::ControlModifier);
        QCOMPARE(namesIn(trash).size(), 1);

        w.cd(home + QStringLiteral("/f"));
        settle(w);
        keys(w, QStringLiteral("yy"));
        w.cd(home + QStringLiteral("/alpha"));
        settle(w);
        hold(w, Qt::Key_V, 3, Qt::ControlModifier);
        QCOMPARE(namesIn(home + QStringLiteral("/alpha")), (QStringList{QStringLiteral("deep"), QStringLiteral("f")}));
    }

    void aHeldKeyClosesOneTabAndNoWindow() {
        const QString home = heldTree();
        MainWindow w(home, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        key(w, Qt::Key_T, Qt::ControlModifier);
        key(w, Qt::Key_T, Qt::ControlModifier);
        QCOMPARE(w.tabCount(), 3);
        hold(w, Qt::Key_Q, 5);
        QCOMPARE(w.tabCount(), 2);
        QVERIFY(w.isVisible());
        hold(w, Qt::Key_W, 0);
        hold(w, Qt::Key_Q, 2);
        QCOMPARE(w.tabCount(), 2); // it closed the task list
        hold(w, Qt::Key_Q, 0);
        QCOMPARE(w.tabCount(), 1);
    }

    void aQuestionTakesNoRepeatedAnswer() {
        const QString home = heldTree();
        MainWindow w(home, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        keys(w, QStringLiteral("jd"));
        hold(w, Qt::Key_X, 2, Qt::ShiftModifier);
        QVERIFY(w.prompt()->isOpen()); // it still asks
        QCOMPARE(w.prompt()->style(), PromptSpec::Style::Confirm);
        hold(w, Qt::Key_Escape, 2);
        QVERIFY(!w.prompt()->isOpen());
        QVERIFY(QFile::exists(home + QStringLiteral("/b")));
    }

    // Holding l walks down folders, but nothing opens the file it ends on.
    void aHeldKeyEntersFoldersAndOpensNoFile() {
        const QList<QPair<Qt::Key, QString>> cases = {
            {Qt::Key_L, QStringLiteral("/alpha/deep")},
            {Qt::Key_Right, QStringLiteral("/alpha/deep")},
            {Qt::Key_Return, QStringLiteral("/alpha")},
        };
        for (const auto &[k, below] : cases) {
            const QString home = heldTree();
            ChooserRequest request;
            request.currentFolder = home;
            int answers = 0;
            MainWindow w(home, false);
            w.setChooser(request, [&answers](const ChooserResult &) { ++answers; });
            w.show();
            QTRY_VERIFY(w.isIdle());
            hold(w, k, 5);
            QCOMPARE(w.cwd(), home + below);
            QCOMPARE(answers, 0);
            w.cd(home + QStringLiteral("/alpha/deep"));
            settle(w);
            hold(w, k, 0);
            QCOMPARE(answers, 1); // a press still chooses
        }
        for (const Qt::Key k : {Qt::Key_L, Qt::Key_Return}) {
            const QString home = heldTree();
            MainWindow w(home, false);
            w.show();
            w.cd(home + QStringLiteral("/b"));
            settle(w);
            QCOMPARE(currentName(w), QStringLiteral("b"));
            const qsizetype before = m_launches.size();
            hold(w, k, 3);
            QCOMPARE(m_launches.size(), before + 1);
            QVERIFY(m_launches.last().join(u' ').contains(QStringLiteral("/b")));
        }
    }

    void aHeldKeyNeverAnswersTheSaveDialog() {
        const QString home = heldTree();
        ChooserRequest request;
        request.mode = ChooserRequest::Mode::Save;
        request.currentName = QStringLiteral("report.pdf");
        request.currentFolder = home;
        int answers = 0;
        QStringList saved;
        MainWindow w(home, false);
        w.setChooser(request, [&](const ChooserResult &r) {
            ++answers;
            saved = r.paths;
        });
        w.show();
        QTRY_VERIFY(w.isIdle());
        QLineEdit *name = w.chooserBar()->nameEdit();
        QTRY_VERIFY(name->hasFocus());

        // Enter on a folder's name goes into it and puts the suggested name back, which a repeat would then save.
        name->setText(QStringLiteral("alpha"));
        hold(w, Qt::Key_Return, 2);
        QCOMPARE(w.cwd(), home + QStringLiteral("/alpha"));
        QCOMPARE(name->text(), QStringLiteral("report.pdf"));
        QCOMPARE(answers, 0);

        // Esc cancels the question about replacing a file, and its repeats don't go on to cancel the dialog.
        name->setText(QStringLiteral("../b"));
        hold(w, Qt::Key_Return, 0);
        QVERIFY(w.prompt()->isOpen());
        hold(w, Qt::Key_Escape, 2);
        QVERIFY(!w.prompt()->isOpen());
        QCOMPARE(answers, 0);
        QVERIFY(w.isVisible());

        // Tab goes to the list once, rather than back and forth.
        name->setFocus(Qt::OtherFocusReason);
        QTRY_VERIFY(name->hasFocus());
        hold(w, Qt::Key_Tab, 2);
        QVERIFY(!name->hasFocus());

        name->setFocus(Qt::OtherFocusReason);
        name->setText(QStringLiteral("new.txt"));
        hold(w, Qt::Key_Return, 0);
        QCOMPARE(answers, 1);
        QCOMPARE(saved, QStringList{home + QStringLiteral("/alpha/new.txt")});
    }

    void textPromptsKeepTheirRepeat() {
        const QString home = heldTree();
        MainWindow w(home, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        w.cd(home + QStringLiteral("/b"));
        settle(w);
        keys(w, QStringLiteral("a"));
        QVERIFY(w.prompt()->isOpen());
        hold(w, Qt::Key_X, 3);
        QCOMPARE(w.prompt()->text(), QStringLiteral("xxxx"));
        hold(w, Qt::Key_Backspace, 5);
        QCOMPARE(w.prompt()->text(), QString());
        QVERIFY(w.prompt()->isOpen()); // a repeat doesn't close it, or go on to the folder above
        QCOMPARE(w.cwd(), home);
        hold(w, Qt::Key_Escape, 0);
        QVERIFY(!w.prompt()->isOpen());

        key(w, Qt::Key_K, Qt::ControlModifier);
        QVERIFY(w.prompt()->isOpen());
        QCOMPARE(w.picker()->selectedIndex(), 0);
        hold(w, Qt::Key_Down, 3);
        QCOMPARE(w.picker()->selectedIndex(), 4);
        hold(w, Qt::Key_Escape, 0);

        const qsizetype before = m_launches.size();
        keys(w, QStringLiteral("f"));
        hold(w, Qt::Key_Return, 3);
        QVERIFY(!w.prompt()->isOpen());
        QCOMPARE(m_launches.size(), before); // the Enter that closed the filter opens nothing
        QCOMPARE(currentName(w), QStringLiteral("b"));
    }

    void previewsFollowAHeldKey() {
        const QString home = heldTree();
        MainWindow w(home, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        keys(w, QStringLiteral("j"));
        settle(w);
        QCOMPARE(w.preview()->path(), home + QStringLiteral("/b"));
        // The key stays down throughout: no release that isn't a repeat comes in between.
        sendHeld(w, QEvent::KeyPress, Qt::Key_J, Qt::NoModifier, false);
        for (const char *name : {"c", "d", "e"}) {
            QTRY_COMPARE(w.preview()->path(), home + u'/' + QLatin1String(name));
            sendHeld(w, QEvent::KeyRelease, Qt::Key_J, Qt::NoModifier, true);
            sendHeld(w, QEvent::KeyPress, Qt::Key_J, Qt::NoModifier, true);
        }
        QTRY_COMPARE(w.preview()->path(), home + QStringLiteral("/f"));
        sendHeld(w, QEvent::KeyRelease, Qt::Key_J, Qt::NoModifier, false);
        QCOMPARE(currentName(w), QStringLiteral("f"));
    }

    void picturesShowWhileAKeyIsHeld() {
        const QString home = m_root.path() + QStringLiteral("/pictures-") + QString::number(++m_trees);
        QDir().mkpath(home);
        auto colorOf = [](int number) { return QColor::fromHsv(number * 37 % 360, 255, 200).rgb() & 0xffffff; };
        for (int number = 0; number < 31; ++number) {
            QImage image(500, 500, QImage::Format_RGB32);
            image.fill(colorOf(number));
            QVERIFY(image.save(home + QStringLiteral("/%1.png").arg(number, 2, 10, QChar(u'0'))));
        }
        MainWindow w(home, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        // The number of the picture in the pane, -1 for none, or -2 if its pixels belong to another.
        auto shown = [&w, &colorOf]() -> int {
            if (!w.preview()->imageShown())
                return -1;
            const int number = QFileInfo(w.preview()->imageView()->path()).completeBaseName().toInt();
            const QImage image = w.preview()->imageView()->image();
            return (image.pixel(image.width() / 2, image.height() / 2) & 0xffffff) == colorOf(number) ? number : -2;
        };
        QElapsedTimer started;
        started.start();
        w.cd(home + QStringLiteral("/15.png"));
        QTRY_COMPARE(shown(), 15);
        const qint64 takes = started.elapsed();
        keys(w, QStringLiteral("gg"));
        QTRY_COMPARE(shown(), 0);

        // Holds a key for 30 rows at 30 repeats a second, or one a load if that is slower: a picture still loading when
        // the cursor moves on is dropped. Gives the pictures shown.
        auto held = [&](Qt::Key k) {
            QList<int> seen{shown()};
            const int slice = int(std::max<qint64>(33, takes) / 4);
            for (int move = 0; move < 30; ++move) {
                if (move > 0)
                    sendHeld(w, QEvent::KeyRelease, k, Qt::NoModifier, true);
                sendHeld(w, QEvent::KeyPress, k, Qt::NoModifier, move > 0);
                for (int i = 0; i < 4; ++i) {
                    QTest::qWait(slice);
                    if (const int now = shown(); now != -1 && now != seen.last())
                        seen << now;
                }
            }
            sendHeld(w, QEvent::KeyRelease, k, Qt::NoModifier, false);
            return seen;
        };
        auto listed = [](const QList<int> &numbers) {
            QStringList out;
            for (const int n : numbers)
                out << QString::number(n);
            return out.join(u' ');
        };
        const QList<int> down = held(Qt::Key_J);
        QVERIFY2(down.size() >= 5, qPrintable(listed(down)));
        QVERIFY2(std::is_sorted(down.begin(), down.end()) && !down.contains(-2), qPrintable(listed(down)));
        QTRY_COMPARE(shown(), 30);
        QCOMPARE(currentName(w), QStringLiteral("30.png"));
        const QList<int> up = held(Qt::Key_K);
        QVERIFY2(up.size() >= 5, qPrintable(listed(up)));
        QVERIFY2(std::is_sorted(up.rbegin(), up.rend()) && !up.contains(-2), qPrintable(listed(up)));
        QTRY_COMPARE(shown(), 0);
    }

    // A color for each number under 64, far from every other, as in the Rust port's tests.
    static QRgb pictureColor(int number) {
        return qRgb(40 + 60 * (number % 4), 40 + 60 * (number / 4 % 4), 40 + 60 * (number / 16));
    }

    static QString pictureName(int number) { return QStringLiteral("slow-%1.png").arg(number, 2, 10, QChar(u'0')); }

    static void writePicture(const QString &path, int number) {
        QImage image(64, 64, QImage::Format_RGB32);
        image.fill(pictureColor(number));
        QVERIFY(image.save(path, "PNG"));
    }

    // A folder of pictures slow-00.png and on, each of its own color. Their previews wait on loadGate.
    QString slowPictures(int count) {
        const QString home = m_root.path() + QStringLiteral("/slow-pictures-") + QString::number(++m_trees);
        QDir().mkpath(home);
        for (int number = 0; number < count; ++number)
            writePicture(home + u'/' + pictureName(number), number);
        return home;
    }

    // The number of the picture the preview shows, told by its pixels: -1 for no picture.
    static int picturePixels(MainWindow &w) {
        const ImageView *view = w.preview()->imageView();
        if (w.preview()->currentWidget() != view || !view->hasImage())
            return -1;
        const QImage image = view->image();
        const QRgb c = image.pixel(image.width() / 2, image.height() / 2);
        for (int number = 0; number < 64; ++number)
            if ((c & 0xffffff) == (pictureColor(number) & 0xffffff))
                return number;
        return -2;
    }

    // As picturePixels, or -3 when the path and caption shown with the picture are of another one.
    static int pictureShown(MainWindow &w) {
        const int number = picturePixels(w);
        if (number < 0)
            return number;
        const ImageView *view = w.preview()->imageView();
        const QString name = pictureName(number);
        return QFileInfo(view->path()).fileName() == name && view->caption().startsWith(name + u' ') ? number : -3;
    }

    // Waits until the only preview loads left are `held` ones waiting on loadGate, and what the others found has
    // reached the window.
    static void waitForPreviewLoads(int held = 0) {
        const QThreadPool *pool = QThreadPool::globalInstance();
        do {
            QTRY_VERIFY_WITH_TIMEOUT(pool->activeThreadCount() <= held, 10000);
            QTest::qWait(30);
        } while (pool->activeThreadCount() > held);
    }

    static QString listed(const QList<int> &numbers) {
        QStringList out;
        for (const int n : numbers)
            out << QString::number(n);
        return out.join(u' ');
    }

    void slowPicturesFollowAHeldKey_data() {
        QTest::addColumn<bool>("down");
        QTest::newRow("j") << true;
        QTest::newRow("k") << false;
    }

    // j or k held at 30 repeats a second over pictures that take 0.1 seconds each to load, as 2500-pixel photos do.
    void slowPicturesFollowAHeldKey() {
        QFETCH(bool, down);
        constexpr int count = 24;
        const QString home = slowPictures(count);
        const int first = down ? 0 : count - 1, last = down ? count - 1 : 0;
        MainWindow w(home, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        w.cd(home + u'/' + pictureName(first));
        QTRY_COMPARE(pictureShown(w), first);
        loadGate.delay = 100;
        auto fast = qScopeGuard([] { loadGate.delay = 0; });

        const Qt::Key k = down ? Qt::Key_J : Qt::Key_K;
        QList<int> seen{first};
        QStringList wrong;
        qint64 longestGap = 0, lastSample = 0;
        QElapsedTimer clock;
        clock.start();
        for (int move = 0; move < count - 1; ++move) {
            if (move > 0)
                sendHeld(w, QEvent::KeyRelease, k, Qt::NoModifier, true);
            sendHeld(w, QEvent::KeyPress, k, Qt::NoModifier, move > 0);
            while (clock.elapsed() < (move + 1) * 33) {
                QTest::qWait(4);
                longestGap = std::max(longestGap, clock.elapsed() - lastSample);
                lastSample = clock.elapsed();
                const int now = pictureShown(w);
                if (now < 0)
                    wrong << QStringLiteral("%1 at %2 ms").arg(now).arg(lastSample);
                else if (now != seen.last())
                    seen << now;
            }
        }
        sendHeld(w, QEvent::KeyRelease, k, Qt::NoModifier, false);
        QCOMPARE(currentName(w), pictureName(last));
        qInfo("shown while held: %s", qPrintable(listed(seen)));

        // Several pictures showed on the way, not only the last, and never one the cursor had passed after a later one.
        QVERIFY2(seen.size() >= 6, qPrintable(listed(seen)));
        QVERIFY2(down ? std::is_sorted(seen.begin(), seen.end()) : std::is_sorted(seen.rbegin(), seen.rend()),
                 qPrintable(listed(seen)));
        // Between them the last picture stayed: the pane was never blank, nor showed a picture with another's caption.
        // A stall longer than the wait for a late picture excuses a blank.
        if (longestGap < 120)
            QVERIFY2(wrong.isEmpty(), qPrintable(wrong.join(QStringLiteral(", "))));
        else if (!wrong.isEmpty())
            qWarning("a stall of %lld ms: %s", longestGap, qPrintable(wrong.join(QStringLiteral(", "))));

        // After the key is up, the picture under the cursor shows, and no load that is still on its way replaces it.
        QTRY_COMPARE(pictureShown(w), last);
        waitForPreviewLoads();
        QCOMPARE(pictureShown(w), last);
        QCOMPARE(w.preview()->imageView()->path(), home + u'/' + pictureName(last));
    }

    // ImageLoads on a clock of its own, with the cases of the Rust port's loads.rs.
    void imageLoadsKeepUpWithTheCursor() {
        using Arrived = ImageLoads::Arrived;
        using Numbers = QList<int>;
        qint64 now = 0;
        QList<quint64> begun;
        auto make = [&] {
            begun.clear();
            return std::make_unique<ImageLoads>([&](const ImageLoads::Load &load) { begun << load.id; }, [&] { return now; });
        };
        auto at = [&](ImageLoads &loads, qint64 ms, const QString &path) {
            now = ms;
            ImageLoads::Load load;
            load.entry.path = path;
            loads.start(load);
        };
        auto p = [](int number) { return QStringLiteral("/p/%1").arg(number); };
        auto kept = [](const ImageLoads &loads) {
            Numbers numbers;
            for (const QString &path : loads.kept())
                numbers << path.section(u'/', -1).toInt();
            return numbers;
        };
        ImageLoads::Load out;
        {
            // A load that was passed is finished and shown, and later ones make way for it.
            auto loads = make();
            at(*loads, 0, p(1));
            at(*loads, 30, p(2));
            QCOMPARE(kept(*loads), (Numbers{1, 2}));
            at(*loads, 60, p(3));
            QCOMPARE(kept(*loads), (Numbers{1, 3})); // one passed load at a time
            QCOMPARE(loads->ended(1, &out), Arrived::Passed);
            QCOMPARE(out.entry.path, p(1));
            // The next one kept is where the cursor is by now.
            at(*loads, 100, p(4));
            QCOMPARE(kept(*loads), (Numbers{3, 4}));
            QCOMPARE(loads->ended(2, &out), Arrived::Nothing);
            QCOMPARE(loads->ended(3, &out), Arrived::Passed);
            QCOMPARE(loads->ended(4, &out), Arrived::Wanted);
            QCOMPARE(loads->running(), 0);
            QCOMPARE(begun, (QList<quint64>{1, 2, 3, 4}));
        }
        {
            // A slow load doesn't hold up the ones after it.
            auto loads = make();
            at(*loads, 0, p(1));
            at(*loads, ImageLoads::kPatience, p(2));
            at(*loads, ImageLoads::kPatience + 10, p(3));
            QCOMPARE(kept(*loads), (Numbers{1, 2, 3})); // the first took too long, so another is kept as well
            QCOMPARE(loads->ended(2, &out), Arrived::Passed);
            QCOMPARE(kept(*loads), (Numbers{3})); // the first would now replace a newer one
            QCOMPARE(loads->ended(1, &out), Arrived::Nothing);
        }
        {
            // Two slow ones are left to finish, but not for ever. What runs on after it is given up keeps the one
            // under the cursor waiting, until it has waited too long.
            auto loads = make();
            at(*loads, 0, p(1));
            at(*loads, ImageLoads::kPatience, p(2));
            at(*loads, ImageLoads::kPatience + 10, p(3));
            at(*loads, 400, p(4));
            QCOMPARE(kept(*loads), (Numbers{1, 2, 4}));
            QCOMPARE(loads->running(), ImageLoads::kRunning);
            QCOMPARE(begun, (QList<quint64>{1, 2, 3}));
            at(*loads, ImageLoads::kEnough, p(5)); // 4 never began, so it is dropped
            QCOMPARE(kept(*loads), (Numbers{1, 2, 5}));
            QCOMPARE(loads->ended(3, &out), Arrived::Nothing);
            QCOMPARE(begun.last(), quint64(5));
            at(*loads, ImageLoads::kEnough + 10, p(6));
            QCOMPARE(kept(*loads), (Numbers{2, 5, 6}));
            QCOMPARE(begun.last(), quint64(5));
            // 1 was given up and may hang: it no longer counts.
            loads->hurry();
            QCOMPARE(begun.last(), quint64(6));
            QCOMPARE(loads->running(), ImageLoads::kRunning);
            QCOMPARE(loads->ended(1, &out), Arrived::Nothing);
            QCOMPARE(loads->running(), ImageLoads::kRunning);
        }
        {
            // The file under the cursor ends what was passed.
            auto loads = make();
            at(*loads, 0, p(1));
            at(*loads, 30, p(2));
            QCOMPARE(loads->ended(2, &out), Arrived::Wanted);
            QCOMPARE(kept(*loads), Numbers{});
            QCOMPARE(loads->ended(1, &out), Arrived::Nothing);
            QCOMPARE(loads->running(), 0);
        }
        {
            // Coming back takes up the load and drops the others.
            auto loads = make();
            at(*loads, 0, p(1));
            at(*loads, 30, p(2));
            QVERIFY(loads->comeBack(p(1)));
            QVERIFY(loads->isWanted(p(1)));
            QCOMPARE(kept(*loads), (Numbers{1}));
            QVERIFY(!loads->comeBack(p(2)));
            QCOMPARE(loads->ended(2, &out), Arrived::Nothing);
            QCOMPARE(loads->ended(1, &out), Arrived::Wanted);
            QCOMPARE(begun, (QList<quint64>{1, 2}));
        }
        {
            // Files passed in another folder aren't on the way to this one.
            auto loads = make();
            at(*loads, 0, QStringLiteral("/a/1"));
            at(*loads, 30, QStringLiteral("/a/2"));
            at(*loads, 60, QStringLiteral("/b/3"));
            QCOMPARE(loads->kept(), QStringList{QStringLiteral("/b/3")});
        }
        {
            // j held at 30 repeats a second over pictures that take 0.1 seconds each.
            std::vector<std::pair<quint64, qint64>> running; // id, when it ends
            ImageLoads loads([&](const ImageLoads::Load &load) { running.emplace_back(load.id, now + 100); }, [&] { return now; });
            Numbers shown;
            int most = 0;
            for (now = 0; now < 2000; ++now) {
                QList<quint64> ended;
                std::erase_if(running, [&](const auto &load) {
                    if (load.second > now)
                        return false;
                    ended << load.first;
                    return true;
                });
                for (const quint64 id : ended)
                    if (loads.ended(id, &out) != Arrived::Nothing)
                        shown << out.entry.path.section(u'/', -1).toInt();
                if (now % 33 == 0 && now / 33 < 30) {
                    ImageLoads::Load load;
                    load.entry.path = p(int(now / 33));
                    loads.start(load);
                }
                most = std::max(most, loads.running());
            }
            QVERIFY2(shown.size() >= 10 && std::is_sorted(shown.begin(), shown.end()) && shown.last() == 29,
                     qPrintable(listed(shown)));
            QCOMPARE(most, ImageLoads::kRunning);
            QVERIFY(loads.kept().isEmpty());
            QCOMPARE(loads.running(), 0);
        }
    }

    void passedPicturesNeverReplaceANewerOne() {
        const QString home = slowPictures(6);
        MainWindow w(home, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        QTRY_COMPARE(pictureShown(w), 0);
        auto letGo = qScopeGuard([] { loadGate.releaseAll(); });
        // Moves once, and waits until a load has begun, or for a while if none is to.
        auto move = [&](const char *key, int loads = 1) {
            const int before = loadGate.begun;
            keys(w, QLatin1String(key));
            if (loads > 0)
                QTRY_COMPARE(loadGate.begun.load(), before + loads);
            else
                QTest::qWait(60);
            QCOMPARE(loadGate.begun.load(), before + loads);
        };

        // The picture shown stays while the next loads.
        loadGate.hold({pictureName(1), pictureName(2)});
        move("j");
        QCOMPARE(pictureShown(w), 0);
        move("j");
        QCOMPARE(pictureShown(w), 0);
        // The file under the cursor comes first. The one passed on the way can't replace it after.
        loadGate.release(pictureName(2));
        QTRY_COMPARE(pictureShown(w), 2);
        loadGate.release(pictureName(1));
        waitForPreviewLoads();
        QCOMPARE(pictureShown(w), 2);

        // Back on a passed file whose load goes on, that load is taken up, and the one after it given up.
        loadGate.hold({pictureName(3), pictureName(4)});
        move("j");
        move("j");
        move("k", 0);
        loadGate.release(pictureName(4));
        waitForPreviewLoads(1);
        // The last picture stays, or, once the cursor has rested, the name of the file under it.
        QVERIFY2(pictureShown(w) == 2 || (pictureShown(w) == -1 && w.preview()->imageView()->caption().startsWith(pictureName(3) + u' ')),
                 qPrintable(QString::number(picturePixels(w))));
        loadGate.release(pictureName(3));
        QTRY_COMPARE(pictureShown(w), 3);
        waitForPreviewLoads();
        QCOMPARE(pictureShown(w), 3);

        // Back on the picture shown, nothing passed replaces it.
        loadGate.hold({pictureName(4)});
        move("j");
        move("k");
        loadGate.release(pictureName(4));
        waitForPreviewLoads();
        QCOMPARE(pictureShown(w), 3);
        QCOMPARE(currentName(w), pictureName(3));

        // When the file under the cursor takes long, its name shows instead of the last picture.
        loadGate.hold({pictureName(4)});
        move("j");
        QCOMPARE(pictureShown(w), 3);
        QTRY_COMPARE(w.preview()->imageView()->caption().section(u' ', 0, 0), pictureName(4));
        QCOMPARE(pictureShown(w), -1);
        loadGate.release(pictureName(4));
        QTRY_COMPARE(pictureShown(w), 4);
    }

    void picturesChangedOrClosedMidLoadAreSafe() {
        const QString home = slowPictures(5);
        auto letGo = qScopeGuard([] { loadGate.releaseAll(); });
        auto move = [](MainWindow &w, const char *key) {
            const int before = loadGate.begun;
            keys(w, QLatin1String(key));
            QTRY_COMPARE(loadGate.begun.load(), before + 1);
        };
        auto path = [&home](int number) { return home + u'/' + pictureName(number); };
        {
            MainWindow w(home, false);
            w.show();
            QTRY_VERIFY(w.isIdle());
            QTRY_COMPARE(pictureShown(w), 0);
            // Before either is read, the file passed is deleted and the one under the cursor replaced by another picture.
            loadGate.hold({pictureName(1), pictureName(2)});
            move(w, "j");
            move(w, "j");
            QVERIFY(QFile::remove(path(1)));
            const QString replacement = home + QStringLiteral("/.replacement.png");
            writePicture(replacement, 40);
            QVERIFY(::rename(QFile::encodeName(replacement).constData(), QFile::encodeName(path(2)).constData()) == 0);
            loadGate.release(pictureName(1));
            waitForPreviewLoads(1);
            // Nothing of the file gone shows: the last picture stays, or, once the cursor has rested, the name of the
            // file under it.
            const int shown = pictureShown(w);
            const QString caption = w.preview()->imageView()->caption();
            QVERIFY2(shown == 0 || (shown == -1 && caption.startsWith(pictureName(2) + u' ')), qPrintable(caption));
            QCOMPARE(w.preview()->kind(), Preview::Kind::Image);
            QTRY_COMPARE(w.cursorRow(), 1);
            settle(w);
            loadGate.release(pictureName(2));
            QTRY_COMPARE(picturePixels(w), 40);
            QCOMPARE(w.preview()->imageView()->path(), path(2));

            // The file under the cursor is deleted while it loads. The cursor goes on to the next, and its picture shows.
            loadGate.hold({pictureName(3)});
            move(w, "j");
            QVERIFY(QFile::remove(path(3)));
            QTRY_COMPARE(currentName(w), pictureName(4));
            loadGate.release(pictureName(3));
            QTRY_COMPARE(pictureShown(w), 4);
            waitForPreviewLoads();
            QCOMPARE(pictureShown(w), 4);
        }
        {
            // The window closes while pictures load.
            auto *w = new MainWindow(home, false);
            w->show();
            QTRY_VERIFY(w->isIdle());
            QTRY_COMPARE(pictureShown(*w), 0);
            loadGate.hold({pictureName(2), pictureName(4)});
            move(*w, "j");
            move(*w, "j");
            delete w;
            loadGate.releaseAll();
            waitForPreviewLoads();
        }
        {
            // A tab opens on the file still loading, and its picture still comes.
            MainWindow w(home, false);
            w.show();
            QTRY_VERIFY(w.isIdle());
            QTRY_COMPARE(pictureShown(w), 0);
            loadGate.hold({pictureName(2)});
            move(w, "j");
            const int before = loadGate.begun;
            w.runCommandLine(QStringLiteral("new-tab"));
            QTRY_COMPARE(loadGate.begun.load(), before + 1);
            QCOMPARE(currentName(w), pictureName(2));
            loadGate.release(pictureName(2));
            // slow-02.png holds picture 40 since the first part.
            QTRY_COMPARE(picturePixels(w), 40);
            QCOMPARE(w.preview()->imageView()->path(), path(2));
            waitForPreviewLoads();
            QCOMPARE(picturePixels(w), 40);
        }
        {
            // A tab in the same folder closes while pictures load. The ones it passed don't show in the tab left.
            const QString same = slowPictures(5);
            MainWindow w(same, false);
            w.show();
            QTRY_VERIFY(w.isIdle());
            w.cd(same + u'/' + pictureName(4));
            QTRY_COMPARE(pictureShown(w), 4);
            w.runCommandLine(QStringLiteral("new-tab"));
            QTRY_VERIFY(w.isIdle());
            w.cd(same + u'/' + pictureName(0));
            QTRY_COMPARE(pictureShown(w), 0);
            loadGate.hold({pictureName(1), pictureName(2), pictureName(4)});
            move(w, "j");
            move(w, "j");
            const int before = loadGate.begun;
            w.runCommandLine(QStringLiteral("close-tab"));
            QTRY_COMPARE(loadGate.begun.load(), before + 1);
            QCOMPARE(currentName(w), pictureName(4));
            loadGate.release(pictureName(1));
            loadGate.release(pictureName(2));
            waitForPreviewLoads(1);
            QVERIFY2(picturePixels(w) != 1 && picturePixels(w) != 2, qPrintable(QString::number(picturePixels(w))));
            loadGate.release(pictureName(4));
            QTRY_COMPARE(pictureShown(w), 4);
            waitForPreviewLoads();
            QCOMPARE(pictureShown(w), 4);
        }
        {
            // A tab closes while pictures load, and the folder of the tab left is still being listed.
            const QString other = m_root.path() + QStringLiteral("/slow-other-") + QString::number(++m_trees) + QStringLiteral("/unlisted");
            QDir().mkpath(other);
            writePicture(other + QStringLiteral("/slow-20.png"), 20);
            MainWindow w(other, false);
            w.show();
            QTRY_VERIFY(w.isIdle());
            QTRY_COMPARE(pictureShown(w), 20);
            w.runCommandLine(QStringLiteral("new-tab ") + home);
            QTRY_VERIFY(w.isIdle());
            QTRY_COMPARE(pictureShown(w), 0);
            loadGate.hold({pictureName(2), pictureName(4), QStringLiteral("slow-20.png")});
            move(w, "j");
            move(w, "j");
            const auto reopen = qScopeGuard([] { listingGate.closed = false; });
            listingGate.closed = true;
            w.runCommandLine(QStringLiteral("close-tab"));
            QTRY_COMPARE(listingGate.waiting.load(), 1);
            QCOMPARE(w.cwd(), other);
            // Nothing the tab closed was loading shows in the one left.
            loadGate.release(pictureName(2));
            loadGate.release(pictureName(4));
            waitForPreviewLoads();
            QVERIFY2(picturePixels(w) != 2 && picturePixels(w) != 4, qPrintable(QString::number(picturePixels(w))));
            const int before = loadGate.begun;
            listingGate.closed = false;
            QTRY_COMPARE(loadGate.begun.load(), before + 1);
            // Nor does its picture stay while the one in this folder loads.
            QCOMPARE(picturePixels(w), -1);
            loadGate.release(QStringLiteral("slow-20.png"));
            QTRY_COMPARE(pictureShown(w), 20);
            waitForPreviewLoads();
            QCOMPARE(pictureShown(w), 20);
        }
    }

    void configCheckFindsErrorsAndOverrides() {
        MainWindow w(m_root.path(), false);
        const ConfigReport r = config::analyze(QStringLiteral("# a comment\n"
                                                              "set hidden yes\n"
                                                              "set hidden maybe\n"
                                                              "set colour red\n"
                                                              "bogus\n"
                                                              "map gd cd /tmp\n"
                                                              "map g cd ~\n"
                                                              "map ggx top\n"
                                                              "map zz nope\n"
                                                              "map <Foo> top\n"
                                                              "unmap q\n"
                                                              "unmap zq\n"
                                                              "map <C-y> 'set theme pink'\n"
                                                              // One error per pair, at the later line.
                                                              "map ab top\n"
                                                              "map a down\n"
                                                              "mkdir\n"
                                                              "map '' top\n"
                                                              "map zx ''\n"
                                                              "map zs sort\n"
                                                              "map zt set\n"),
                                               w.commands(), w.defaultKeys());
        const QStringList expected = {
            QStringLiteral("line 3: hidden takes true, false or toggle, not maybe"),
            QStringLiteral("line 4: unknown option: colour"),
            QStringLiteral("line 5: unknown command bogus"),
            QStringLiteral("line 7: map g is a prefix of other bindings (g/, gb, gc, gd, gg, gh and 5 more), so it only runs after a pause"),
            QStringLiteral("line 8: map ggx starts with g, which is bound on its own, so g only runs after a pause"),
            QStringLiteral("line 8: map ggx starts with gg, which is bound on its own, so gg only runs after a pause"),
            QStringLiteral("line 9: map zz: unknown command nope"),
            QStringLiteral("line 10: map <Foo>: unknown key <Foo>"),
            QStringLiteral("line 13: map <C-y>: theme takes auto, dark, light or layered"),
            QStringLiteral("line 15: map a is a prefix of other bindings (ab), so it only runs after a pause"),
            QStringLiteral("line 16: mkdir needs <name>"),
            QStringLiteral("line 17: map needs keys before the command"),
            QStringLiteral("line 18: map zx: no command"),
        };
        QCOMPARE(r.errors, expected);
        QCOMPARE(r.notes, (QStringList{
                              QStringLiteral("line 6: map gd overrides the default gd (%1)").arg(w.defaultKeys().binding(QStringLiteral("gd"))->command),
                              QStringLiteral("line 11: unmap q removes the default q (close-tab)"),
                              QStringLiteral("line 12: unmap zq does nothing; zq isn't bound"),
                              QStringLiteral("line 15: map a overrides the default a (create)"),
                          }));
        QCOMPARE(r.lines.size(), 19);
        // A mapped command without arguments opens its prompt.
        QVERIFY(r.lines[17].run && r.lines[18].run);
        QVERIFY(r.lines[0].run);
        QVERIFY(!r.lines[1].run);
        QVERIFY(r.lines[6].run); // shadowing still binds

        const QString good = m_root.path() + QStringLiteral("/good.conf"), bad = m_root.path() + QStringLiteral("/bad.conf");
        writeFile(good, "set sort modified reverse\nmap gw cd '~/my work'\nunmap gr\n");
        writeFile(bad, "set sort sideways\n");
        auto check = [](const QStringList &args, int *code) {
            QProcess p;
            p.start(QCoreApplication::applicationDirPath() + QStringLiteral("/scout"), QStringList{QStringLiteral("--check-config")} + args);
            p.waitForFinished(60000);
            *code = p.exitStatus() == QProcess::NormalExit ? p.exitCode() : -1;
            return QString::fromUtf8(p.readAllStandardOutput());
        };
        int code = 0;
        QString out = check({good}, &code);
        QCOMPARE(code, 0);
        QCOMPARE(out, QStringLiteral("scout.conf: %1\ninfo:\n  line 3: unmap gr removes the default gr (cd ~/repos)\nno errors\n").arg(good));
        out = check({bad}, &code);
        QCOMPARE(code, 1);
        QCOMPARE(out, QStringLiteral("scout.conf: %1\nerrors:\n  line 1: sort takes name, size, modified or extension, then optionally reverse\n1 error\n").arg(bad));
        out = check({m_root.path() + QStringLiteral("/missing.conf")}, &code);
        QCOMPARE(code, 1);
        // Without a file it checks the usual config, which these tests don't have.
        out = check({}, &code);
        QCOMPARE(code, 0);
        QVERIFY2(out.startsWith(QStringLiteral("no config at ")), qPrintable(out));
    }

    void configErrorsReachStatusBarAndLog() {
        const QString log = m_root.path() + QStringLiteral("/log-config/scout.log");
        QVERIFY(logging::open(log));
        const QString conf = qEnvironmentVariable("XDG_CONFIG_HOME") + QStringLiteral("/scout/scout.conf");
        writeFile(conf, "bogus\nmap gw cd /tmp\nset preview nah\n");
        MainWindow w(m_root.path(), true);
        const QString message = QStringLiteral("scout.conf: line 1: unknown command bogus; line 3: preview takes true, false or toggle, not nah");
        QCOMPARE(w.statusBar()->message(), message);
        QVERIFY(readAll(log).contains(QStringLiteral("] E ") + message));
        QVERIFY(w.keymap()->isFromConfig(QStringLiteral("gw")));
        QVERIFY(!w.keymap()->isFromConfig(QStringLiteral("j")));
        w.runCommandLine(QStringLiteral("map gq cd /"));
        QVERIFY(w.keymap()->binding(QStringLiteral("gq")));
        QVERIFY(!w.keymap()->isFromConfig(QStringLiteral("gq")));
        logging::close();
        QVERIFY(QFile::remove(conf));
    }

    void configChecksActionsAndMenus() {
        MainWindow w(m_root.path(), false);
        auto check = [&](const QString &text) { return config::analyze(text, w.commands(), w.defaultKeys()); };
        // Lines may name actions that come later.
        ConfigReport r = check(QStringLiteral("menu open | nas | actions\nmap bs run-action nas\naction nas 'Send to NAS' --confirm send 'My Share'\n"));
        QCOMPARE(r.errors, QStringList());
        QCOMPARE(r.notes, QStringList());
        r = check(QStringLiteral("action\n"
                                 "action a\n"
                                 "action copy Copy cp\n"
                                 "action b B --loud x\n"
                                 "action c C --icon share.svg x\n"
                                 "action d D --confirm\n"
                                 "action e E x\n"
                                 "action e E y\n"
                                 "menu open nope\n"
                                 "menu open copy open\n"
                                 "map bn run-action nope\n"
                                 "menu open\n"
                                 "menu copy\n"));
        QCOMPARE(r.errors, (QStringList{
                               QStringLiteral("line 1: action needs <name> <label> [options] <program>"),
                               QStringLiteral("line 2: action a needs a label after its name"),
                               QStringLiteral("line 3: action copy: that name belongs to a built-in menu item"),
                               QStringLiteral("line 4: action b: unknown option --loud"),
                               QStringLiteral("line 5: action c: --icon needs an image path starting with / or ~/"),
                               QStringLiteral("line 6: action d needs a program to run"),
                               QStringLiteral("line 8: action e is already defined on line 7"),
                               QStringLiteral("line 9: menu: no item or action named nope"),
                               QStringLiteral("line 10: menu lists open twice"),
                               QStringLiteral("line 11: map bn: no action named nope"),
                           }));
        QCOMPARE(r.notes, (QStringList{
                              QStringLiteral("line 13: menu replaces the one on line 12"),
                              QStringLiteral("line 13: menu leaves out e; list them or add `actions`"),
                          }));
        QString problem;
        const Action a = actions::parse(CommandRegistry::split(QStringLiteral("x 'My X' --icon ~/x.svg --files-only --copy-output ~/bin/x --confirm ~/y")), &problem);
        QCOMPARE(problem, QString());
        QCOMPARE(a.icon, QDir::homePath() + QStringLiteral("/x.svg"));
        QVERIFY(a.filesOnly && a.copyOutput && !a.confirm); // options end where the program starts
        QCOMPARE(a.command, (QStringList{QDir::homePath() + QStringLiteral("/bin/x"), QStringLiteral("--confirm"), QDir::homePath() + QStringLiteral("/y")}));
    }

    void contextMenuFollowsTheConfig() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        const int file = rowOf(w, QStringLiteral("file2.txt")), folder = rowOf(w, QStringLiteral("alpha"));
        const QStringList before = {QStringLiteral("Open"), QStringLiteral("Open With"), QStringLiteral("|"), QStringLiteral("Copy"),
                                    QStringLiteral("Cut"), QStringLiteral("Paste"), QStringLiteral("|"), QStringLiteral("Rename…"),
                                    QStringLiteral("Move to Trash"), QStringLiteral("Copy Path"), QStringLiteral("|"),
                                    QStringLiteral("New Folder…"), QStringLiteral("New File…"), QStringLiteral("Open Terminal Here"),
                                    QStringLiteral("Show Hidden Files"), QStringLiteral("|"), QStringLiteral("Properties")};
        QCOMPARE(menuLabels(w, file), before);
        QCOMPARE(menuLabels(w, -1), (QStringList{QStringLiteral("Paste"), QStringLiteral("|"), QStringLiteral("New Folder…"),
                                                 QStringLiteral("New File…"), QStringLiteral("Open Terminal Here"),
                                                 QStringLiteral("Show Hidden Files")}));

        const QString svg = m_root.path() + QStringLiteral("/share.svg");
        writeFile(svg, "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24'><path fill='currentColor' d='M2 2h20v20H2z'/></svg>");
        w.runCommandLine(QStringLiteral("map bs run-action share"));
        w.runCommandLine(QStringLiteral("action share 'Share & go' --files-only --icon %1 share-it").arg(svg));
        w.runCommandLine(QStringLiteral("action nas 'Send to NAS' send-it"));
        QCOMPARE(w.keymap()->binding(QStringLiteral("bs"))->description, QStringLiteral("Share & go"));
        QCOMPARE(menuLabels(w, file).mid(0, 6), (QStringList{QStringLiteral("Open"), QStringLiteral("Open With"), QStringLiteral("|"),
                                                             QStringLiteral("Share && go"), QStringLiteral("Send to NAS"), QStringLiteral("|")}));
        QVERIFY(!menuLabels(w, -1).contains(QStringLiteral("Send to NAS")));
        withContextMenu(w, file, [](QMenu *menu) {
            QVERIFY(menu->actions()[3]->isEnabled());
            QVERIFY(menu->actions()[3]->text().endsWith(QStringLiteral("\tbs")));
            const QImage image = menu->actions()[3]->icon().pixmap(16).toImage();
            QCOMPARE(image.pixelColor(image.rect().center()).rgb(), Theme::p().text.rgb());
            QVERIFY(menu->actions()[4]->icon().isNull());
        });
        withContextMenu(w, folder, [](QMenu *menu) {
            QCOMPARE(menu->actions()[2]->text().section(u'\t', 0, 0), QStringLiteral("Share && go"));
            QVERIFY(!menu->actions()[2]->isEnabled());
            QVERIFY(menu->actions()[3]->isEnabled());
        });

        // Placed by name, the rest through `actions`, stray dividers dropped.
        w.runCommandLine(QStringLiteral("menu | nas | open-with | | copy actions |"));
        QCOMPARE(menuLabels(w, folder), (QStringList{QStringLiteral("Send to NAS"), QStringLiteral("|"), QStringLiteral("Copy"), QStringLiteral("Share && go")}));
        w.runCommandLine(QStringLiteral("menu bogus"));
        QCOMPARE(w.statusBar()->message(), QStringLiteral("menu: no item or action named bogus"));
        QCOMPARE(menuLabels(w, folder).size(), 4);

        // The palette finds actions by label.
        key(w, Qt::Key_K, Qt::ControlModifier);
        keys(w, QStringLiteral("send to nas"));
        QCOMPARE(w.picker()->items().first().description, QStringLiteral("run-action nas"));
        key(w, Qt::Key_Escape);
        w.setChooser(ChooserRequest{}, [](const ChooserResult &) {});
        QCOMPARE(menuLabels(w, folder), QStringList{QStringLiteral("Copy")});
        for (const char *query : {"run-action", "send to nas", "share"}) {
            key(w, Qt::Key_K, Qt::ControlModifier);
            keys(w, QLatin1String(query));
            for (const PickerItem &item : w.picker()->items())
                QVERIFY2(!item.description.startsWith(QLatin1String("run-action")), qPrintable(item.description));
            key(w, Qt::Key_Escape);
        }
    }

    void actionIconsKeepTheirColors() {
        const QString svg = m_root.path() + QStringLiteral("/colors.svg");
        writeFile(svg, "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 2 1'><path fill='#f00' d='M0 0h1v1H0z'/><path fill='#00f' d='M1 0h1v1H1z'/></svg>");
        const QImage image = actions::icon(svg, 16, 2, Qt::white).pixmap(QSize(16, 16), 2.0).toImage();
        QCOMPARE(image.width(), 32);
        QCOMPARE(image.pixelColor(4, image.height() / 2), QColor(Qt::red));
        QCOMPARE(image.pixelColor(28, image.height() / 2), QColor(Qt::blue));
        QVERIFY(actions::icon(m_root.path() + QStringLiteral("/none.svg"), 16, 1, Qt::white).isNull());
    }

    void actionsRunOnTheSelection() {
        const QString base = makeTree();
        const QString odd = base + QStringLiteral("/$(touch pwned) 'a' \"b\".txt");
        writeFile(odd);
        const QString seen = m_root.path() + QStringLiteral("/seen");
        const QString show = script(QStringLiteral("show"), "pwd > '" + seen.toUtf8() + "'; printf '%s\\n' \"$@\" >> '" + seen.toUtf8() + "'\n");
        MainWindow w(base, false);
        w.show();
        w.activateWindow();
        QVERIFY(QTest::qWaitForWindowActive(&w));
        QTRY_VERIFY(w.isIdle());
        w.runCommandLine(QStringLiteral("action show Show %1 'two words'").arg(show));
        w.marks()->add({odd, base + QStringLiteral("/alpha")});
        w.runCommandLine(QStringLiteral("run-action show"));
        QTRY_COMPARE(w.statusBar()->message(), QStringLiteral("Show: done"));
        const QStringList got = readAll(seen).split(u'\n', Qt::SkipEmptyParts);
        QCOMPARE(QFileInfo(got.value(0)).canonicalFilePath(), QFileInfo(base).canonicalFilePath());
        QCOMPARE(got.value(1), QStringLiteral("two words"));
        QCOMPARE(QSet<QString>(got.begin() + 2, got.end()), (QSet<QString>{odd, base + QStringLiteral("/alpha")}));
        QVERIFY(!QFile::exists(base + QStringLiteral("/pwned")));

        // The menu's action keeps the file it was opened on, though the row now holds another.
        w.marks()->clear();
        QFile::remove(seen);
        withContextMenu(w, rowOf(w, QStringLiteral("file2.txt")), [&](QMenu *menu) {
            QVERIFY(QFile::rename(base + QStringLiteral("/file2.txt"), base + QStringLiteral("/zz.txt")));
            w.currentModel()->reload();
            QTRY_COMPARE(rowOf(w, QStringLiteral("file2.txt")), -1);
            QTRY_VERIFY(currentName(w) != QLatin1String("file2.txt"));
            for (QAction *a : menu->actions())
                if (a->text() == QLatin1String("Show"))
                    a->trigger();
        });
        QTRY_VERIFY(readAll(seen).endsWith(QStringLiteral("/file2.txt\n")));
        QTRY_COMPARE(launcher::runningCount(), 0);
        QVERIFY(QFile::rename(base + QStringLiteral("/zz.txt"), base + QStringLiteral("/file2.txt")));
        w.marks()->add({base + QStringLiteral("/alpha")});

        // --files-only refuses the folder, and --confirm waits for y.
        QFile::remove(seen);
        w.runCommandLine(QStringLiteral("action show Show --files-only --confirm %1").arg(show));
        w.runCommandLine(QStringLiteral("run-action show"));
        QCOMPARE(w.statusBar()->message(), QStringLiteral("Show takes files, not folders"));
        w.marks()->clear();
        w.marks()->add({base + QStringLiteral("/file2.txt")});
        w.runCommandLine(QStringLiteral("run-action show"));
        QCOMPARE(w.picker()->header(), QStringLiteral("Show?"));
        keys(w, QStringLiteral("n"));
        QCOMPARE(w.statusBar()->message(), QStringLiteral("Show cancelled"));
        QCOMPARE(launcher::runningCount(), 0);
        w.runCommandLine(QStringLiteral("run-action show"));
        keys(w, QStringLiteral("y"));
        QCOMPARE(launcher::runningCount(), 1);
        QTRY_VERIFY(readAll(seen).endsWith(QStringLiteral("/file2.txt\n")));
        QTRY_COMPARE(launcher::runningCount(), 0);
    }

    void actionOutputIsCopied() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        w.activateWindow();
        QVERIFY(QTest::qWaitForWindowActive(&w));
        QTRY_VERIFY(w.isIdle());
        const QString link = script(QStringLiteral("link"), "echo https://example.com/a\n");
        w.runCommandLine(QStringLiteral("action link Link --copy-output %1").arg(link));
        w.runCommandLine(QStringLiteral("run-action link"));
        QTRY_COMPARE(w.statusBar()->message(), QStringLiteral("Link: link copied"));
        QCOMPARE(QGuiApplication::clipboard()->text(), QStringLiteral("https://example.com/a"));

        // In another window the copy waits until this one is active again.
        QGuiApplication::clipboard()->setText(QStringLiteral("mine"));
        QWidget other;
        other.show();
        other.activateWindow();
        QVERIFY(QTest::qWaitForWindowActive(&other));
        w.runCommandLine(QStringLiteral("run-action link"));
        QTRY_COMPARE(w.statusBar()->message(), QStringLiteral("Link: done, copies when you return here"));
        QCOMPARE(QGuiApplication::clipboard()->text(), QStringLiteral("mine"));
        w.activateWindow();
        QTRY_COMPARE(QGuiApplication::clipboard()->text(), QStringLiteral("https://example.com/a"));

        w.runCommandLine(QStringLiteral("action quiet Quiet --copy-output %1").arg(script(QStringLiteral("quiet"), "exit 0\n")));
        w.runCommandLine(QStringLiteral("run-action quiet"));
        QTRY_COMPARE(w.statusBar()->message(), QStringLiteral("Quiet: done, but it printed nothing to copy"));
        w.runCommandLine(QStringLiteral("action loud Loud --copy-output %1").arg(script(QStringLiteral("loud"), "echo text; head -c 1100000 /dev/zero | tr '\\0' ' '\n")));
        w.runCommandLine(QStringLiteral("run-action loud"));
        QTRY_COMPARE(w.statusBar()->message(), QStringLiteral("Loud: done, but it printed too much to copy"));
        QCOMPARE(QGuiApplication::clipboard()->text(), QStringLiteral("https://example.com/a"));
    }

    void failedActionsShowACard() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        const QString fail = script(QStringLiteral("fail"), "echo unrelated\nfor i in 1 2 3 4 5 6; do echo step $i >&2; done\nprintf '\\033[31mno route\\033[0m\\n' >&2\nexit 3\n");
        w.runCommandLine(QStringLiteral("action fail Send %1").arg(fail));
        w.runCommandLine(QStringLiteral("run-action fail"));
        QTRY_VERIFY(w.failureCard()->isVisible());
        QCOMPARE(w.failureCard()->title(), QStringLiteral("Send failed"));
        QCOMPARE(w.failureCard()->lines(), (QStringList{QStringLiteral("step 2"), QStringLiteral("step 3"), QStringLiteral("step 4"),
                                                        QStringLiteral("step 5"), QStringLiteral("step 6"), QStringLiteral("no route")}));
        QVERIFY(w.rect().contains(w.failureCard()->geometry()));
        // A stray escape stays on its line, and a long line keeps its end.
        w.failureCard()->setContent(QStringLiteral("t"), {}, QStringLiteral("odd \x1b]name\n") + QString(500, u'x') + QStringLiteral(" permission denied"));
        QCOMPARE(w.failureCard()->lines().size(), 2);
        QVERIFY(w.failureCard()->lines().last().endsWith(QStringLiteral("x permission denied")));
        w.resize(240, 200);
        QVERIFY(w.failureCard()->width() <= w.width());
        w.failureCard()->grab();
        // Esc closes the card before it touches the marks.
        w.marks()->add({base + QStringLiteral("/file2.txt")});
        key(w, Qt::Key_Escape);
        QVERIFY(!w.failureCard()->isVisible());
        QCOMPARE(w.marks()->size(), 1);

        launcher::setRunFilter({});
        const auto restore = qScopeGuard([this] {
            launcher::setRunFilter([this](const QString &program, const QStringList &args, const QString &) {
                m_launches << (QStringList{program} + args);
                return program.startsWith(m_root.path() + u'/');
            });
        });
        w.runCommandLine(QStringLiteral("action gone Gone scout-no-such-program"));
        w.runCommandLine(QStringLiteral("run-action gone"));
        QVERIFY(w.failureCard()->isVisible());
        QCOMPARE(w.failureCard()->lines(), QStringList{QStringLiteral("scout-no-such-program isn't on scout's PATH")});
    }

    void actionsOutliveTheirWindow() {
        const QString base = makeTree();
        const QString go = base + QStringLiteral("/go"), done = base + QStringLiteral("/done");
        const QString slow = script(QStringLiteral("slow"), "while [ ! -e \"$1\" ]; do sleep 0.05; done\necho out\necho err >&2\ntouch \"$2\"\n");
        auto *w = new MainWindow(base, false);
        w->show();
        QTRY_VERIFY(w->isIdle());
        w->runCommandLine(QStringLiteral("action slow Slow %1 %2 %3").arg(slow, go, done));
        w->runCommandLine(QStringLiteral("run-action slow"));
        QCOMPARE(launcher::runningCount(), 1);
        delete w;
        QVERIFY(!QFile::exists(done));
        writeFile(go);
        QTRY_VERIFY(QFile::exists(done));
        QTRY_COMPARE(launcher::runningCount(), 0);
    }

    void logWritesLinesAndRotates() {
        const QString path = m_root.path() + QStringLiteral("/log-rotate/scout.log");
        QVERIFY(logging::open(path, 4096));
        logging::info(QStringLiteral("first line"));
        logging::warning(QStringLiteral("two\nlines"));
        const QString first = readAll(path);
        const QString pid = QString::number(QCoreApplication::applicationPid());
        QVERIFY2(first.contains(QRegularExpression(QStringLiteral("^\\d{4}-\\d\\d-\\d\\d \\d\\d:\\d\\d:\\d\\d\\.\\d{3} \\[%1\\] I first line\n").arg(pid))),
                 qPrintable(first));
        QVERIFY(first.contains(QStringLiteral("] W two\n    lines\n")));
        for (int i = 0; i < 100; ++i)
            logging::info(QStringLiteral("filler %1 ").arg(i) + QString(60, u'x'));
        logging::info(QStringLiteral("last line"));
        logging::close();
        QVERIFY(QFile::exists(path + QStringLiteral(".1")));
        QVERIFY(!QFile::exists(path + QStringLiteral(".2")));
        QVERIFY(QFileInfo(path).size() <= 4096 + 200);
        QVERIFY(QFileInfo(path + QStringLiteral(".1")).size() >= 4096);
        QVERIFY(readAll(path).contains(QStringLiteral("last line")));
        QVERIFY(!readAll(path).contains(QStringLiteral("first line")));
        // Nothing is written once closed.
        logging::info(QStringLiteral("after close"));
        QVERIFY(!readAll(path).contains(QStringLiteral("after close")));
    }

    void statusErrorsTasksAndClosesAreLogged() {
        const QString path = m_root.path() + QStringLiteral("/log-window/scout.log");
        QVERIFY(logging::open(path));
        const QString base = makeTree();
        auto *w = new MainWindow(base, false);
        w->show();
        QTRY_VERIFY(w->isIdle());
        w->runCommandLine(QStringLiteral("cd /no/such/folder"));
        QVERIFY(readAll(path).contains(QStringLiteral("] E no such directory: /no/such/folder")));
        w->tasks()->start(Task::Copy, {base + QStringLiteral("/missing")}, base + QStringLiteral("/beta"));
        QTRY_VERIFY(readAll(path).contains(QStringLiteral("] E task failed: Copying missing to beta")));

        w->runCommandLine(QStringLiteral("new-tab ") + base + QStringLiteral("/alpha"));
        QTRY_VERIFY(w->isIdle());
        keys(*w, QStringLiteral("q"));
        QVERIFY(readAll(path).contains(QStringLiteral("tab 2 of 2 closed by close-tab (key q): ") + base + QStringLiteral("/alpha")));
        key(*w, Qt::Key_W, Qt::ControlModifier);
        QVERIFY(!w->isVisible());
        QVERIFY(readAll(path).contains(QStringLiteral("window closed by close-tab on the last tab (key <C-w>): ") + base));
        w->show();
        w->runCommandLine(QStringLiteral("quit"));
        QVERIFY(readAll(path).contains(QStringLiteral("window closed by quit (command)")));
        w->show();
        w->close();
        QVERIFY(readAll(path).contains(QStringLiteral("window closed by the window manager")));
        delete w;
        logging::close();
    }

    void crashHandlerLogsSignalAndBacktrace() {
        char line[160];
        // 2026-10-28 23:20:01.234 UTC, shown at UTC-4.
        const size_t n = logging::formatSignal(line, sizeof line, SIGSEGV, 4242, 1793229601234LL, -4 * 3600);
        QCOMPARE(QByteArray(line, int(n)), QByteArray("2026-10-28 19:20:01.234 [4242] F crash: signal 11 (SIGSEGV), backtrace follows\n"));
        QVERIFY(logging::formatSignal(line, 12, SIGTERM, 1, 0, 0) == 11);

        const QString path = m_root.path() + QStringLiteral("/log-crash/scout.log");
        QProcess child;
        child.start(QCoreApplication::applicationFilePath(), {QStringLiteral("--crash-child"), path});
        QVERIFY(child.waitForFinished(30000));
        QCOMPARE(child.exitStatus(), QProcess::CrashExit);
        const QString log = readAll(path);
        QVERIFY2(log.contains(QStringLiteral("I about to crash")), qPrintable(log));
        QVERIFY2(log.contains(QStringLiteral("] F crash: signal 11 (SIGSEGV), backtrace follows")), qPrintable(log));
        // backtrace_symbols_fd lines: "binary(symbol+0x..) [0x...]".
        QVERIFY2(log.contains(QStringLiteral("scout_tests(")) && log.contains(QStringLiteral(") [0x")), qPrintable(log));
    }

    void debugReportRedactsHomePaths() {
        const QString home = QStringLiteral("/home/you");
        const QStringList keep = {home + QStringLiteral("/.config/scout/scout.conf")};
        auto redact = [&](const char *text) { return report::redactHome(QString::fromUtf8(text), home, keep); };
        QCOMPARE(redact("window closed by q: /home/you/My Docs (2 tabs)"), QStringLiteral("window closed by q: ~/… (2 tabs)"));
        QCOMPARE(redact("task failed: Copying a (/home/you/a b.txt, /home/you/c)"), QStringLiteral("task failed: Copying a (~/…)"));
        QCOMPARE(redact("can't read /home/you/tax 2025.pdf: Permission denied"), QStringLiteral("can't read ~/…: Permission denied"));
        QCOMPARE(redact("args [/home/you, /home/you/x]"), QStringLiteral("args [~, ~/…]"));
        QCOMPARE(redact("args [/home/you/Clients (2026)/Acme/Payroll]"), QStringLiteral("args [~/…]"));
        QCOMPARE(redact("args [/home/you/Tony's clients/Acme/Payroll]"), QStringLiteral("args [~/…]"));
        QCOMPARE(redact("args [file:///home/you/Documents/private%20stuff/project]"), QStringLiteral("args [file://~/…]"));
        QCOMPARE(redact("window for /home/you/x (1 items)\nnext /home/you/y"), QStringLiteral("window for ~/… (1 items)\nnext ~/…"));
        QCOMPARE(redact("/home/you/repos/scout/build/scout(main+0x2) [0x1]"), QStringLiteral("~/…(main+0x2) [0x1]"));
        QCOMPARE(redact("line 2: map gw cd ~/work, then cd ~"), QStringLiteral("line 2: map gw cd ~/…, then cd ~"));
        QCOMPARE(redact("config: /home/you/.config/scout/scout.conf"), QStringLiteral("config: ~/.config/scout/scout.conf"));
        QCOMPARE(redact("config: ~/.config/scout/scout.conf.bak"), QStringLiteral("config: ~/…"));
        QCOMPARE(redact("/home/you/.config/scout/scout.conf (old)/Clients/Acme"), QStringLiteral("~/…"));
        QCOMPARE(report::redactHome(QStringLiteral("args [file:///home/you%20space/Clients/Acme]"), QStringLiteral("/home/you space"), {}),
                 QStringLiteral("args [file://~/…]"));
        QCOMPARE(report::redactHome(QStringLiteral("args [file:///home/you%25/Clients/Acme]"), QStringLiteral("/home/you%"), {}),
                 QStringLiteral("args [file://~/…]"));
        QCOMPARE(redact("reading /home/you/.config/scout/scout.conf with ``` inside"),
                 QStringLiteral("reading ~/.config/scout/scout.conf with ``` inside"));
        QCOMPARE(redact("reading /home/you/.config/scout/scout.conf with /home/you/a b"), QStringLiteral("reading ~/…"));
        QCOMPARE(redact("/home/youth/x /nix/store/home/you/x a~/b"), QStringLiteral("/home/youth/x /nix/store/home/you/x a~/b"));
    }

    void debugReportSectionsCrashTraceAndMissingLog() {
        const QString home = m_root.path() + QStringLiteral("/report-home");
        const report::Environment env{QStringLiteral("wayland"), QStringLiteral("niri"), QString(), home,
                                      home + QStringLiteral("/.config/scout/scout.conf"),
                                      home + QStringLiteral("/.local/state/scout/scout.log")};
        const MainWindow w(m_root.path(), false);
        auto build = [&] {
            const QString r = report::build(env, w.commands(), w.defaultKeys());
            [&] { QVERIFY2(!r.contains(home), qPrintable(r)); }();
            return r;
        };

        QString r = build();
        QVERIFY2(r.startsWith(QStringLiteral("```text\nscout %1\nQt %2").arg(logging::versionString(), QLatin1String(qVersion()))), qPrintable(r));
        QVERIFY(r.endsWith(QStringLiteral("\n```\n")));
        QVERIFY2(r.contains(QStringLiteral("\nplatform: wayland\nXDG_CURRENT_DESKTOP: niri\nXDG_SESSION_TYPE: (unset)\n\n")), qPrintable(r));
        QVERIFY2(r.contains(QStringLiteral("\nconfig: none at ~/.config/scout/scout.conf, so scout uses its defaults\n")), qPrintable(r));
        QVERIFY2(r.contains(QStringLiteral("\nlog: none at ~/.local/state/scout/scout.log\n")), qPrintable(r));
        QVERIFY(!r.contains(QStringLiteral("crash")));

        writeFile(env.configPath, "bogus\nunmap gr\n");
        auto line = [](int pid, const QString &text) {
            return QStringLiteral("2026-10-28 19:20:01.234 [%1] %2\n").arg(pid).arg(text).toUtf8();
        };
        const QByteArray crash = line(7, QStringLiteral("F crash: signal 11 (SIGSEGV), backtrace follows")) +
                                 "/nix/store/abc-scout/bin/scout(_ZN10MainWindow4tickEv+0x1a) [0x401000]\n" +
                                 (home + QStringLiteral("/repos/scout/build/scout(main+0x2) [0x402000]\n")).toUtf8();
        QByteArray log = line(7, QStringLiteral("I scout 0.3.2 (abc1234) starting: mode window, platform xcb, args []")) + crash;
        for (int i = 0; i < 60; ++i)
            log += line(8, QStringLiteral("I filler %1").arg(i));
        log += line(8, QStringLiteral("E can't read %1/Secret Plans/tax 2025.pdf: Permission denied").arg(home));
        log += line(8, QStringLiteral("I reading %1 with ``` inside").arg(env.configPath));
        writeFile(env.logPath, log);
        r = build();
        QVERIFY2(r.startsWith(QStringLiteral("````text\n")) && r.endsWith(QStringLiteral("\n````\n")), qPrintable(r));
        QVERIFY2(r.contains(QStringLiteral("\nplatform: wayland, xcb at the last start in scout.log\n")), qPrintable(r));
        QVERIFY2(r.contains(QStringLiteral("\nconfig: ~/.config/scout/scout.conf\n1 error, 1 note\n  line 1: unknown command bogus\n\n")),
                 qPrintable(r));
        QVERIFY2(r.contains(QStringLiteral("\nlog: ~/.local/state/scout/scout.log, last 50 lines\n")), qPrintable(r));
        QVERIFY(r.contains(QStringLiteral("] I filler 12\n")));
        QVERIFY(!r.contains(QStringLiteral("] I filler 11\n")));
        QVERIFY2(r.contains(QStringLiteral("] E can't read ~/…: Permission denied\n")), qPrintable(r));
        QVERIFY(!r.contains(QStringLiteral("Secret")));
        QVERIFY(r.contains(QStringLiteral("] I reading ~/.config/scout/scout.conf with ``` inside\n")));
        const QString trace = QStringLiteral("\nmost recent crash, from ~/.local/state/scout/scout.log line 2:\n"
                                             "2026-10-28 19:20:01.234 [7] F crash: signal 11 (SIGSEGV), backtrace follows\n"
                                             "/nix/store/abc-scout/bin/scout(_ZN10MainWindow4tickEv+0x1a) [0x401000]\n"
                                             "~/…(main+0x2) [0x402000]\n````\n");
        QVERIFY2(r.endsWith(trace), qPrintable(r));

        // A crash among the last lines is shown there, once.
        QFile f(env.logPath);
        QVERIFY(f.open(QIODevice::Append));
        f.write(line(9, QStringLiteral("F crash: signal 6 (SIGABRT), backtrace follows")) + "scout(+0x1) [0x1]\n" + line(10, QStringLiteral("I after")));
        f.close();
        r = build();
        QCOMPARE(r.count(QStringLiteral("F crash")), 1);
        QVERIFY(r.contains(QStringLiteral("] F crash: signal 6 (SIGABRT), backtrace follows\nscout(+0x1) [0x1]\n")));
        QVERIFY(!r.contains(QStringLiteral("most recent crash")));

        // After a rotation the crash may only be in scout.log.1.
        QVERIFY(QFile::rename(env.logPath, env.logPath + QStringLiteral(".1")));
        writeFile(env.logPath, line(11, QStringLiteral("I fresh")));
        r = build();
        QVERIFY2(r.contains(QStringLiteral("\nlog: ~/.local/state/scout/scout.log, last 1 line\n")), qPrintable(r));
        QVERIFY2(r.contains(QStringLiteral("\nmost recent crash, from ~/.local/state/scout/scout.log.1 line 67:\n"
                                           "2026-10-28 19:20:01.234 [9] F crash: signal 6 (SIGABRT), backtrace follows\nscout(+0x1) [0x1]\n```\n")),
                 qPrintable(r));

        // When the last 50 lines start inside the crash shown below, its frames aren't repeated.
        auto crashWithFrames = [&](int pid, int frames) {
            QByteArray out = line(pid, QStringLiteral("F crash: signal 11 (SIGSEGV), backtrace follows"));
            for (int i = 0; i < frames; ++i)
                out += QStringLiteral("scout(frame%1_%2+0x1) [0x1]\n").arg(pid).arg(i).toUtf8();
            return out;
        };
        log = line(12, QStringLiteral("I start")) + crashWithFrames(12, 10);
        for (int i = 0; i < 45; ++i)
            log += line(13, QStringLiteral("I after %1").arg(i));
        writeFile(env.logPath, log);
        r = build();
        QVERIFY2(r.contains(QStringLiteral("\nlog: ~/.local/state/scout/scout.log, last 45 lines\n2026-10-28 19:20:01.234 [13] I after 0\n")),
                 qPrintable(r));
        QCOMPARE(r.count(QStringLiteral("frame12_9")), 1);
        QVERIFY2(r.contains(QStringLiteral("\nmost recent crash, from ~/.local/state/scout/scout.log line 2:\n")), qPrintable(r));

        // An older crash's frames stay: nothing else in the report shows them.
        log = line(14, QStringLiteral("I start")) + crashWithFrames(14, 10);
        for (int i = 0; i < 44; ++i)
            log += line(15, QStringLiteral("I after %1").arg(i));
        log += crashWithFrames(15, 1);
        writeFile(env.logPath, log);
        r = build();
        QVERIFY2(r.contains(QStringLiteral("\nlog: ~/.local/state/scout/scout.log, last 50 lines\nscout(frame14_6+0x1) [0x1]\n")), qPrintable(r));
        QVERIFY(r.contains(QStringLiteral("scout(frame15_0+0x1) [0x1]\n```\n")));
        QVERIFY(!r.contains(QStringLiteral("most recent crash")));
    }

    void debugReportFromCommandLineAndPalette() {
        QProcess p;
        QProcessEnvironment env = QProcessEnvironment::systemEnvironment();
        for (const char *name : {"WAYLAND_DISPLAY", "DISPLAY", "QT_QPA_PLATFORM"})
            env.remove(QLatin1String(name));
        const QString state = m_root.path() + QStringLiteral("/report-cli/state");
        env.insert(QStringLiteral("XDG_CONFIG_HOME"), m_root.path() + QStringLiteral("/report-cli/config"));
        env.insert(QStringLiteral("XDG_STATE_HOME"), state);
        p.setProcessEnvironment(env);
        p.start(QCoreApplication::applicationDirPath() + QStringLiteral("/scout"), {QStringLiteral("--report")});
        QVERIFY(p.waitForFinished(60000));
        const QString out = QString::fromUtf8(p.readAllStandardOutput());
        QCOMPARE(p.exitStatus(), QProcess::NormalExit);
        QVERIFY2(p.exitCode() == 0, qPrintable(QString::fromUtf8(p.readAllStandardError())));
        QVERIFY2(out.startsWith(QStringLiteral("```text\nscout ")) && out.endsWith(QStringLiteral("\n```\n")), qPrintable(out));
        QVERIFY2(out.contains(QStringLiteral("\nplatform: Qt's default requested (--report runs without a display)\n")), qPrintable(out));
        QVERIFY2(out.contains(QStringLiteral("\nconfig: none at ")) && out.contains(QStringLiteral("\nlog: none at ")), qPrintable(out));
        QVERIFY(!QFileInfo::exists(state));

        MainWindow w(m_root.path(), false);
        w.runCommandLine(QStringLiteral("copy-debug-report"));
        const QString copied = QGuiApplication::clipboard()->text();
        QVERIFY2(copied.startsWith(QStringLiteral("```text\nscout ")), qPrintable(copied));
        QVERIFY2(copied.contains(QStringLiteral("\nplatform: %1\n").arg(QGuiApplication::platformName())), qPrintable(copied));
    }

    void deletingAFolderKeepsFilesMovedIntoIt() {
        const QString base = makeTree(), doomed = base + QStringLiteral("/doomed");
        for (const char *sub : {"/one", "/two"})
            writeFile(doomed + QLatin1String(sub) + QStringLiteral("/old.txt"));
        writeFile(base + QStringLiteral("/first.txt"));
        writeFile(base + QStringLiteral("/second.txt"));
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        const auto open = qScopeGuard([] { unlinkGate.closed = false; });
        unlinkGate.closed = true;
        Task *remove = tasks.start(Task::Delete, {doomed});
        QTRY_COMPARE(unlinkGate.waiting.load(), 1);
        // The delete is in one of the two folders and has yet to list the other.
        Task *first = tasks.start(Task::Move, {base + QStringLiteral("/first.txt")}, doomed + QStringLiteral("/one"));
        Task *second = tasks.start(Task::Move, {base + QStringLiteral("/second.txt")}, doomed + QStringLiteral("/two"));
        QTest::qWait(300);
        unlinkGate.closed = false;
        QTRY_COMPARE(finished.size(), 3);
        QVERIFY(QFile::exists(base + QStringLiteral("/first.txt")) || QFile::exists(doomed + QStringLiteral("/one/first.txt")));
        QVERIFY(QFile::exists(base + QStringLiteral("/second.txt")) || QFile::exists(doomed + QStringLiteral("/two/second.txt")));
        QCOMPARE(remove->progress().state, Task::Done);
        QVERIFY(!QFileInfo::exists(doomed));
        for (const Task *move : {first, second}) {
            QCOMPARE(move->progress().state, Task::Failed);
            QVERIFY(move->progress().errors.value(0).contains(QStringLiteral("no such folder")));
        }
    }

    void waitingTasksLetOthersPassAndCanBeCancelled() {
        const QString base = makeTree(), beta = base + QStringLiteral("/beta");
        QDir().mkpath(base + QStringLiteral("/gamma"));
        TaskManager tasks, otherWindow;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        const auto open = qScopeGuard([] { copyGate.closed = false; });
        copyGate.closed = true;
        Task *copy = tasks.start(Task::Copy, {base + QStringLiteral("/alpha")}, beta);
        QTRY_COMPARE(copyGate.waiting.load(), 1);
        Task *remove = otherWindow.start(Task::Delete, {beta});
        Task *cancelled = tasks.start(Task::Trash, {beta});
        Task *unrelated = tasks.start(Task::Move, {base + QStringLiteral("/notes.md")}, base + QStringLiteral("/gamma"));
        QTRY_COMPARE(unrelated->progress().state, Task::Done);
        QCOMPARE(remove->progress().state, Task::Running);
        QVERIFY(remove->progress().current.contains(QStringLiteral("waiting")));
        cancelled->cancel();
        QTRY_COMPARE(cancelled->progress().state, Task::Cancelled);
        QCOMPARE(copy->progress().state, Task::Running);
        QVERIFY(QFileInfo::exists(beta));
        copyGate.closed = false;
        QTRY_COMPARE(remove->progress().state, Task::Done);
        QCOMPARE(copy->progress().state, Task::Done);
        QVERIFY(!QFileInfo::exists(beta));
        QTRY_COMPARE(finished.size(), 3);
    }

    void aWaitingTaskLeavesReplacedFilesAlone() {
        const QString base = makeTree(), pkg = base + QStringLiteral("/beta/pkg");
        writeFile(pkg + QStringLiteral("/old.txt"));
        writeFile(base + QStringLiteral("/new/pkg/new.txt"));
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        const auto open = qScopeGuard([] { unlinkGate.closed = false; });
        unlinkGate.closed = true;
        tasks.start(Task::Delete, {pkg});
        QTRY_COMPARE(unlinkGate.waiting.load(), 1);
        Task *move = tasks.start(Task::Move, {base + QStringLiteral("/new/pkg")}, base + QStringLiteral("/beta"));
        // Given while the old folder was still there.
        Task *again = tasks.start(Task::Delete, {pkg});
        QTest::qWait(300);
        unlinkGate.closed = false;
        QTRY_COMPARE(finished.size(), 3);
        QCOMPARE(move->progress().state, Task::Done);
        QVERIFY(QFile::exists(pkg + QStringLiteral("/new.txt")));
        QCOMPARE(again->progress().state, Task::Failed);
        QVERIFY(again->progress().errors.value(0).contains(QStringLiteral("changed while waiting")));
    }

    void queuedDeleteLeavesANewerFileAlone() {
        const QString base = makeTree(), path = base + QStringLiteral("/beta/doc.txt");
        writeFile(base + QStringLiteral("/doc.txt"));
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        const auto open = qScopeGuard([] { copyGate.closed = false; });
        copyGate.closed = true;
        tasks.start(Task::Copy, {base + QStringLiteral("/doc.txt")}, base + QStringLiteral("/beta"));
        QTRY_COMPARE(copyGate.waiting.load(), 1);
        // For a file that was listed but is gone already; the copy takes its name.
        Task *remove = tasks.start(Task::Delete, {path});
        copyGate.closed = false;
        QTRY_COMPARE(finished.size(), 2);
        QCOMPARE(remove->progress().state, Task::Failed);
        QVERIFY(QFile::exists(path));
    }

    void closingAWindowKeepsOtherWindowsTasks() {
        const QString base = makeTree();
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        const auto open = qScopeGuard([] { copyGate.closed = false; });
        copyGate.closed = true;
        tasks.start(Task::Copy, {base + QStringLiteral("/file2.txt")}, base + QStringLiteral("/alpha"));
        tasks.start(Task::Copy, {base + QStringLiteral("/file10.txt")}, base + QStringLiteral("/alpha"));
        QTRY_COMPARE(copyGate.waiting.load(), 2);
        tasks.start(Task::Move, {base + QStringLiteral("/notes.md")}, base + QStringLiteral("/beta"));
        QElapsedTimer clock;
        clock.start();
        { TaskManager closed; }
        QVERIFY(clock.elapsed() < 4000);
        copyGate.closed = false;
        QTRY_COMPARE(finished.size(), 3);
        QVERIFY(QFile::exists(base + QStringLiteral("/beta/notes.md")));
    }

    void renamesLeaveFilesOfUnfinishedTasksAlone() {
        const QString base = makeTree();
        MainWindow w(base, false), other(base, false);
        w.show();
        other.show();
        QTRY_VERIFY(w.isIdle() && other.isIdle());
        w.cd(base, QStringLiteral("alpha"));
        QTRY_COMPARE(currentName(w), QStringLiteral("alpha"));
        w.runCommandLine(QStringLiteral("rename a"));
        QTRY_COMPARE(w.undoDepth(), 1);

        QSignalSpy finished(w.tasks(), &TaskManager::taskFinished);
        bool busyWhenFinished = true;
        connect(w.tasks(), &TaskManager::taskFinished, this,
                [&] { busyWhenFinished = bool(TaskManager::busyWith({base + QStringLiteral("/a")})); });
        const auto open = qScopeGuard([] { copyGate.closed = false; });
        copyGate.closed = true;
        w.tasks()->start(Task::Copy, {base + QStringLiteral("/file2.txt")}, base + QStringLiteral("/a"));
        QTRY_COMPARE(copyGate.waiting.load(), 1);
        const auto untouched = [&] {
            return QFileInfo::exists(base + QStringLiteral("/a")) && !QFileInfo::exists(base + QStringLiteral("/b")) &&
                   !QFileInfo::exists(base + QStringLiteral("/alpha")) && QFileInfo::exists(base + QStringLiteral("/file2.txt")) &&
                   QFileInfo::exists(base + QStringLiteral("/file10.txt"));
        };

        // The folder the copy goes into, from this window and from another one.
        for (MainWindow *window : {&w, &other}) {
            window->cd(base, QStringLiteral("a"));
            QTRY_COMPARE(currentName(*window), QStringLiteral("a"));
            window->runCommandLine(QStringLiteral("rename b"));
            QVERIFY(untouched());
            QVERIFY2(window->statusBar()->message().contains(QStringLiteral("while a task is using it")),
                     qPrintable(window->statusBar()->message()));
        }
        // The file being copied.
        w.cd(base, QStringLiteral("file2.txt"));
        QTRY_COMPARE(currentName(w), QStringLiteral("file2.txt"));
        w.runCommandLine(QStringLiteral("rename two.txt"));
        QVERIFY(untouched() && !QFileInfo::exists(base + QStringLiteral("/two.txt")));

        // Undo would rename the folder back.
        w.runCommandLine(QStringLiteral("undo"));
        QVERIFY(untouched());
        QCOMPARE(w.undoDepth(), 1);

        // A bulk rename of which one item is busy renames nothing.
        w.bulkRenameWith([](const QStringList &lines) {
            QStringList out = lines;
            for (QString &l : out)
                if (l == QLatin1String("a"))
                    l = QStringLiteral("b");
                else if (l == QLatin1String("file10.txt"))
                    l = QStringLiteral("ten.txt");
            return out;
        });
        QVERIFY(w.prompt()->isOpen());
        keys(w, QStringLiteral("y"));
        QVERIFY(untouched() && !QFileInfo::exists(base + QStringLiteral("/ten.txt")));
        QVERIFY2(w.statusBar()->message().contains(QStringLiteral("nothing renamed")), qPrintable(w.statusBar()->message()));

        // Neighbors are free.
        w.cd(base, QStringLiteral("notes.md"));
        QTRY_COMPARE(currentName(w), QStringLiteral("notes.md"));
        w.runCommandLine(QStringLiteral("rename notes2.md"));
        QVERIFY(QFileInfo::exists(base + QStringLiteral("/notes2.md")));
        QCOMPARE(w.undoDepth(), 2);

        copyGate.closed = false;
        QTRY_COMPARE(finished.size(), 1);
        QVERIFY(!busyWhenFinished);
        QVERIFY(QFileInfo::exists(base + QStringLiteral("/a/file2.txt")));
        QVERIFY(untouched());
        // Then the rename goes through.
        w.cd(base, QStringLiteral("a"));
        QTRY_COMPARE(currentName(w), QStringLiteral("a"));
        w.runCommandLine(QStringLiteral("rename b"));
        QVERIFY(QFileInfo::exists(base + QStringLiteral("/b/file2.txt")));
    }

    void createsLeavePlacesOfUnfinishedTasksAlone() {
        const QString base = makeTree();
        writeFile(base + QStringLiteral("/beta/keep.txt"));
        MainWindow w(base, false), other(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle() && other.isIdle());
        QSignalSpy finished(other.tasks(), &TaskManager::taskFinished);
        const auto open = qScopeGuard([] {
            copyGate.closed = false;
            unlinkGate.closed = false;
        });
        copyGate.closed = true;
        unlinkGate.closed = true;
        other.tasks()->start(Task::Copy, {base + QStringLiteral("/file2.txt")}, base + QStringLiteral("/alpha"));
        QTRY_COMPARE(copyGate.waiting.load(), 1);
        // The name the copy is going to take, and a neighbor of it.
        w.runCommandLine(QStringLiteral("touch alpha/file2.txt"));
        QVERIFY(w.statusBar()->message().contains(QStringLiteral("while a task is using it")));
        w.runCommandLine(QStringLiteral("touch alpha/neighbor.txt"));
        QVERIFY(QFileInfo::exists(base + QStringLiteral("/alpha/neighbor.txt")));
        other.tasks()->start(Task::Delete, {base + QStringLiteral("/beta")});
        QTRY_COMPARE(unlinkGate.waiting.load(), 1);
        // Waits for the copy into the folder it takes.
        Task *move = other.tasks()->start(Task::Move, {base + QStringLiteral("/alpha")}, base + QStringLiteral("/beta-to-be"));

        for (const char *line : {"touch beta/new.txt", "mkdir beta/sub/deeper", "touch alpha/new.txt", "mkdir alpha/inner/x",
                                 "touch alpha/file2.txt", "create beta-to-be/"}) {
            w.runCommandLine(QLatin1String(line));
            QVERIFY2(w.statusBar()->message().contains(QStringLiteral("while a task is using it")),
                     qPrintable(QLatin1String(line) + QStringLiteral(": ") + w.statusBar()->message()));
        }
        for (const char *made : {"/beta/new.txt", "/beta/sub", "/alpha/new.txt", "/alpha/inner/x", "/alpha/file2.txt", "/beta-to-be"})
            QVERIFY2(!QFileInfo::exists(base + QLatin1String(made)), made);

        // Elsewhere is free.
        w.runCommandLine(QStringLiteral("touch fresh.txt"));
        w.runCommandLine(QStringLiteral("mkdir gamma/sub"));
        QVERIFY(QFileInfo::exists(base + QStringLiteral("/fresh.txt")));
        QVERIFY(QFileInfo(base + QStringLiteral("/gamma/sub")).isDir());

        move->cancel();
        copyGate.closed = false;
        unlinkGate.closed = false;
        QTRY_COMPARE(finished.size(), 3);
        QVERIFY(QFileInfo::exists(base + QStringLiteral("/alpha/file2.txt")));
        QVERIFY(!QFileInfo::exists(base + QStringLiteral("/beta")));
    }

    void renamesSeeThroughSymlinksOfWaitingTasks() {
        const QString base = makeTree();
        QVERIFY(QFile::link(base + QStringLiteral("/alpha"), base + QStringLiteral("/link")));
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        const auto open = qScopeGuard([] { copyGate.closed = false; });
        copyGate.closed = true;
        tasks.start(Task::Copy, {base + QStringLiteral("/file2.txt")}, base + QStringLiteral("/beta"));
        tasks.start(Task::Copy, {base + QStringLiteral("/file10.txt")}, base + QStringLiteral("/beta"));
        QTRY_COMPARE(copyGate.waiting.load(), 2);
        // Has to wait, as two tasks run already.
        Task *remove = tasks.start(Task::Delete, {base + QStringLiteral("/link/inner")});
        // Even before its worker has looked up where `link` leads.
        QVERIFY(TaskManager::busyWith({base + QStringLiteral("/alpha/inner/new.txt")}));
        QVERIFY(TaskManager::busyWith({base + QStringLiteral("/alpha/inner")}));
        QTRY_VERIFY(!TaskManager::busyWith({base + QStringLiteral("/alpha/one.md")}));
        // Cancelled while it waits, it is out of the way at once.
        remove->cancel();
        QTRY_COMPARE(remove->progress().state, Task::Cancelled);
        QTRY_VERIFY(!TaskManager::busyWith({base + QStringLiteral("/alpha/inner")}));
        copyGate.closed = false;
        QTRY_COMPARE(finished.size(), 3);
        QVERIFY(QFileInfo::exists(base + QStringLiteral("/alpha/inner/deep.txt")));
    }

    void renamesWaitForTasksToLookUpTheirPaths() {
        const QString base = makeTree(), alpha = base + QStringLiteral("/alpha");
        QVERIFY(QFile::link(alpha, base + QStringLiteral("/link")));
        writeFile(base + QStringLiteral("/stalled/far.txt"));
        writeFile(base + QStringLiteral("/stalled/other.txt"));
        MainWindow w(alpha, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        w.cd(alpha, QStringLiteral("one.md"));
        QTRY_COMPARE(currentName(w), QStringLiteral("one.md"));
        w.runCommandLine(QStringLiteral("rename two.md"));
        QTRY_COMPARE(w.undoDepth(), 1);
        // Listed under its new name, for the bulk rename below.
        w.cd(alpha, QStringLiteral("two.md"));
        QTRY_COMPARE(currentName(w), QStringLiteral("two.md"));
        QSignalSpy finished(w.tasks(), &TaskManager::taskFinished);
        const auto open = qScopeGuard([] { lookupGate.closed = false; });
        lookupGate.closed = true;
        // Hangs looking up its source, so it hasn't seen that `link` leads to alpha.
        Task *copy = w.tasks()->start(Task::Copy, {base + QStringLiteral("/stalled/far.txt")}, base + QStringLiteral("/link/inner"));
        QTRY_COMPARE(lookupGate.waiting.load(), 1);
        const auto refused = [&](const char *what) {
            QVERIFY2(w.statusBar()->message().contains(QStringLiteral("while a task is still starting")),
                     qPrintable(QLatin1String(what) + QStringLiteral(": ") + w.statusBar()->message()));
        };

        // Where the copy goes, and anywhere else, as the paths could lead anywhere.
        for (const QString &path : {alpha + QStringLiteral("/inner"), base + QStringLiteral("/beta/new.txt")})
            QCOMPARE(TaskManager::busyWith({path}).reason, TaskManager::Busy::Starting);
        w.cd(alpha, QStringLiteral("inner"));
        QTRY_COMPARE(currentName(w), QStringLiteral("inner"));
        w.runCommandLine(QStringLiteral("rename moved"));
        refused("rename");
        w.runCommandLine(QStringLiteral("touch inner/far.txt"));
        refused("touch");
        w.runCommandLine(QStringLiteral("undo"));
        refused("undo");
        QCOMPARE(w.undoDepth(), 1);
        w.bulkRenameWith([](const QStringList &lines) {
            QStringList out = lines;
            for (QString &l : out)
                if (l == QLatin1String("two.md"))
                    l = QStringLiteral("three.md");
            return out;
        });
        QVERIFY2(w.prompt()->isOpen(), qPrintable(w.statusBar()->message()));
        keys(w, QStringLiteral("y"));
        refused("bulk rename");
        QVERIFY(w.statusBar()->message().contains(QStringLiteral("nothing renamed")));
        for (const char *kept : {"/inner", "/two.md"})
            QVERIFY2(QFileInfo::exists(alpha + QLatin1String(kept)), kept);
        for (const char *made : {"/moved", "/inner/far.txt", "/one.md", "/three.md"})
            QVERIFY2(!QFileInfo::exists(alpha + QLatin1String(made)), made);

        lookupGate.closed = false;
        QTRY_COMPARE(finished.size(), 1);
        QCOMPARE(copy->progress().state, Task::Done);
        QVERIFY(QFile::exists(alpha + QStringLiteral("/inner/far.txt")));
        QVERIFY(!TaskManager::busyWith({alpha + QStringLiteral("/inner")}));

        // A task cancelled before it ran never will, even if it is stuck.
        lookupGate.closed = true;
        Task *stuck = w.tasks()->start(Task::Delete, {base + QStringLiteral("/stalled/other.txt")});
        QTRY_COMPARE(lookupGate.waiting.load(), 1);
        QVERIFY(TaskManager::busyWith({base + QStringLiteral("/beta/new.txt")}));
        stuck->cancel();
        QVERIFY(!TaskManager::busyWith({base + QStringLiteral("/beta/new.txt")}));
        QCOMPARE(lookupGate.waiting.load(), 1);
        lookupGate.closed = false;
        QTRY_COMPARE(finished.size(), 2);
        QCOMPARE(stuck->progress().state, Task::Cancelled);
        QVERIFY(QFile::exists(base + QStringLiteral("/stalled/other.txt")));
    }

    void busyChecksLookAgainWhenATaskEnds() {
        const QString base = makeTree(), beta = base + QStringLiteral("/beta");
        writeFile(beta + QStringLiteral("/keep.txt"));
        // Lookups of paths through it are held up.
        QVERIFY(QFile::link(base + QStringLiteral("/alpha"), base + QStringLiteral("/stalled")));
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        const auto open = qScopeGuard([] {
            unlinkGate.closed = false;
            lookupGate.closed = false;
        });
        unlinkGate.closed = true;
        tasks.start(Task::Delete, {beta});
        QTRY_COMPARE(unlinkGate.waiting.load(), 1);
        lookupGate.closed = true;
        // Makes alpha/inner/beta, a symlink to the folder being deleted.
        Task *link = tasks.start(Task::Link, {beta}, base + QStringLiteral("/stalled/inner"));
        QTRY_COMPARE(lookupGate.waiting.load(), 1);
        // Lets the link go ahead while the check below waits for its lookup.
        std::thread opener([] {
            usleep(50000);
            lookupGate.closed = false;
        });
        const auto busy = TaskManager::busyWith({base + QStringLiteral("/alpha/inner/beta/new.txt")});
        opener.join();
        QVERIFY(busy);
        QTRY_COMPARE(link->progress().state, Task::Done);
        QVERIFY(TaskManager::busyWith({base + QStringLiteral("/alpha/inner/beta/new.txt")}));
        unlinkGate.closed = false;
        QTRY_COMPARE(finished.size(), 2);
        QVERIFY(!QFileInfo::exists(beta));
    }

    void aTaskWithoutAThreadYetIsStarting() {
        const QString base = makeTree();
        QVERIFY(QFile::link(base + QStringLiteral("/alpha"), base + QStringLiteral("/link")));
        QDir().mkpath(base + QStringLiteral("/gamma"));
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        const auto open = qScopeGuard([] {
            copyGate.closed = false;
            lookupGate.closed = false;
        });
        copyGate.closed = true;
        lookupGate.closed = true;
        tasks.start(Task::Copy, {base + QStringLiteral("/file2.txt")}, base + QStringLiteral("/beta"));
        tasks.start(Task::Copy, {base + QStringLiteral("/file10.txt")}, base + QStringLiteral("/beta"));
        QTRY_COMPARE(copyGate.waiting.load(), 2);
        // While these are stuck looking up their paths, every thread of the pool
        // is taken. Cancelled, they no longer count.
        constexpr int kStuck = 30;
        QList<Task *> stuck;
        for (int i = 0; i < kStuck; ++i) {
            const QString file = base + QStringLiteral("/stalled/f%1").arg(i);
            writeFile(file);
            stuck << tasks.start(Task::Copy, {file}, base + QStringLiteral("/gamma"));
        }
        QTRY_COMPARE(lookupGate.waiting.load(), kStuck);
        for (Task *t : std::as_const(stuck))
            t->cancel();
        QVERIFY(!TaskManager::busyWith({base + QStringLiteral("/alpha/inner")}));
        tasks.start(Task::Delete, {base + QStringLiteral("/link/inner")});
        QCOMPARE(TaskManager::busyWith({base + QStringLiteral("/alpha/inner")}).reason, TaskManager::Busy::Starting);
        QCOMPARE(lookupGate.waiting.load(), kStuck);
        lookupGate.closed = false;
        QTRY_COMPARE_WITH_TIMEOUT(TaskManager::busyWith({base + QStringLiteral("/alpha/inner")}).reason, TaskManager::Busy::InUse, 10000);
        copyGate.closed = false;
        QTRY_COMPARE_WITH_TIMEOUT(finished.size(), kStuck + 3, 30000);
        QVERIFY(!QFileInfo::exists(base + QStringLiteral("/alpha/inner")));
    }

    void overlappingTasksAreRecognized() {
        const QString base = makeTree();
        QVERIFY(QFile::link(base + QStringLiteral("/alpha"), base + QStringLiteral("/link")));
        auto task = [&](Task::Kind kind, const char *source, const char *target = "") {
            auto made = std::make_unique<Task>(kind, QStringList{base + QLatin1String(source)}, kind == Task::Restore ? QString() : base + QLatin1String(target));
            if (kind == Task::Restore)
                made->setDestinations({base + QLatin1String(target)});
            return made;
        };
        struct Case {
            std::unique_ptr<Task> a, b;
            bool overlap;
        };
        const Case cases[] = {
            // One goes into what the other takes away.
            {task(Task::Move, "/y", "/alpha/inner"), task(Task::Delete, "/alpha"), true},
            {task(Task::Copy, "/y", "/alpha"), task(Task::Trash, "/alpha"), true},
            {task(Task::Move, "/y", "/alpha/inner"), task(Task::Move, "/alpha", "/beta"), true},
            {task(Task::Link, "/y", "/alpha/inner"), task(Task::Delete, "/alpha"), true},
            {task(Task::Restore, "/y", "/alpha/gone/y"), task(Task::Delete, "/alpha"), true},
            {task(Task::Copy, "/y", "/link/inner"), task(Task::Delete, "/alpha"), true},
            // One works on what the other is making.
            {task(Task::Move, "/y/pkg", "/alpha"), task(Task::Delete, "/alpha/pkg"), true},
            {task(Task::Move, "/y/pkg", "/alpha"), task(Task::Delete, "/alpha/.pkg.scout-partial-0123abcd"), true},
            {task(Task::Restore, "/y", "/link/new"), task(Task::Restore, "/z", "/alpha/new"), true},
            // The same files, or some of them.
            {task(Task::Delete, "/alpha"), task(Task::Delete, "/alpha/inner/"), true},
            {task(Task::Copy, "/alpha", "/beta"), task(Task::Delete, "/alpha/one.md"), true},
            {task(Task::Delete, "/link/one.md"), task(Task::Copy, "/alpha/one.md", "/beta"), true},
            // Neighbors don't disturb each other, and a link leaves alone what it names.
            {task(Task::Copy, "/y", "/alpha"), task(Task::Delete, "/alpha/one.md"), false},
            {task(Task::Move, "/y", "/alpha"), task(Task::Move, "/z", "/alpha"), false},
            {task(Task::Delete, "/alpha"), task(Task::Delete, "/alphabet"), false},
            {task(Task::Link, "/alpha", "/beta"), task(Task::Delete, "/alpha"), false},
            {task(Task::Copy, "/y", "/alpha"), task(Task::Delete, "/link"), false},
        };
        for (const Case &c : cases) {
            const QString what = c.a->title() + QStringLiteral(" / ") + c.b->title();
            QVERIFY2(tasksOverlap(*c.a, *c.b) == c.overlap, qPrintable(what));
            QVERIFY2(tasksOverlap(*c.b, *c.a) == c.overlap, qPrintable(what));
        }
    }

    void everyLinkOnTheWayToATaskIsInUse() {
        const QString base = makeTree();
        const auto path = [&](const char *name) { return base + u'/' + QLatin1String(name); };
        const auto link = [&](const QByteArray &to, const char *name) {
            return symlink(to.constData(), QFile::encodeName(path(name)).constData()) == 0;
        };
        // first -> middle -> a/b, where a -> real and real/b -> ../target.
        QVERIFY(QDir().mkpath(path("real")) && QDir().mkpath(path("target")));
        QVERIFY(link("middle", "first") && link(QFile::encodeName(path("a/b")), "middle") && link("real", "a"));
        QVERIFY(link("../target", "real/b") && link("real", "beside"));
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        const auto open = qScopeGuard([] { copyGate.closed = false; });
        copyGate.closed = true;
        Task *copy = tasks.start(Task::Copy, {path("file2.txt"), path("file10.txt")}, path("first"));
        QTRY_COMPARE(copyGate.waiting.load(), 1);
        QStringList free, busy;
        for (const char *name : {"first", "middle", "a", "real", "real/b", "a/b", "target"})
            if (TaskManager::busyWith({path(name)}).reason != TaskManager::Busy::InUse)
                free << QLatin1String(name);
        for (const char *name : {"beside", "target/other", "real/other", "alpha", "notes.md"})
            if (TaskManager::busyWith({path(name)}))
                busy << QLatin1String(name);
        QVERIFY2(free.isEmpty(), qPrintable(QStringLiteral("free during the copy: ") + free.join(QStringLiteral(", "))));
        QVERIFY2(busy.isEmpty(), qPrintable(QStringLiteral("busy during the copy: ") + busy.join(QStringLiteral(", "))));

        // A task that takes one of them away waits for the copy. Tasks that only
        // go through the same links run beside it.
        const Task copying(Task::Copy, {path("file2.txt")}, path("first"));
        QStringList apart, together;
        for (const char *name : {"middle", "real", "real/b"}) {
            if (!tasksOverlap(copying, Task(Task::Delete, {path(name)}, {})))
                apart << QStringLiteral("delete ") + QLatin1String(name);
            if (!tasksOverlap(copying, Task(Task::Move, {path(name)}, path("alpha"))))
                apart << QStringLiteral("move ") + QLatin1String(name);
        }
        for (const char *into : {"first", "middle", "a/b", "beside", "target"})
            if (tasksOverlap(copying, Task(Task::Copy, {path("notes.md")}, path(into))))
                together << QLatin1String(into);
        QVERIFY2(apart.isEmpty(), qPrintable(QStringLiteral("could run beside the copy: ") + apart.join(QStringLiteral(", "))));
        QVERIFY2(together.isEmpty(), qPrintable(QStringLiteral("would wait for the copy: copy into ") + together.join(QStringLiteral(", "))));

        copyGate.closed = false;
        QTRY_COMPARE(finished.size(), 1);
        QCOMPARE(copy->progress().state, Task::Done);
        QCOMPARE(namesIn(path("target")), (QStringList{QStringLiteral("file10.txt"), QStringLiteral("file2.txt")}));
    }

    // A rename between two files of a task, if it were let through, would send
    // the rest of them elsewhere, and the task would end as if all was well.
    void renamesOnTheWayCantRedirectATask() {
        QStringList redirected;
        for (const bool throughFolder : {false, true}) {
            const QString base = makeTree();
            const auto path = [&](const char *name) { return base + u'/' + QLatin1String(name); };
            const auto link = [&](const QByteArray &to, const char *name) {
                return symlink(to.constData(), QFile::encodeName(path(name)).constData()) == 0;
            };
            QVERIFY(QDir().mkpath(path("target")) && QDir().mkpath(path("elsewhere")));
            // link1 -> link2 -> target, or a/b where a -> real and real/b -> ../target.
            const QString into = path(throughFolder ? "a/b" : "link1"), renamed = path(throughFolder ? "real" : "link2");
            if (throughFolder)
                QVERIFY(QDir().mkpath(renamed) && link("real", "a") && link("../target", "real/b"));
            else
                QVERIFY(link("link2", "link1") && link("target", "link2"));
            const QByteArray second = QFile::encodeName(into + QStringLiteral("/file10.txt"));
            std::atomic_bool swapped = false;
            std::atomic_int asked = 0;
            const auto reset = qScopeGuard([] { renameHook = {}; });
            // Right before the second file goes in, as a user's rename could come.
            renameHook = [&](const char *to) {
                if (second != to)
                    return;
                ++asked;
                if (TaskManager::busyWith({renamed, renamed + QStringLiteral(".old")}))
                    return;
                if (::rename(QFile::encodeName(renamed).constData(), QFile::encodeName(renamed + QStringLiteral(".old")).constData()) != 0)
                    return;
                swapped = throughFolder ? QDir().mkpath(renamed) && link("../elsewhere", "real/b") : link("elsewhere", "link2");
            };
            TaskManager tasks;
            QSignalSpy finished(&tasks, &TaskManager::taskFinished);
            Task *move = tasks.start(Task::Move, {path("file2.txt"), path("file10.txt")}, into);
            QTRY_COMPARE(finished.size(), 1);
            renameHook = {};
            QCOMPARE(asked.load(), 1);
            const Task::Progress p = move->progress();
            const QStringList inTarget = namesIn(path("target")), inElsewhere = namesIn(path("elsewhere"));
            if (swapped || inTarget != QStringList{QStringLiteral("file10.txt"), QStringLiteral("file2.txt")} || !inElsewhere.isEmpty())
                redirected << QStringLiteral("%1 renamed %2: %3 with errors [%4], target has [%5], elsewhere has [%6]")
                                  .arg(QFileInfo(renamed).fileName(), swapped ? QStringLiteral("mid-task") : QStringLiteral("never"),
                                       p.state == Task::Done ? QStringLiteral("done") : QStringLiteral("not done"),
                                       p.errors.join(QStringLiteral("; ")), inTarget.join(QStringLiteral(", ")),
                                       inElsewhere.join(QStringLiteral(", ")));
        }
        QVERIFY2(redirected.isEmpty(), qPrintable(redirected.join(QStringLiteral(" | "))));
    }

    void deleteStopsAtMountPoints() {
        QProcess child;
        const QString root = makeTree();
        child.start(QCoreApplication::applicationFilePath(), {QStringLiteral("--mount-child"), root});
        QVERIFY(child.waitForFinished());
        QCOMPARE(child.exitStatus(), QProcess::NormalExit);
        if (child.exitCode() == 77)
            QSKIP("needs a user namespace to mount in");
        const QString out = QString::fromUtf8(child.readAllStandardOutput());
        for (const char *line : {"/doomed/plain.txt gone", "/doomed/sub/disk/mounted.txt exists", "/kept/bound.txt exists",
                                 "/away/disk/mounted.txt exists"})
            QVERIFY2(out.contains(QLatin1String(line)), qPrintable(out));
        for (const char *mount : {"/doomed/sub/disk", "/doomed/sub/bound", "/away/disk"})
            QVERIFY2(out.contains(root + QLatin1String(mount) + QStringLiteral(": is a mount point")), qPrintable(out));
    }

    void crossDeviceMoveWaitsForTheDisk() {
        struct stat shm {}, root {};
        if (stat("/dev/shm", &shm) != 0 || stat(QFile::encodeName(m_root.path()).constData(), &root) != 0 ||
            shm.st_dev == root.st_dev || access("/dev/shm", W_OK) != 0)
            QSKIP("needs /dev/shm on a separate, writable filesystem");
        QTemporaryDir other(QStringLiteral("/dev/shm/scout-test-XXXXXX"));
        QVERIFY(other.isValid());
        const QStringList sources = {other.path() + QStringLiteral("/one.txt"), other.path() + QStringLiteral("/pkg")};
        const QString beta = makeTree() + QStringLiteral("/beta");
        for (const int problem : {EIO, 0}) {
            writeFile(sources[0]);
            writeFile(sources[1] + QStringLiteral("/two.txt"));
            QDir(beta).removeRecursively();
            QDir().mkpath(beta);
            std::atomic_int syncs = 0;
            std::atomic_bool whole = true;
            const auto reset = qScopeGuard([] { syncHook = {}; });
            syncHook = [&] {
                ++syncs;
                whole = whole && QFile::exists(sources[0]) && QFile::exists(sources[1] + QStringLiteral("/two.txt")) &&
                        QFile::exists(beta + QStringLiteral("/one.txt")) && QFile::exists(beta + QStringLiteral("/pkg/two.txt"));
                return problem;
            };
            TaskManager tasks;
            QSignalSpy finished(&tasks, &TaskManager::taskFinished);
            Task *move = tasks.start(Task::Move, sources, beta);
            QTRY_COMPARE(finished.size(), 1);
            QCOMPARE(syncs.load(), 1);
            QVERIFY(whole);
            QVERIFY(QFile::exists(beta + QStringLiteral("/pkg/two.txt")));
            QCOMPARE(move->progress().state, problem ? Task::Failed : Task::Done);
            QCOMPARE(move->progress().moved.size(), problem ? 0 : 2);
            for (const QString &source : sources)
                QCOMPARE(QFileInfo::exists(source), problem != 0);
        }
    }

    void crossDeviceMoveOfAFolderAndSomethingInIt() {
        struct stat shm {}, root {};
        if (stat("/dev/shm", &shm) != 0 || stat(QFile::encodeName(m_root.path()).constData(), &root) != 0 ||
            shm.st_dev == root.st_dev || access("/dev/shm", W_OK) != 0)
            QSKIP("needs /dev/shm on a separate, writable filesystem");
        QTemporaryDir other(QStringLiteral("/dev/shm/scout-test-XXXXXX"));
        QVERIFY(other.isValid());
        const QString pkg = other.path() + QStringLiteral("/pkg"), beta = makeTree() + QStringLiteral("/beta");
        writeFile(pkg + QStringLiteral("/sub/a.txt"));
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *move = tasks.start(Task::Move, {pkg, pkg + QStringLiteral("/sub")}, beta);
        QTRY_COMPARE(finished.size(), 1);
        QCOMPARE(move->progress().moved.size(), 1);
        QVERIFY(QFile::exists(beta + QStringLiteral("/pkg/sub/a.txt")));
        QVERIFY(!QFileInfo::exists(beta + QStringLiteral("/sub")));
        QVERIFY(!QFileInfo::exists(pkg));
    }

    void copiesKeepExactModesAndAttributes() {
        const mode_t umaskBefore = umask(022);
        const auto restore = qScopeGuard([umaskBefore] { umask(umaskBefore); });
        const QString base = makeTree(), pkg = base + QStringLiteral("/pkg"), copied = base + QStringLiteral("/beta/pkg");
        const QList<QPair<QString, mode_t>> files = {{QStringLiteral("open"), 0666},     {QStringLiteral("group"), 0664},
                                                     {QStringLiteral("suid"), 04755},    {QStringLiteral("sgid"), 02755},
                                                     {QStringLiteral("private"), 0600},  {QStringLiteral("readonly"), 0444},
                                                     {QStringLiteral("tagged"), 0640}};
        for (const auto &[name, mode] : files)
            writeFile(pkg + u'/' + name);
        writeFile(pkg + QStringLiteral("/shared/file"));
        QDir().mkpath(pkg + QStringLiteral("/locked"));
        // Downloads carry one like this, and may be write-protected, by their mode or by a list.
        const QList<std::tuple<QString, const char *, QByteArray>> userAttributes = {
            {QStringLiteral("tagged"), "user.scout.test", QByteArray("keep\0me", 7)},
            {QStringLiteral("shared"), "user.scout.test", "folder"},
            {QStringLiteral("readonly"), "user.xdg.origin.url", "https://example.org"},
            {QStringLiteral("locked"), "user.scout.test", "locked"},
        };
        int userError = 0;
        for (const auto &[name, key, value] : userAttributes)
            userError = userError ? userError : setAttribute(pkg + u'/' + name, key, value);
        // The Nix sandbox refuses setuid and setgid bits; the rest is checked there all the same.
        bool privileged = true;
        auto setMode = [&privileged](const QString &path, mode_t mode) {
            if (chmod(QFile::encodeName(path).constData(), mode) == 0)
                return true;
            privileged = false;
            return (mode & (S_ISUID | S_ISGID)) && chmod(QFile::encodeName(path).constData(), mode & 0777) == 0;
        };
        for (const auto &[name, mode] : files)
            QVERIFY(setMode(pkg + u'/' + name, mode));
        QVERIFY(setMode(pkg + QStringLiteral("/shared"), 02775));
        QVERIFY(setMode(pkg + QStringLiteral("/locked"), 0550));
        // After the modes, which would otherwise rewrite them.
        const QList<std::tuple<QString, const char *, QByteArray>> lists = {
            {QStringLiteral("tagged"), kAccessList, accessList(getuid(), {6, 4, 0, 4, 0})},
            {QStringLiteral("shared"), kDefaultList, accessList(getuid(), {7, 5, 5, 5, 0})},
            {QStringLiteral("locked"), kAccessList, accessList(getuid(), {5, 5, 0, 5, 0})},
        };
        int listError = 0;
        for (const auto &[name, key, value] : lists)
            listError = listError ? listError : setAttribute(pkg + u'/' + name, key, value);

        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *copy = tasks.start(Task::Copy, {pkg}, base + QStringLiteral("/beta"));
        QTRY_COMPARE(finished.size(), 1);
        QCOMPARE(copy->progress().errors, QStringList());
        QCOMPARE(copy->progress().state, Task::Done);
        // Nothing is lost to the umask, and no copy runs as its owner.
        for (const auto &[name, mode] : files)
            QCOMPARE(modeOf(copied + u'/' + name), modeOf(pkg + u'/' + name) & ~mode_t(S_ISUID | S_ISGID));
        QCOMPARE(modeOf(copied + QStringLiteral("/suid")), mode_t(0755));
        QCOMPARE(modeOf(copied + QStringLiteral("/shared")), privileged ? mode_t(02775) : mode_t(0775));
        QCOMPARE(modeOf(copied + QStringLiteral("/locked")), mode_t(0550));
        if (userError == 0)
            for (const auto &[name, key, value] : userAttributes)
                QCOMPARE(attribute(copied + u'/' + name, key), std::optional<QByteArray>(value));
        if (listError == 0) {
            for (const auto &[name, key, value] : lists)
                QCOMPARE(attribute(copied + u'/' + name, key), attribute(pkg + u'/' + name, key));
            QCOMPARE(modeOf(copied + QStringLiteral("/tagged")), mode_t(0640));
            // The default list is for what is made there later.
            QCOMPARE(attribute(copied + QStringLiteral("/shared/file"), kAccessList), std::nullopt);
        }
        if (userError != 0 || listError != 0 || !privileged)
            QSKIP(qPrintable(QStringLiteral("modes checked; extended attributes: %1, access lists: %2, setuid and setgid: %3")
                                 .arg(QString::fromLocal8Bit(strerror(userError)), QString::fromLocal8Bit(strerror(listError)),
                                      privileged ? QStringLiteral("allowed") : QStringLiteral("refused"))));
    }

    void nobodyElseCanReadACopyBeforeItIsFinished() {
        const mode_t umaskBefore = umask(022);
        const auto restore = qScopeGuard([umaskBefore] { umask(umaskBefore); });
        const QString base = makeTree(), pkg = base + QStringLiteral("/pkg"), single = base + QStringLiteral("/single.txt");
        writeFile(pkg + QStringLiteral("/file"));
        writeFile(single);
        for (const QString &file : {pkg + QStringLiteral("/file"), single})
            QCOMPARE(chmod(QFile::encodeName(file).constData(), 0644), 0);
        QCOMPARE(chmod(QFile::encodeName(pkg).constData(), 0755), 0);
        for (const QString &source : {pkg, single}) {
            const QString beta = base + QStringLiteral("/into-") + QFileInfo(source).baseName();
            QDir().mkpath(beta);
            TaskManager tasks;
            QSignalSpy finished(&tasks, &TaskManager::taskFinished);
            const auto open = qScopeGuard([] { copyGate.closed = false; });
            copyGate.closed = true;
            Task *copy = tasks.start(Task::Copy, {source}, beta);
            QTRY_COMPARE(copyGate.waiting.load(), 1);
            const QStringList staged = QDir(beta).entryList(QDir::AllEntries | QDir::NoDotAndDotDot | QDir::Hidden);
            QCOMPARE(staged.size(), 1);
            const QString hidden = beta + u'/' + staged.first();
            if (source == pkg) {
                QCOMPARE(modeOf(hidden), mode_t(0700));
                QCOMPARE(modeOf(hidden + QStringLiteral("/file")), mode_t(0600));
            } else {
                QCOMPARE(modeOf(hidden), mode_t(0600));
            }
            copyGate.closed = false;
            QTRY_COMPARE(finished.size(), 1);
            QCOMPARE(copy->progress().state, Task::Done);
            const QString made = beta + u'/' + QFileInfo(source).fileName();
            QCOMPARE(modeOf(made), source == pkg ? mode_t(0755) : mode_t(0644));
            if (source == pkg)
                QCOMPARE(modeOf(made + QStringLiteral("/file")), mode_t(0644));
        }
    }

    void copiesReportWhatTheDestinationCannotKeep() {
        const QString base = makeTree(), src = base + QStringLiteral("/src"), beta = base + QStringLiteral("/beta");
        for (const char *name : {"tagged.txt", "listed.txt", "plain.txt"})
            writeFile(src + u'/' + QLatin1String(name), name);
        if (const int error = setAttribute(src + QStringLiteral("/tagged.txt"), "user.scout.test", "keep"))
            QSKIP(qPrintable(QStringLiteral("no extended attributes here: ") + QString::fromLocal8Bit(strerror(error))));
        QCOMPARE(chmod(QFile::encodeName(src + QStringLiteral("/listed.txt")).constData(), 0660), 0);
        // Only this user may read and write; the group may do nothing, although the mode looks as if it could.
        const bool listed = setAttribute(src + QStringLiteral("/listed.txt"), kAccessList, accessList(getuid(), {6, 6, 0, 6, 0})) == 0;
        const auto reset = qScopeGuard([] { setxattrHook = {}; });
        setxattrHook = [](const char *) { return EOPNOTSUPP; };
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *copy = tasks.start(Task::Copy, {src + QStringLiteral("/tagged.txt"), src + QStringLiteral("/listed.txt"), src + QStringLiteral("/plain.txt")}, beta);
        QTRY_COMPARE(finished.size(), 1);
        const QString unsupported = QString::fromLocal8Bit(strerror(EOPNOTSUPP));
        QStringList expected = {QStringLiteral("%1/tagged.txt: copied without user.scout.test (%2)").arg(src, unsupported)};
        if (listed)
            expected << QStringLiteral("%1/listed.txt: copied without its access control list, so only its owner has access (%2)").arg(src, unsupported);
        QCOMPARE(copy->progress().errors, expected);
        QCOMPARE(copy->progress().state, Task::Failed);
        QCOMPARE(copy->progress().created.size(), 3);
        for (const char *name : {"tagged.txt", "listed.txt", "plain.txt"})
            QCOMPARE(readAll(beta + u'/' + QLatin1String(name)), QLatin1String(name));
        // Without its list, the group bits would let in everyone the list kept out.
        QCOMPARE(modeOf(beta + QStringLiteral("/listed.txt")), listed ? mode_t(0600) : mode_t(0660));
        QCOMPARE(attribute(src + QStringLiteral("/tagged.txt"), "user.scout.test"), std::optional<QByteArray>("keep"));
    }

    void crossDeviceMoveKeepsWhatTheDestinationCannotHold() {
        struct stat shm {}, root {};
        if (stat("/dev/shm", &shm) != 0 || stat(QFile::encodeName(m_root.path()).constData(), &root) != 0 ||
            shm.st_dev == root.st_dev || access("/dev/shm", W_OK) != 0)
            QSKIP("needs /dev/shm on a separate, writable filesystem");
        QTemporaryDir other(QStringLiteral("/dev/shm/scout-test-XXXXXX"));
        QVERIFY(other.isValid());
        const QString from = makeTree() + QStringLiteral("/from"), into = other.path();
        writeFile(from + QStringLiteral("/tagged.txt"));
        writeFile(from + QStringLiteral("/plain.txt"));
        writeFile(from + QStringLiteral("/pkg/inner.txt"));
        writeFile(from + QStringLiteral("/pkg/other.txt"));
        for (const char *tagged : {"/tagged.txt", "/pkg/inner.txt"})
            if (const int error = setAttribute(from + QLatin1String(tagged), "user.scout.test", "keep"))
                QSKIP(qPrintable(QStringLiteral("no extended attributes here: ") + QString::fromLocal8Bit(strerror(error))));
        const auto reset = qScopeGuard([] { setxattrHook = {}; });
        setxattrHook = [](const char *name) { return strncmp(name, "user.", 5) == 0 ? EOPNOTSUPP : 0; };
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *move = tasks.start(Task::Move, {from + QStringLiteral("/tagged.txt"), from + QStringLiteral("/plain.txt"), from + QStringLiteral("/pkg")}, into);
        QTRY_COMPARE(finished.size(), 1);
        const QString unsupported = QString::fromLocal8Bit(strerror(EOPNOTSUPP));
        const QString kept = QStringLiteral("%1: copied, but the original was kept: the copy lacks some of its metadata");
        const QString lost = QStringLiteral("%1: copied without user.scout.test (%2)");
        QCOMPARE(move->progress().errors, (QStringList{kept.arg(from + QStringLiteral("/tagged.txt")), lost.arg(from + QStringLiteral("/tagged.txt"), unsupported),
                                                       kept.arg(from + QStringLiteral("/pkg")), lost.arg(from + QStringLiteral("/pkg/inner.txt"), unsupported)}));
        QCOMPARE(move->progress().state, Task::Failed);
        QCOMPARE(move->progress().moved, (QList<QPair<QString, QString>>{{from + QStringLiteral("/plain.txt"), into + QStringLiteral("/plain.txt")}}));
        QVERIFY(!QFileInfo::exists(from + QStringLiteral("/plain.txt")));
        for (const char *tagged : {"/tagged.txt", "/pkg/inner.txt"}) {
            QCOMPARE(attribute(from + QLatin1String(tagged), "user.scout.test"), std::optional<QByteArray>("keep"));
            QVERIFY(QFile::exists(into + QLatin1String(tagged)));
        }
        QVERIFY(QFile::exists(from + QStringLiteral("/pkg/other.txt")));
    }

    // Another program changes some originals' modes, groups or attributes after
    // they were copied. The copies lack those changes, so the originals stay.
    void crossDeviceMoveKeepsOriginalsChangedAfterTheCopy() {
        struct stat shm {}, root {};
        if (stat("/dev/shm", &shm) != 0 || stat(QFile::encodeName(m_root.path()).constData(), &root) != 0 ||
            shm.st_dev == root.st_dev || access("/dev/shm", W_OK) != 0)
            QSKIP("needs /dev/shm on a separate, writable filesystem");
        QTemporaryDir other(QStringLiteral("/dev/shm/scout-test-XXXXXX"));
        QVERIFY(other.isValid());
        const QString from = makeTree() + QStringLiteral("/from"), into = other.path();
        auto at = [&from](const char *name) { return from + QLatin1String(name); };
        for (const char *name : {"/chmodded.txt", "/tagged.txt", "/listed.txt", "/plain.txt", "/pkg/inner.txt", "/pkg/other.txt"}) {
            writeFile(at(name));
            QCOMPARE(chmod(QFile::encodeName(at(name)).constData(), 0640), 0);
        }
        // One that keeps its attributes and list goes as usual.
        writeFile(at("/unchanged.txt"));
        writeFile(into + QStringLiteral("/probe"));
        const QList<std::pair<const char *, QByteArray>> lasting = {
            {"user.scout.b", "two"}, {"user.scout.a", "one"}, {kAccessList, accessList(getuid(), {6, 4, 4, 4, 0})}};
        bool attributed = true;
        for (const auto &[key, value] : lasting)
            attributed = attributed && setAttribute(into + QStringLiteral("/probe"), key, value) == 0 &&
                         setAttribute(at("/unchanged.txt"), key, value) == 0;
        QStringList sources = {at("/chmodded.txt"), at("/tagged.txt"), at("/listed.txt"), at("/plain.txt"), at("/unchanged.txt"), at("/pkg")};
        writeFile(at("/regrouped.txt"));
        struct stat made {};
        QCOMPARE(lstat(QFile::encodeName(at("/regrouped.txt")).constData(), &made), 0);
        gid_t groups[256];
        const int count = getgroups(256, groups);
        const auto another = std::find_if(groups, groups + std::max(count, 0), [&made](gid_t g) { return g != made.st_gid; });
        const bool regroup = another != groups + std::max(count, 0);
        if (regroup)
            sources << at("/regrouped.txt");
        std::atomic_int syncs = 0, chmodError = -1, tagError = -1, listError = -1, innerError = -1, groupError = -1;
        const auto reset = qScopeGuard([] { syncHook = {}; });
        // Runs once everything is copied and before any original is removed.
        syncHook = [&] {
            ++syncs;
            chmodError = chmod(QFile::encodeName(at("/chmodded.txt")).constData(), 0600) == 0 ? 0 : errno;
            tagError = setAttribute(at("/tagged.txt"), "user.scout.test", "late");
            // The mode stays 0640: the list's most for the group is its read right.
            listError = setAttribute(at("/listed.txt"), kAccessList, accessList(getuid(), {6, 4, 0, 4, 0}));
            innerError = chmod(QFile::encodeName(at("/pkg/inner.txt")).constData(), 0600) == 0 ? 0 : errno;
            if (regroup)
                groupError = chown(QFile::encodeName(at("/regrouped.txt")).constData(), uid_t(-1), *another) == 0 ? 0 : errno;
            return 0;
        };
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *move = tasks.start(Task::Move, sources, into);
        QTRY_COMPARE(finished.size(), 1);
        syncHook = {};
        QCOMPARE(syncs.load(), 1);
        QCOMPARE(chmodError.load(), 0);
        QCOMPARE(innerError.load(), 0);
        const QString kept = QStringLiteral("%1: copied, but the original was kept: it changed during the move");
        QStringList expected = {kept.arg(at("/chmodded.txt"))};
        if (tagError == 0)
            expected << kept.arg(at("/tagged.txt"));
        if (listError == 0)
            expected << kept.arg(at("/listed.txt"));
        expected << QStringLiteral("%1: changed during the move, so it was left in place").arg(at("/pkg/inner.txt"))
                 << QStringLiteral("%1: copied, but the original could not be fully removed").arg(at("/pkg"));
        if (regroup && groupError == 0)
            expected << kept.arg(at("/regrouped.txt"));
        QCOMPARE(move->progress().errors, expected);
        QCOMPARE(move->progress().state, Task::Failed);
        // Changed originals stay as they are now, next to their copies.
        QCOMPARE(modeOf(at("/chmodded.txt")), mode_t(0600));
        QCOMPARE(modeOf(into + QStringLiteral("/chmodded.txt")), mode_t(0640));
        QCOMPARE(modeOf(at("/pkg/inner.txt")), mode_t(0600));
        QVERIFY(QFile::exists(into + QStringLiteral("/pkg/inner.txt")));
        if (tagError == 0)
            QCOMPARE(attribute(at("/tagged.txt"), "user.scout.test"), std::optional<QByteArray>("late"));
        if (listError == 0)
            QCOMPARE(attribute(at("/listed.txt"), kAccessList), std::optional<QByteArray>(accessList(getuid(), {6, 4, 0, 4, 0})));
        for (const char *name : {"/chmodded.txt", "/tagged.txt", "/listed.txt", "/plain.txt", "/unchanged.txt", "/pkg/other.txt"})
            QVERIFY2(QFile::exists(into + QLatin1String(name)), name);
        // Unchanged ones go, as in any move.
        for (const char *name : {"/plain.txt", "/unchanged.txt", "/pkg/other.txt"})
            QVERIFY2(!QFileInfo::exists(at(name)), name);
        if (attributed)
            for (const auto &[key, value] : lasting)
                QCOMPARE(attribute(into + QStringLiteral("/unchanged.txt"), key), std::optional<QByteArray>(value));
        if (tagError != 0 || listError != 0 || !attributed || !regroup || groupError != 0)
            QSKIP(qPrintable(QStringLiteral("modes checked; extended attributes: %1, access lists: %2, kept ones: %3, groups: %4")
                                 .arg(QString::fromLocal8Bit(strerror(tagError)), QString::fromLocal8Bit(strerror(listError)),
                                      attributed ? QStringLiteral("checked") : QStringLiteral("not supported"),
                                      regroup ? QString::fromLocal8Bit(strerror(groupError)) : QStringLiteral("no second group"))));
    }

    void crossDeviceMoveKeepsAFolderChangedWhileItsEntriesGo() {
        struct stat shm {}, root {};
        if (stat("/dev/shm", &shm) != 0 || stat(QFile::encodeName(m_root.path()).constData(), &root) != 0 ||
            shm.st_dev == root.st_dev || access("/dev/shm", W_OK) != 0)
            QSKIP("needs /dev/shm on a separate, writable filesystem");
        QTemporaryDir other(QStringLiteral("/dev/shm/scout-test-XXXXXX"));
        QVERIFY(other.isValid());
        const QString pkg = makeTree() + QStringLiteral("/from/pkg");
        writeFile(pkg + QStringLiteral("/one.txt"));
        writeFile(pkg + QStringLiteral("/two.txt"));
        QCOMPARE(chmod(QFile::encodeName(pkg).constData(), 0755), 0);
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        const auto open = qScopeGuard([] { unlinkGate.closed = false; });
        unlinkGate.closed = true;
        Task *move = tasks.start(Task::Move, {pkg}, other.path());
        // Removing the first entry.
        QTRY_COMPARE(unlinkGate.waiting.load(), 1);
        QCOMPARE(chmod(QFile::encodeName(pkg).constData(), 0700), 0);
        unlinkGate.closed = false;
        QTRY_COMPARE(finished.size(), 1);
        QCOMPARE(move->progress().errors, (QStringList{pkg + QStringLiteral(": changed during the move, so it was left in place"),
                                                       pkg + QStringLiteral(": copied, but the original could not be fully removed")}));
        QCOMPARE(modeOf(pkg), mode_t(0700));
        QCOMPARE(namesIn(pkg), QStringList());
        QCOMPARE(modeOf(other.path() + QStringLiteral("/pkg")), mode_t(0755));
        QVERIFY(QFile::exists(other.path() + QStringLiteral("/pkg/two.txt")));
    }

    // Removing one name of a file, or what is in a folder, changes its change
    // time, which is all such a file system has to stand in for the birth time.
    void crossDeviceMoveWithoutBirthTimes() {
        struct stat shm {}, root {};
        if (stat("/dev/shm", &shm) != 0 || stat(QFile::encodeName(m_root.path()).constData(), &root) != 0 ||
            shm.st_dev == root.st_dev || access("/dev/shm", W_OK) != 0)
            QSKIP("needs /dev/shm on a separate, writable filesystem");
        QTemporaryDir other(QStringLiteral("/dev/shm/scout-test-XXXXXX"));
        QVERIFY(other.isValid());
        const QString from = makeTree() + QStringLiteral("/from");
        writeFile(from + QStringLiteral("/pkg/a"), "same\n");
        QCOMPARE(link(QFile::encodeName(from + QStringLiteral("/pkg/a")).constData(), QFile::encodeName(from + QStringLiteral("/pkg/b")).constData()), 0);
        writeFile(from + QStringLiteral("/pkg/sub/c"));
        writeFile(from + QStringLiteral("/chmodded.txt"));
        const QByteArray chmodded = QFile::encodeName(from + QStringLiteral("/chmodded.txt"));
        QCOMPARE(chmod(chmodded.constData(), 0644), 0);
        const auto reset = qScopeGuard([] {
            hideBirthTimes = false;
            syncHook = {};
        });
        hideBirthTimes = true;
        syncHook = [&] { return chmod(chmodded.constData(), 0600) == 0 ? 0 : errno; };
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *move = tasks.start(Task::Move, {from + QStringLiteral("/pkg"), from + QStringLiteral("/chmodded.txt")}, other.path());
        QTRY_COMPARE(finished.size(), 1);
        hideBirthTimes = false;
        syncHook = {};
        QCOMPARE(move->progress().errors,
                 QStringList{from + QStringLiteral("/chmodded.txt: copied, but the original was kept: it changed during the move")});
        QVERIFY(!QFileInfo::exists(from + QStringLiteral("/pkg")));
        for (const char *name : {"/pkg/a", "/pkg/b", "/pkg/sub/c", "/chmodded.txt"})
            QVERIFY2(QFile::exists(other.path() + QLatin1String(name)), name);
        QCOMPARE(modeOf(from + QStringLiteral("/chmodded.txt")), mode_t(0600));
    }

    void crossDeviceMoveIgnoresTheOrderAttributesAreListedIn() {
        struct stat shm {}, root {};
        if (stat("/dev/shm", &shm) != 0 || stat(QFile::encodeName(m_root.path()).constData(), &root) != 0 ||
            shm.st_dev == root.st_dev || access("/dev/shm", W_OK) != 0)
            QSKIP("needs /dev/shm on a separate, writable filesystem");
        QTemporaryDir other(QStringLiteral("/dev/shm/scout-test-XXXXXX"));
        QVERIFY(other.isValid());
        const QString file = makeTree() + QStringLiteral("/from/tagged.txt"), probe = other.path() + QStringLiteral("/probe");
        writeFile(file);
        writeFile(probe);
        for (const char *key : {"user.scout.a", "user.scout.b"}) {
            int error = setAttribute(file, key, key);
            error = error ? error : setAttribute(probe, key, key);
            if (error)
                QSKIP(qPrintable(QStringLiteral("no extended attributes here: ") + QString::fromLocal8Bit(strerror(error))));
        }
        QVERIFY(QFile::remove(probe));
        const auto reset = qScopeGuard([] { reverseAttributeLists = false; });
        attributeLists = 0;
        reverseAttributeLists = true;
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *move = tasks.start(Task::Move, {file}, other.path());
        QTRY_COMPARE(finished.size(), 1);
        reverseAttributeLists = false;
        QVERIFY(attributeLists.load() >= 2);
        QCOMPARE(move->progress().errors, QStringList());
        QVERIFY(!QFileInfo::exists(file));
        QCOMPARE(attribute(other.path() + QStringLiteral("/tagged.txt"), "user.scout.b"), std::optional<QByteArray>("user.scout.b"));
    }

    void crossDeviceMoveKeepsSetuidOnlyWhereTheOwnerStays() {
        struct stat shm {}, root {};
        if (stat("/dev/shm", &shm) != 0 || stat(QFile::encodeName(m_root.path()).constData(), &root) != 0 ||
            shm.st_dev == root.st_dev || access("/dev/shm", W_OK) != 0)
            QSKIP("needs /dev/shm on a separate, writable filesystem");
        QTemporaryDir other(QStringLiteral("/dev/shm/scout-test-XXXXXX"));
        QVERIFY(other.isValid());
        const QString from = makeTree() + QStringLiteral("/from"), into = other.path();
        QStringList sources;
        for (const auto &[name, mode] : {std::pair{"suid", 04755}, std::pair{"sgid", 02755}}) {
            sources << from + u'/' + QLatin1String(name);
            writeFile(sources.last());
            if (chmod(QFile::encodeName(sources.last()).constData(), mode_t(mode)) != 0)
                QSKIP(qPrintable(QStringLiteral("setuid and setgid bits refused here: ") + QString::fromLocal8Bit(strerror(errno))));
            QCOMPARE(modeOf(sources.last()), mode_t(mode));
        }
        // A copy made by this user gets its primary group, and then the group of
        // the original if the user is in it, and only then its setgid bit.
        const std::optional<gid_t> another = secondGroup();
        const QString foreign = from + QStringLiteral("/foreign"), stays = from + QStringLiteral("/stays");
        if (another) {
            for (const QString &file : {foreign, stays}) {
                writeFile(file);
                QVERIFY(setGroup(file, *another));
                QCOMPARE(chmod(QFile::encodeName(file).constData(), 02755), 0);
            }
            sources << stays;
        }
        const auto reset = qScopeGuard([] { chownHook = {}; });
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *move = tasks.start(Task::Move, sources, into);
        QTRY_COMPARE(finished.size(), 1);
        QCOMPARE(move->progress().errors, QStringList());
        QCOMPARE(modeOf(into + QStringLiteral("/suid")), mode_t(04755));
        QCOMPARE(modeOf(into + QStringLiteral("/sgid")), mode_t(02755));
        for (const QString &source : std::as_const(sources))
            QVERIFY(!QFileInfo::exists(source));
        if (!another)
            QSKIP("checked the owner's own bits; no second group to check one that stays or can't");
        QCOMPARE(groupOf(into + QStringLiteral("/stays")), *another);
        QCOMPARE(modeOf(into + QStringLiteral("/stays")), mode_t(02755));
        // As if the user weren't in that group.
        chownHook = [group = *another](gid_t g) { return g == group ? EPERM : 0; };
        Task *kept = tasks.start(Task::Move, {foreign}, into);
        QTRY_COMPARE(finished.size(), 2);
        QCOMPARE(kept->progress().errors,
                 (QStringList{QStringLiteral("%1: copied, but the original was kept: the copy lacks some of its metadata").arg(foreign),
                              QStringLiteral("%1: copied without its setgid bit (%2)").arg(foreign, QString::fromLocal8Bit(strerror(EPERM)))}));
        QCOMPARE(modeOf(foreign), mode_t(02755));
        QCOMPARE(modeOf(into + QStringLiteral("/foreign")), mode_t(0755));
    }

    void copiesKeepTheirGroupWhereTheUserIsInIt() {
        const std::optional<gid_t> another = secondGroup();
        if (!another)
            QSKIP("needs a second group this user belongs to");
        const QString base = makeTree(), src = base + QStringLiteral("/src"), beta = base + QStringLiteral("/beta");
        writeFile(src + QStringLiteral("/secret.txt"));
        writeFile(src + QStringLiteral("/shared.txt"));
        writeFile(src + QStringLiteral("/pkg/inner.txt"));
        const QList<QPair<QString, mode_t>> modes = {{QStringLiteral("/secret.txt"), 0640}, {QStringLiteral("/shared.txt"), 0664},
                                                     {QStringLiteral("/pkg/inner.txt"), 0640}, {QStringLiteral("/pkg"), 0770}};
        for (const auto &[name, mode] : modes) {
            QVERIFY(setGroup(src + name, *another));
            QCOMPARE(chmod(QFile::encodeName(src + name).constData(), mode), 0);
        }
        // A folder's setgid bit would give the copy its group instead.
        const QString team = base + QStringLiteral("/team"), mine = src + QStringLiteral("/mine.txt");
        QDir().mkpath(team);
        QVERIFY(setGroup(team, *another));
        const bool inherits = chmod(QFile::encodeName(team).constData(), 02775) == 0;
        writeFile(mine);
        QCOMPARE(chmod(QFile::encodeName(mine).constData(), 0640), 0);
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *copy = tasks.start(Task::Copy, {src + QStringLiteral("/secret.txt"), src + QStringLiteral("/shared.txt"), src + QStringLiteral("/pkg")}, beta);
        Task *intoTeam = tasks.start(Task::Copy, {mine}, team);
        QTRY_COMPARE(finished.size(), 2);
        QCOMPARE(copy->progress().errors, QStringList());
        QCOMPARE(copy->progress().state, Task::Done);
        for (const auto &[name, mode] : modes) {
            QCOMPARE(groupOf(beta + name), *another);
            QCOMPARE(modeOf(beta + name), mode);
        }
        QCOMPARE(intoTeam->progress().errors, QStringList());
        QCOMPARE(groupOf(team + QStringLiteral("/mine.txt")), groupOf(mine));
        QCOMPARE(modeOf(team + QStringLiteral("/mine.txt")), mode_t(0640));
        if (!inherits)
            QSKIP("setgid bits refused here; checked copies keep their group");
    }

    void copiesWithoutTheirGroupGiveTheirNewGroupNoMoreThanOthers() {
        const std::optional<gid_t> another = secondGroup();
        if (!another)
            QSKIP("needs a second group this user belongs to");
        // As if the user weren't in it, like the group of a system file.
        const auto reset = qScopeGuard([] { chownHook = {}; });
        chownHook = [group = *another](gid_t g) { return g == group ? EPERM : 0; };
        const QString base = makeTree(), src = base + QStringLiteral("/src"), beta = base + QStringLiteral("/beta");
        // The mode of each original, and of its copy.
        const QList<std::tuple<QString, mode_t, mode_t>> modes = {
            {QStringLiteral("/secret.txt"), 0640, 0600}, {QStringLiteral("/shared.txt"), 0664, 0644},
            {QStringLiteral("/public.txt"), 0644, 0644}, {QStringLiteral("/shunned.txt"), 0604, 0604},
            {QStringLiteral("/pkg/inner.txt"), 0644, 0644}, {QStringLiteral("/pkg"), 0770, 0700},
            // Its setgid bit would hand the new group on.
            {QStringLiteral("/tools/inner.txt"), 0644, 0644}, {QStringLiteral("/tools"), 02755, 0755},
        };
        for (const auto &[name, mode, copied] : modes) {
            if (!name.endsWith(QStringLiteral("/pkg")) && !name.endsWith(QStringLiteral("/tools")))
                writeFile(src + name);
            QVERIFY(setGroup(src + name, *another));
            QCOMPARE(chmod(QFile::encodeName(src + name).constData(), mode), 0);
        }
        const QString mine = src + QStringLiteral("/mine.txt");
        writeFile(mine);
        QCOMPARE(chmod(QFile::encodeName(mine).constData(), 0640), 0);
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        QStringList sources;
        for (const char *name : {"/secret.txt", "/shared.txt", "/public.txt", "/shunned.txt", "/pkg", "/tools", "/mine.txt"})
            sources << src + QLatin1String(name);
        Task *copy = tasks.start(Task::Copy, sources, beta);
        QTRY_COMPARE(finished.size(), 1);
        QStringList expected;
        for (const char *name : {"/secret.txt", "/shared.txt", "/pkg"})
            expected << QStringLiteral("%1: copied without its group %2, so group %3 gets only what others get (%4)")
                            .arg(src + QLatin1String(name), groupName(*another), groupName(groupOf(beta + QLatin1String(name))),
                                 QString::fromLocal8Bit(strerror(EPERM)));
        QCOMPARE(copy->progress().errors, expected);
        QCOMPARE(copy->progress().state, Task::Failed);
        QCOMPARE(copy->progress().created.size(), sources.size());
        for (const auto &[name, mode, copied] : modes) {
            QVERIFY(groupOf(beta + name) != *another);
            QCOMPARE(modeOf(beta + name), copied);
        }
        QCOMPARE(groupOf(beta + QStringLiteral("/mine.txt")), groupOf(mine));
        QCOMPARE(modeOf(beta + QStringLiteral("/mine.txt")), mode_t(0640));
    }

    void crossDeviceMoveKeepsTheOriginalWhereItsGroupCannotStay() {
        struct stat shm {}, root {};
        if (stat("/dev/shm", &shm) != 0 || stat(QFile::encodeName(m_root.path()).constData(), &root) != 0 ||
            shm.st_dev == root.st_dev || access("/dev/shm", W_OK) != 0)
            QSKIP("needs /dev/shm on a separate, writable filesystem");
        const std::optional<gid_t> another = secondGroup();
        if (!another)
            QSKIP("needs a second group this user belongs to");
        QTemporaryDir other(QStringLiteral("/dev/shm/scout-test-XXXXXX"));
        QVERIFY(other.isValid());
        const QString from = makeTree() + QStringLiteral("/from"), into = other.path();
        const QString secret = from + QStringLiteral("/secret.txt"), readable = from + QStringLiteral("/public.txt"),
                      stays = from + QStringLiteral("/stays.txt"), tools = from + QStringLiteral("/tools"),
                      staysTools = from + QStringLiteral("/stays-tools");
        writeFile(tools + QStringLiteral("/inner.txt"));
        writeFile(staysTools + QStringLiteral("/inner.txt"));
        for (const auto &[file, mode] : {std::pair{secret, 0640}, std::pair{readable, 0644}, std::pair{stays, 0640},
                                         std::pair{tools + QStringLiteral("/inner.txt"), 0644}, std::pair{tools, 02755},
                                         std::pair{staysTools + QStringLiteral("/inner.txt"), 0644}, std::pair{staysTools, 02755}}) {
            if (!QFileInfo::exists(file))
                writeFile(file);
            QVERIFY(setGroup(file, *another));
            QCOMPARE(chmod(QFile::encodeName(file).constData(), mode_t(mode)), 0);
        }
        const auto reset = qScopeGuard([] { chownHook = {}; });
        chownHook = [group = *another](gid_t g) { return g == group ? EPERM : 0; };
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *move = tasks.start(Task::Move, {secret, readable, tools}, into);
        QTRY_COMPARE(finished.size(), 1);
        const QString kept = QStringLiteral("%1: copied, but the original was kept: the copy lacks some of its metadata");
        QCOMPARE(move->progress().errors,
                 (QStringList{kept.arg(secret),
                              QStringLiteral("%1: copied without its group %2, so group %3 gets only what others get (%4)")
                                  .arg(secret, groupName(*another), groupName(groupOf(into + QStringLiteral("/secret.txt"))),
                                       QString::fromLocal8Bit(strerror(EPERM))),
                              kept.arg(tools), QStringLiteral("%1: copied without its setgid bit (%2)").arg(tools, QString::fromLocal8Bit(strerror(EPERM)))}));
        QCOMPARE(move->progress().moved, (QList<QPair<QString, QString>>{{readable, into + QStringLiteral("/public.txt")}}));
        QCOMPARE(modeOf(secret), mode_t(0640));
        QCOMPARE(groupOf(secret), *another);
        QCOMPARE(modeOf(into + QStringLiteral("/secret.txt")), mode_t(0600));
        QVERIFY(!QFileInfo::exists(readable));
        QCOMPARE(modeOf(into + QStringLiteral("/public.txt")), mode_t(0644));
        QCOMPARE(modeOf(tools), mode_t(02755));
        QVERIFY(QFile::exists(tools + QStringLiteral("/inner.txt")));
        QCOMPARE(modeOf(into + QStringLiteral("/tools")), mode_t(0755));
        // A group the user is in stays, so nothing is lost.
        chownHook = {};
        Task *moved = tasks.start(Task::Move, {stays, staysTools}, into);
        QTRY_COMPARE(finished.size(), 2);
        QCOMPARE(moved->progress().errors, QStringList());
        QVERIFY(!QFileInfo::exists(stays) && !QFileInfo::exists(staysTools));
        QCOMPARE(groupOf(into + QStringLiteral("/stays.txt")), *another);
        QCOMPARE(modeOf(into + QStringLiteral("/stays.txt")), mode_t(0640));
        QCOMPARE(groupOf(into + QStringLiteral("/stays-tools")), *another);
        QCOMPARE(modeOf(into + QStringLiteral("/stays-tools")), mode_t(02755));
    }

    // A list's group entry is meant for the original's group, and a folder's
    // default list's for the group of what is made there later, which in a copy
    // made by someone else is another. Where the group can't stay, only that
    // entry is narrowed: named users and groups keep their rights.
    void listsGiveACopysNewGroupNoMoreThanOthers() {
        const std::optional<gid_t> another = secondGroup();
        if (!another)
            QSKIP("needs a second group this user belongs to");
        const QString base = makeTree(), src = base + QStringLiteral("/src"), beta = base + QStringLiteral("/beta");
        // The rights of the owner, of nobody, of the group, the most of these, and of others.
        const QByteArray groupWrites = accessList(65534, {6, 6, 6, 6, 0}), groupNarrowed = accessList(65534, {6, 6, 0, 6, 0});
        const QByteArray later = accessList(65534, {7, 5, 7, 7, 0}), laterNarrowed = accessList(65534, {7, 5, 0, 5, 0});
        // The rights of the owner, of the group nogroup, of the group, the most of these, and of others.
        auto withGroup = [](std::array<quint16, 5> r) {
            return listOf({{0x01, r[0], kNoId}, {0x04, r[2], kNoId}, {0x08, r[1], 65534}, {0x10, r[3], kNoId}, {0x20, r[4], kNoId}});
        };
        struct Item {
            QString name;
            mode_t mode;
            const char *list;
            QByteArray had, copied;
            mode_t copiedMode;
            bool narrowed;
        };
        const QList<Item> items = {
            {QStringLiteral("named.txt"), 0660, kAccessList, groupWrites, groupNarrowed, 0660, true},
            {QStringLiteral("grouped.txt"), 0660, kAccessList, withGroup({6, 4, 6, 6, 0}), withGroup({6, 4, 0, 4, 0}), 0640, true},
            {QStringLiteral("nothing.txt"), 0660, kAccessList, groupNarrowed, groupNarrowed, 0660, false},
            // The mask takes from the group what others don't get, until it is widened.
            {QStringLiteral("masked.txt"), 0644, kAccessList, accessList(65534, {6, 4, 6, 4, 4}), accessList(65534, {6, 4, 4, 4, 4}), 0644, false},
            // Then nobody may do less, so the mask and the mode stay.
            {QStringLiteral("hidden.txt"), 0644, kAccessList, accessList(65534, {6, 0, 2, 4, 4}), accessList(65534, {6, 0, 0, 4, 4}), 0644, false},
            {QStringLiteral("team"), 02755, kDefaultList, later, laterNarrowed, 0755, true},
            {QStringLiteral("bare"), 02755, kDefaultList, listWithoutMask({7, 7, 0}), listWithoutMask({7, 0, 0}), 0755, true},
            {QStringLiteral("plain"), 0755, kDefaultList, later, laterNarrowed, 0755, true},
        };
        QStringList sources;
        for (const Item &item : items) {
            sources << src + u'/' + item.name;
            if (item.list == kAccessList)
                writeFile(sources.last());
            else
                QDir().mkpath(sources.last());
            QVERIFY(setGroup(sources.last(), *another));
            QCOMPARE(chmod(QFile::encodeName(sources.last()).constData(), item.mode), 0);
            if (const int error = setAttribute(sources.last(), item.list, item.had))
                QSKIP(qPrintable(QStringLiteral("no access control lists here: ") + QString::fromLocal8Bit(strerror(error))));
            QCOMPARE(modeOf(sources.last()), item.mode);
        }
        const auto reset = qScopeGuard([] { chownHook = {}; });
        chownHook = [group = *another](gid_t g) { return g == group ? EPERM : 0; };
        const QString line = QStringLiteral("%1: copied without its group %2, so group %3 gets only what others get (%4)");
        const QString refused = QString::fromLocal8Bit(strerror(EPERM));
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *copy = tasks.start(Task::Copy, sources, beta);
        QTRY_COMPARE(finished.size(), 1);
        QStringList expected;
        for (const Item &item : items) {
            const QString copied = beta + u'/' + item.name;
            if (item.narrowed)
                expected << line.arg(src + u'/' + item.name, groupName(*another), groupName(groupOf(copied)), refused);
            QCOMPARE(attribute(copied, item.list), std::optional(item.copied));
            QCOMPARE(modeOf(copied), item.copiedMode);
        }
        QCOMPARE(copy->progress().errors, expected);

        struct stat shm {}, root {};
        if (stat("/dev/shm", &shm) != 0 || stat(QFile::encodeName(m_root.path()).constData(), &root) != 0 ||
            shm.st_dev == root.st_dev || access("/dev/shm", W_OK) != 0)
            QSKIP("copies checked; moves need /dev/shm on a separate, writable filesystem");
        QTemporaryDir other(QStringLiteral("/dev/shm/scout-test-XXXXXX"));
        QVERIFY(other.isValid());
        const QString into = other.path();
        Task *move = tasks.start(Task::Move, sources, into);
        QTRY_COMPARE(finished.size(), 2);
        expected.clear();
        QList<QPair<QString, QString>> moved;
        for (const Item &item : items) {
            const QString source = src + u'/' + item.name, copied = into + u'/' + item.name;
            QCOMPARE(attribute(copied, item.list), std::optional(item.copied));
            if (!item.narrowed) {
                moved.append({source, copied});
                QVERIFY(!QFileInfo::exists(source));
                continue;
            }
            expected << QStringLiteral("%1: copied, but the original was kept: the copy lacks some of its metadata").arg(source);
            if (item.mode & S_ISGID)
                expected << QStringLiteral("%1: copied without its setgid bit (%2)").arg(source, refused);
            expected << line.arg(source, groupName(*another), groupName(groupOf(copied)), refused);
            QCOMPARE(attribute(source, item.list), std::optional(item.had));
            QCOMPARE(modeOf(source), item.mode);
        }
        QCOMPARE(move->progress().errors, expected);
        QCOMPARE(move->progress().moved, moved);
    }

    // File capabilities belong to the system the file is on, as a setuid bit
    // does: a copy doesn't get them, and a move that would lose them keeps the original.
    void crossDeviceMoveKeepsTheOriginalOfAFileWithCapabilities() {
        struct stat shm {}, root {};
        if (stat("/dev/shm", &shm) != 0 || stat(QFile::encodeName(m_root.path()).constData(), &root) != 0 ||
            shm.st_dev == root.st_dev || access("/dev/shm", W_OK) != 0)
            QSKIP("needs /dev/shm on a separate, writable filesystem");
        QTemporaryDir other(QStringLiteral("/dev/shm/scout-test-XXXXXX"));
        QVERIFY(other.isValid());
        const QString base = makeTree(), from = base + QStringLiteral("/from"), into = other.path();
        const QString capable = from + QStringLiteral("/capable"), plain = from + QStringLiteral("/plain");
        writeFile(capable);
        writeFile(plain);
        const auto reset = qScopeGuard([] {
            fakeCapabilities = false;
            syncHook = {};
        });
        fakeCapabilities = true;
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *copy = tasks.start(Task::Copy, {capable}, base + QStringLiteral("/beta"));
        QTRY_COMPARE(finished.size(), 1);
        QCOMPARE(copy->progress().errors, QStringList());
        QVERIFY(QFile::exists(base + QStringLiteral("/beta/capable")));
        Task *move = tasks.start(Task::Move, {capable, plain}, into);
        QTRY_COMPARE(finished.size(), 2);
        QCOMPARE(move->progress().errors,
                 (QStringList{QStringLiteral("%1: copied, but the original was kept: the copy lacks some of its metadata").arg(capable),
                              QStringLiteral("%1: copied without its file capabilities (%2)").arg(capable, QString::fromLocal8Bit(strerror(EPERM)))}));
        QCOMPARE(move->progress().moved, (QList<QPair<QString, QString>>{{plain, into + QStringLiteral("/plain")}}));
        QVERIFY(QFile::exists(capable));
        QVERIFY(QFile::exists(into + QStringLiteral("/capable")));
        // Nor does one that gets them after it was copied.
        const QString later = from + QStringLiteral("/later/capable");
        writeFile(later);
        QVERIFY(QDir().mkpath(into + QStringLiteral("/later")));
        fakeCapabilities = false;
        // Runs once everything is copied and before any original is removed.
        syncHook = [] {
            fakeCapabilities = true;
            return 0;
        };
        move = tasks.start(Task::Move, {later}, into + QStringLiteral("/later"));
        QTRY_COMPARE(finished.size(), 3);
        QCOMPARE(move->progress().errors, QStringList{QStringLiteral("%1: copied, but the original was kept: it changed during the move").arg(later)});
        QVERIFY(QFile::exists(later));
    }

    // On a disk that doesn't keep modes, such as vfat, every file gets the
    // access its mount options give, and a group's bits mean nothing. There a
    // group that can't stay isn't lost, but any other failure to set the mode is.
    void crossDeviceMoveCountsTheGroupOnlyWhereModesHold() {
        struct stat shm {}, root {};
        if (stat("/dev/shm", &shm) != 0 || stat(QFile::encodeName(m_root.path()).constData(), &root) != 0 ||
            shm.st_dev == root.st_dev || access("/dev/shm", W_OK) != 0)
            QSKIP("needs /dev/shm on a separate, writable filesystem");
        const std::optional<gid_t> another = secondGroup();
        if (!another)
            QSKIP("needs a second group this user belongs to");
        QTemporaryDir other(QStringLiteral("/dev/shm/scout-test-XXXXXX"));
        QVERIFY(other.isValid());
        const QString base = makeTree(), from = base + QStringLiteral("/from"), into = other.path();
        const auto reset = qScopeGuard([] {
            chownHook = {};
            chmodHook = {};
        });
        chownHook = [group = *another](gid_t g) { return g == group ? EPERM : 0; };
        const QString kept = QStringLiteral("%1: copied, but the original was kept: the copy lacks some of its metadata");
        auto without = [](const QString &source, const char *what, int err) {
            return QStringLiteral("%1: copied without %2 (%3)").arg(source, QLatin1String(what), QString::fromLocal8Bit(strerror(err)));
        };
        auto narrowed = [&](const QString &source) {
            return QStringLiteral("%1: copied without its group %2, so group %3 gets only what others get (%4)")
                .arg(source, groupName(*another), groupName(groupOf(into + u'/' + QFileInfo(source).fileName())),
                     QString::fromLocal8Bit(strerror(EPERM)));
        };
        enum Outcome { Moves, KeptForItsGroup, KeptForItsMode, KeptForItsSetuidBit, KeptForItsStickyBit };
        struct Item {
            const char *name;
            bool folder;
            mode_t mode;
            std::function<int(mode_t)> chmod;
            Outcome outcome;
            int err; // why the copy lacks its mode or a bit
            mode_t copied;
        };
        // Takes the first `count` modes asked for, and then answers `then`.
        auto takesFirst = [](int count, int then) {
            return [count, then](mode_t) mutable { return count-- > 0 ? 0 : then; };
        };
        // Files are made 0600 and folders 0700, which 0640 and 0750 narrow to,
        // so a disk that ignores modes can show the one asked for.
        const Item items[] = {
            {"held", false, 0640, {}, KeptForItsGroup, 0, 0600},
            {"folder", true, 0750, {}, KeptForItsGroup, 0, 0700},
            // vfat changes nothing for a mode it can't show and still reports success.
            {"ignored", false, 0640, [](mode_t) { return -1; }, Moves, 0, 0600},
            {"shared", false, 0664, [](mode_t) { return -1; }, Moves, 0, 0600},
            {"unsupported", false, 0640, [](mode_t) { return EOPNOTSUPP; }, Moves, 0, 0600},
            // One that takes modes and then stops is failing, whatever it shows.
            {"fickle", false, 0640, takesFirst(2, -1), KeptForItsMode, EOPNOTSUPP, 0200},
            // A disk that fails otherwise may keep modes.
            {"refused", false, 0640, [](mode_t) { return EPERM; }, KeptForItsMode, EPERM, 0600},
            {"broken", false, 0640, [](mode_t) { return EIO; }, KeptForItsMode, EIO, 0600},
            // And never leaves a folder so that its owner can't open it.
            {"stuck", true, 0750, takesFirst(1, EIO), KeptForItsMode, EIO, 0700},
            // A disk that refuses sticky bits doesn't get to let everyone write
            // where anyone could then remove what others put there.
            {"sticky", true, 01777, [](mode_t m) { return (m & 07000) ? EPERM : 0; }, KeptForItsStickyBit, EPERM, 0755},
            // vfat refuses setuid bits and the like, and ignores the rest.
            {"setuid", false, 04750, [](mode_t m) { return (m & 07000) ? EPERM : -1; }, KeptForItsSetuidBit, EPERM, 0600},
        };
        // Finding out never gives anyone more than the copy gets, but the owner
        // the right to read where it gets no right to read or run it.
        std::mutex askedLock;
        QList<mode_t> asked;
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        for (const Item &item : items) {
            const QString path = from + u'/' + QLatin1String(item.name);
            if (item.folder)
                QVERIFY(QDir().mkpath(path));
            else
                writeFile(path);
            QVERIFY(setGroup(path, *another));
            chmod(QFile::encodeName(path).constData(), item.mode);
            QCOMPARE(groupOf(path), *another);
            if (modeOf(path) != item.mode)
                QSKIP(qPrintable(QStringLiteral("this file system refuses mode %1").arg(item.mode, 0, 8)));
            {
                const std::lock_guard lock(askedLock);
                asked.clear();
            }
            chmodHook = [&askedLock, &asked, hook = item.chmod](mode_t m) mutable {
                const std::lock_guard lock(askedLock);
                asked << m;
                return hook ? hook(m) : 0;
            };
            Task *move = tasks.start(Task::Move, {path}, into);
            QTRY_COMPARE(finished.size(), qsizetype(&item - items + 1));
            chmodHook = {};
            QStringList errors;
            if (item.outcome == KeptForItsGroup)
                errors = {kept.arg(path), narrowed(path)};
            else if (item.outcome == KeptForItsMode)
                errors = {kept.arg(path), without(path, "its mode", item.err), narrowed(path)};
            else if (item.outcome == KeptForItsSetuidBit)
                errors = {kept.arg(path), without(path, "its setuid bit", item.err)};
            else if (item.outcome == KeptForItsStickyBit)
                errors = {kept.arg(path), without(path, "its sticky bit", item.err)};
            QVERIFY2(move->progress().errors == errors,
                     qPrintable(QStringLiteral("%1 gave: %2").arg(QLatin1String(item.name), move->progress().errors.join(u'|'))));
            QCOMPARE(QFileInfo::exists(path), item.outcome != Moves);
            if (item.outcome != Moves)
                QCOMPARE(modeOf(path), item.mode);
            QVERIFY2(modeOf(into + u'/' + QLatin1String(item.name)) == item.copied,
                     qPrintable(QStringLiteral("%1 copied as %2").arg(QLatin1String(item.name)).arg(modeOf(into + u'/' + QLatin1String(item.name)), 0, 8)));
            const mode_t most = (item.mode & ~mode_t(S_IRWXG)) | (item.mode & ((item.mode & S_IRWXO) << 3));
            const mode_t allowed = most | ((most & 0555) ? 0 : S_IRUSR);
            const std::lock_guard lock(askedLock);
            QVERIFY(!asked.isEmpty());
            for (const mode_t m : std::as_const(asked))
                QVERIFY2((m & ~allowed) == 0, qPrintable(QStringLiteral("%1 asked for %2").arg(QLatin1String(item.name)).arg(m, 0, 8)));
        }
    }

    // A copy gets no setuid bit, nor a setgid bit for another group, but a
    // folder's setgid and sticky bits are its own, and a disk that refuses them says so.
    void copiesSaySpecialBitsTheDiskRefuses() {
        const QString base = makeTree(), src = base + QStringLiteral("/src"), beta = base + QStringLiteral("/beta");
        const QString sticky = src + QStringLiteral("/sticky"), shared = src + QStringLiteral("/shared");
        for (const QString &path : {sticky, shared})
            QVERIFY(QDir().mkpath(path));
        chmod(QFile::encodeName(sticky).constData(), 01777);
        chmod(QFile::encodeName(shared).constData(), 02775);
        if (modeOf(sticky) != 01777 || modeOf(shared) != 02775)
            QSKIP("this file system refuses sticky or setgid bits on folders");
        const auto reset = qScopeGuard([] { chmodHook = {}; });
        chmodHook = [](mode_t m) { return (m & 07000) ? EPERM : 0; };
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *copy = tasks.start(Task::Copy, {sticky, shared}, beta);
        QTRY_COMPARE(finished.size(), 1);
        const QString refused = QString::fromLocal8Bit(strerror(EPERM));
        QCOMPARE(copy->progress().errors, (QStringList{QStringLiteral("%1: copied without its sticky bit (%2)").arg(sticky, refused),
                                                       QStringLiteral("%1: copied without its setgid bit (%2)").arg(shared, refused)}));
        QCOMPARE(modeOf(beta + QStringLiteral("/sticky")), mode_t(0755));
        QCOMPARE(modeOf(beta + QStringLiteral("/shared")), mode_t(0775));
    }

    // On a disk without modes, a group that can't stay isn't lost, but the
    // attributes and lists such a disk can't hold still are.
    void crossDeviceMoveToADiskWithoutModesStillKeepsWhatItCannotHold() {
        struct stat shm {}, root {};
        if (stat("/dev/shm", &shm) != 0 || stat(QFile::encodeName(m_root.path()).constData(), &root) != 0 ||
            shm.st_dev == root.st_dev || access("/dev/shm", W_OK) != 0)
            QSKIP("needs /dev/shm on a separate, writable filesystem");
        const std::optional<gid_t> another = secondGroup();
        if (!another)
            QSKIP("needs a second group this user belongs to");
        QTemporaryDir other(QStringLiteral("/dev/shm/scout-test-XXXXXX"));
        QVERIFY(other.isValid());
        const QString from = makeTree() + QStringLiteral("/from"), into = other.path();
        const QString tagged = from + QStringLiteral("/tagged.txt"), listed = from + QStringLiteral("/listed.txt"),
                      plain = from + QStringLiteral("/plain.txt");
        for (const QString &path : {tagged, listed, plain}) {
            writeFile(path);
            QVERIFY(setGroup(path, *another));
            QCOMPARE(chmod(QFile::encodeName(path).constData(), 0640), 0);
        }
        const QByteArray origin = "https://example.org/download";
        if (const int error = setAttribute(tagged, "user.xdg.origin.url", origin))
            QSKIP(qPrintable(QStringLiteral("no extended attributes here: ") + QString::fromLocal8Bit(strerror(error))));
        const QByteArray list = accessList(getuid(), {6, 4, 4, 4, 0});
        const bool hasList = setAttribute(listed, kAccessList, list) == 0;
        const auto reset = qScopeGuard([] {
            chownHook = {};
            chmodHook = {};
            setxattrHook = {};
        });
        // As a vfat USB stick: one group, no modes, no attributes.
        chownHook = [group = *another](gid_t g) { return g == group ? EPERM : 0; };
        chmodHook = [](mode_t) { return -1; };
        setxattrHook = [](const char *) { return EOPNOTSUPP; };
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *move = tasks.start(Task::Move, {tagged, listed, plain}, into);
        QTRY_COMPARE(finished.size(), 1);
        const QString unsupported = QString::fromLocal8Bit(strerror(EOPNOTSUPP));
        const QString kept = QStringLiteral("%1: copied, but the original was kept: the copy lacks some of its metadata");
        QStringList expected = {kept.arg(tagged), QStringLiteral("%1: copied without user.xdg.origin.url (%2)").arg(tagged, unsupported)};
        QList<QPair<QString, QString>> moved;
        if (hasList)
            expected << kept.arg(listed)
                     << QStringLiteral("%1: copied without its access control list, so only its owner has access (%2)").arg(listed, unsupported);
        else
            moved.append({listed, into + QStringLiteral("/listed.txt")});
        moved.append({plain, into + QStringLiteral("/plain.txt")});
        QCOMPARE(move->progress().errors, expected);
        QCOMPARE(move->progress().moved, moved);
        QCOMPARE(attribute(tagged, "user.xdg.origin.url"), std::optional(origin));
        if (hasList)
            QCOMPARE(attribute(listed, kAccessList), std::optional(list));
        QVERIFY(!QFileInfo::exists(plain));
    }

    // Only a group narrowed through the mode means nothing on a disk without
    // modes. One narrowed through a list the disk keeps still counts.
    void crossDeviceMoveToADiskWithoutModesReportsAGroupNarrowedThroughAList() {
        struct stat shm {}, root {};
        if (stat("/dev/shm", &shm) != 0 || stat(QFile::encodeName(m_root.path()).constData(), &root) != 0 ||
            shm.st_dev == root.st_dev || access("/dev/shm", W_OK) != 0)
            QSKIP("needs /dev/shm on a separate, writable filesystem");
        const std::optional<gid_t> another = secondGroup();
        if (!another)
            QSKIP("needs a second group this user belongs to");
        QTemporaryDir other(QStringLiteral("/dev/shm/scout-test-XXXXXX"));
        QVERIFY(other.isValid());
        const QString from = makeTree() + QStringLiteral("/from"), into = other.path();
        const QString listed = from + QStringLiteral("/listed.txt"), team = from + QStringLiteral("/team"),
                      plain = from + QStringLiteral("/plain.txt");
        writeFile(listed);
        writeFile(plain);
        QVERIFY(QDir().mkpath(team));
        // The rights of the owner, of nobody, of the group, the most of these, and of others.
        const QList<std::tuple<QString, mode_t, const char *, QByteArray>> items = {
            {listed, 0660, kAccessList, accessList(65534, {6, 6, 6, 6, 0})},
            // Its mode gives the group no more than others; its default list does.
            {team, 0755, kDefaultList, accessList(65534, {7, 5, 7, 7, 0})},
            {plain, 0640, nullptr, {}},
        };
        for (const auto &[path, mode, list, value] : items) {
            QVERIFY(setGroup(path, *another));
            QCOMPARE(chmod(QFile::encodeName(path).constData(), mode), 0);
            if (list) {
                if (const int error = setAttribute(path, list, value))
                    QSKIP(qPrintable(QStringLiteral("no access control lists here: ") + QString::fromLocal8Bit(strerror(error))));
            }
            QCOMPARE(modeOf(path), mode);
        }
        const auto reset = qScopeGuard([] {
            chownHook = {};
            chmodHook = {};
        });
        chownHook = [group = *another](gid_t g) { return g == group ? EPERM : 0; };
        chmodHook = [](mode_t) { return -1; };
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *move = tasks.start(Task::Move, {listed, team, plain}, into);
        QTRY_COMPARE(finished.size(), 1);
        const QString kept = QStringLiteral("%1: copied, but the original was kept: the copy lacks some of its metadata");
        auto narrowed = [&](const QString &source) {
            return QStringLiteral("%1: copied without its group %2, so group %3 gets only what others get (%4)")
                .arg(source, groupName(*another), groupName(groupOf(into + u'/' + QFileInfo(source).fileName())),
                     QString::fromLocal8Bit(strerror(EPERM)));
        };
        QCOMPARE(move->progress().errors, (QStringList{kept.arg(listed), narrowed(listed), kept.arg(team), narrowed(team)}));
        QCOMPARE(move->progress().moved, (QList<QPair<QString, QString>>{{plain, into + QStringLiteral("/plain.txt")}}));
        QCOMPARE(attribute(into + QStringLiteral("/listed.txt"), kAccessList), std::optional(accessList(65534, {6, 6, 0, 6, 0})));
        QCOMPARE(attribute(into + QStringLiteral("/team"), kDefaultList), std::optional(accessList(65534, {7, 5, 0, 5, 0})));
        QVERIFY(QFileInfo::exists(listed) && QFileInfo::exists(team));
    }

    // ramfs holds neither attributes nor lists, and a child run can mount one
    // without root in its own user and mount namespace.
    void crossDeviceMoveToRamfsKeepsWhatItCannotHold() {
        if (!qEnvironmentVariableIsSet("SCOUT_RAMFS_CHILD")) {
            const QString unshare = QStandardPaths::findExecutable(QStringLiteral("unshare"));
            if (unshare.isEmpty())
                QSKIP("needs unshare from util-linux");
            const QString childTmp = m_root.path() + QStringLiteral("/ramfs-child");
            QVERIFY(QDir().mkpath(childTmp));
            QProcessEnvironment env = QProcessEnvironment::systemEnvironment();
            env.insert(QStringLiteral("SCOUT_RAMFS_CHILD"), QStringLiteral("1"));
            env.insert(QStringLiteral("TMPDIR"), childTmp);
            QProcess child;
            child.setProcessEnvironment(env);
            child.setProcessChannelMode(QProcess::MergedChannels);
            child.start(unshare, {QStringLiteral("-rm"), QCoreApplication::applicationFilePath(),
                                  QStringLiteral("crossDeviceMoveToRamfsKeepsWhatItCannotHold")});
            QVERIFY(child.waitForFinished(2 * 60 * 1000));
            const QString output = QString::fromLocal8Bit(child.readAll());
            QVERIFY2(child.exitStatus() == QProcess::NormalExit, qPrintable(output));
            // unshare says why it couldn't start the run.
            if (!output.contains(QLatin1String("Start testing")) && output.startsWith(QLatin1String("unshare:")))
                QSKIP(qPrintable(QStringLiteral("no user namespaces here: ") + output.trimmed()));
            QVERIFY2(child.exitCode() == 0, qPrintable(output));
            for (const QString &line : output.split(u'\n'))
                if (line.startsWith(QLatin1String("SKIP   : ScoutTest::crossDeviceMoveToRamfsKeepsWhatItCannotHold")))
                    QSKIP(qPrintable(QStringLiteral("child: ") + line.trimmed()));
            return;
        }
        const QString into = m_root.path() + QStringLiteral("/ramfs");
        QVERIFY(QDir().mkpath(into));
        if (mount("none", QFile::encodeName(into).constData(), "ramfs", 0, nullptr) != 0)
            QSKIP(qPrintable(QStringLiteral("can't mount ramfs: ") + QString::fromLocal8Bit(strerror(errno))));
        const auto unmount = qScopeGuard([&] { umount2(QFile::encodeName(into).constData(), MNT_DETACH); });
        const QString from = makeTree() + QStringLiteral("/from");
        const QString tagged = from + QStringLiteral("/tagged.txt"), listed = from + QStringLiteral("/listed.txt"),
                      plain = from + QStringLiteral("/plain.txt"), pkg = from + QStringLiteral("/pkg"),
                      inner = pkg + QStringLiteral("/inner.txt");
        for (const QString &path : {tagged, listed, plain, inner, pkg + QStringLiteral("/other.txt")})
            writeFile(path);
        const QByteArray origin = "https://example.org/download", referrer = "https://example.org/";
        for (const QString &path : {tagged, inner}) {
            for (const auto &[name, value] : {std::pair("user.xdg.origin.url", origin), std::pair("user.xdg.referrer.url", referrer)})
                if (const int error = setAttribute(path, name, value))
                    QSKIP(qPrintable(QStringLiteral("no extended attributes here: ") + QString::fromLocal8Bit(strerror(error))));
        }
        QCOMPARE(chmod(QFile::encodeName(listed).constData(), 0640), 0);
        const QByteArray list = accessList(getuid(), {6, 4, 4, 4, 0});
        const bool hasList = setAttribute(listed, kAccessList, list) == 0;
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *move = tasks.start(Task::Move, {tagged, listed, pkg, plain}, into);
        QTRY_COMPARE(finished.size(), 1);
        const QString unsupported = QString::fromLocal8Bit(strerror(EOPNOTSUPP));
        const QString kept = QStringLiteral("%1: copied, but the original was kept: the copy lacks some of its metadata");
        const QString lost = QStringLiteral("%1: copied without user.xdg.origin.url, user.xdg.referrer.url (%2)");
        QStringList expected = {kept.arg(tagged), lost.arg(tagged, unsupported)};
        QList<QPair<QString, QString>> moved;
        if (hasList)
            expected << kept.arg(listed)
                     << QStringLiteral("%1: copied without its access control list, so only its owner has access (%2)").arg(listed, unsupported);
        else
            moved.append({listed, into + QStringLiteral("/listed.txt")});
        expected << kept.arg(pkg) << lost.arg(inner, unsupported);
        moved.append({plain, into + QStringLiteral("/plain.txt")});
        QCOMPARE(move->progress().errors, expected);
        QCOMPARE(move->progress().moved, moved);
        for (const QString &path : {tagged, inner}) {
            QCOMPARE(attribute(path, "user.xdg.origin.url"), std::optional(origin));
            QCOMPARE(attribute(path, "user.xdg.referrer.url"), std::optional(referrer));
        }
        if (hasList)
            QCOMPARE(attribute(listed, kAccessList), std::optional(list));
        QVERIFY(QFileInfo::exists(pkg + QStringLiteral("/other.txt")));
        QVERIFY(!QFileInfo::exists(plain));
        for (const QString &name : {QStringLiteral("/tagged.txt"), QStringLiteral("/pkg/inner.txt"), QStringLiteral("/plain.txt")})
            QVERIFY(QFileInfo::exists(into + name));
    }

    void partlyReadFoldersFailTheCopy() {
        const QString base = makeTree();
        for (int i = 0; i < 5; ++i)
            writeFile(base + QStringLiteral("/broken/%1.txt").arg(i));
        const auto reset = qScopeGuard([] { breakReaddir = false; });
        breakReaddir = true;
        TaskManager tasks;
        QSignalSpy finished(&tasks, &TaskManager::taskFinished);
        Task *copy = tasks.start(Task::Copy, {base + QStringLiteral("/broken")}, base + QStringLiteral("/beta"));
        QTRY_COMPARE(finished.size(), 1);
        QCOMPARE(copy->progress().state, Task::Failed);
        QCOMPARE(QDir(base + QStringLiteral("/beta")).entryList(QDir::AllEntries | QDir::NoDotAndDotDot | QDir::Hidden), QStringList());
    }

    void newFolderIsMadeInTheCurrentOne() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        keys(w, QStringLiteral("A"));
        QVERIFY(w.prompt()->isOpen());
        keys(w, QStringLiteral("photos"));
        key(w, Qt::Key_Return);
        QVERIFY(QFileInfo(base + QStringLiteral("/photos")).isDir());
        // Nothing typed, nothing made.
        keys(w, QStringLiteral("A"));
        key(w, Qt::Key_Return);
        QVERIFY(!w.prompt()->isOpen());
        QVERIFY(w.statusBar()->message().contains(QStringLiteral("photos")));
    }

    void contextMenuKeepsItsFile() {
        const QString base = makeTree();
        MainWindow w(base, false);
        w.show();
        QTRY_VERIFY(w.isIdle());
        const int file = rowOf(w, QStringLiteral("file2.txt")), other = rowOf(w, QStringLiteral("notes.md"));
        auto choose = [](QMenu *menu, const QString &label) {
            for (QAction *a : menu->actions())
                if (a->text().section(u'\t', 0, 0) == label)
                    return a->trigger();
            QFAIL(qPrintable(label));
        };
        for (const char *label : {"Copy", "Cut", "Copy Path", "Rename…", "Properties", "Move to Trash"}) {
            withContextMenu(w, file, [&](QMenu *menu) {
                w.currentView()->setCurrentRow(other);
                choose(menu, QString::fromUtf8(label));
            });
            QCOMPARE(currentName(w), QStringLiteral("file2.txt"));
            if (w.prompt()->isOpen()) {
                QCOMPARE(w.prompt()->text(), QStringLiteral("file2.txt"));
                key(w, Qt::Key_Escape);
            } else if (QLatin1String(label).startsWith(QLatin1String("Copy")) || QLatin1String(label) == QLatin1String("Cut")) {
                QCOMPARE(QGuiApplication::clipboard()->text(), base + QStringLiteral("/file2.txt"));
            }
        }
        QTRY_VERIFY(!QFile::exists(base + QStringLiteral("/file2.txt")));
        QVERIFY(QFile::exists(base + QStringLiteral("/notes.md")));
        QTRY_COMPARE(rowOf(w, QStringLiteral("file2.txt")), -1);

        // The file goes away while the menu is open, and the cursor lands on another one.
        withContextMenu(w, rowOf(w, QStringLiteral("file10.txt")), [&](QMenu *menu) {
            QVERIFY(QFile::remove(base + QStringLiteral("/file10.txt")));
            w.currentModel()->reload();
            QTRY_COMPARE(rowOf(w, QStringLiteral("file10.txt")), -1);
            choose(menu, QStringLiteral("Move to Trash"));
        });
        QVERIFY(w.statusBar()->message().contains(QStringLiteral("file10.txt is not listed any more")));
        // Another folder opens under the menu.
        withContextMenu(w, -1, [&](QMenu *menu) {
            QVERIFY(w.cd(base + QStringLiteral("/alpha")));
            choose(menu, QStringLiteral("New Folder…"));
        });
        QVERIFY(!w.prompt()->isOpen());
        QVERIFY(w.tasks()->waitForAll(5000));
        QCOMPARE(w.tasks()->tasks().size(), 1);
        QVERIFY(QFile::exists(base + QStringLiteral("/notes.md")));
    }

    void savingAsAFolderNeverTakesAFile() {
        const QString base = makeTree();
        ChooserRequest req;
        req.mode = ChooserRequest::Mode::Save;
        req.currentFolder = base;
        int calls = 0;
        MainWindow w(base, false);
        w.setChooser(req, [&](const ChooserResult &) { ++calls; });
        w.show();
        QTRY_VERIFY(w.isIdle());
        QLineEdit *name = w.chooserBar()->nameEdit();
        for (const char *typed : {"notes.md/", "fresh/", "fresh/."}) {
            name->setText(QLatin1String(typed));
            QTest::keyClick(name, Qt::Key_Return);
            QVERIFY(!w.prompt()->isOpen());
            QCOMPARE(calls, 0);
            QVERIFY2(w.statusBar()->message().startsWith(QStringLiteral("no such folder")), typed);
        }
        name->setText(QStringLiteral("alpha/"));
        QTest::keyClick(name, Qt::Key_Return);
        QCOMPARE(w.cwd(), base + QStringLiteral("/alpha"));
        QCOMPARE(calls, 0);
    }

    void pastedTextIsNeverCut() {
        const QString base = makeTree();
        QMimeData data;
        data.setData(QStringLiteral("x-special/gnome-copied-files"), "cut\nhttps://example.com/remote.txt");
        data.setText(base + QStringLiteral("/notes.md"));
        const ClipboardFiles files = parseFileMimeData(&data);
        QCOMPARE(files.paths, QStringList{base + QStringLiteral("/notes.md")});
        QVERIFY(!files.cut);
    }

    void showItemsGroupsByFolder() {
        const QString base = makeTree();
        const QList<MainWindow *> windows = service::showItems(
            {QUrl::fromLocalFile(base + QStringLiteral("/notes.md")).toString(), base + QStringLiteral("/file2.txt"),
             base + QStringLiteral("/alpha/one.md")},
            false);
        QCOMPARE(windows.size(), 2);
        windows[0]->show();
        QTRY_VERIFY(windows[0]->isIdle());
        QCOMPARE(windows[0]->cwd(), base);
        QCOMPARE(currentName(*windows[0]), QStringLiteral("notes.md"));
        QCOMPARE(windows[0]->marks()->size(), 2);
        QCOMPARE(windows[1]->cwd(), base + QStringLiteral("/alpha"));
        qDeleteAll(windows);
    }
};

int main(int argc, char *argv[]) {
    if (argc == 3 && std::strcmp(argv[1], "--crash-child") == 0)
        crashChild(argv[2]);
    if (argc == 3 && std::strcmp(argv[1], "--mount-child") == 0)
        return mountChild(QString::fromLocal8Bit(argv[2]));
    QApplication app(argc, argv);
    app.setAttribute(Qt::AA_Use96Dpi, true);
    ScoutTest test;
    QTEST_SET_MAIN_SOURCE_PATH
    return QTest::qExec(&test, argc, argv);
}
#include "test_scout.moc"
