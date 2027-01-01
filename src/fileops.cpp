#include "fileops.h"

#include <QCoreApplication>
#include <QDateTime>
#include <QDeadlineTimer>
#include <QDir>
#include <QElapsedTimer>
#include <QFile>
#include <QFileInfo>
#include <QHash>
#include <QRandomGenerator>
#include <QRegularExpression>
#include <QStandardPaths>
#include <QThreadPool>
#include <QWaitCondition>
#include <QtEndian>

#include <algorithm>
#include <cerrno>
#include <climits>
#include <cstdio>
#include <cstring>
#include <dirent.h>
#include <fcntl.h>
#include <grp.h>
#include <memory>
#include <optional>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/xattr.h>
#include <unistd.h>

namespace {

constexpr int kTasksAtOnce = 2;
// TaskQueue lets only kTasksAtOnce run. The other threads look up the paths of
// waiting tasks right away, so renames see what those paths lead to.
constexpr int kThreads = 32;

QThreadPool *taskPool() {
    static QThreadPool *pool = [] {
        auto *p = new QThreadPool;
        p->setMaxThreadCount(kThreads);
        return p;
    }();
    return pool;
}

QString errnoString() { return QString::fromLocal8Bit(strerror(errno)); }

QString parentOf(const QString &path) {
    QString p = path;
    while (p.size() > 1 && p.endsWith(u'/'))
        p.chop(1);
    const int slash = int(p.lastIndexOf(u'/'));
    return slash <= 0 ? QStringLiteral("/") : p.left(slash);
}

QString baseName(const QString &path) {
    QString p = path;
    while (p.size() > 1 && p.endsWith(u'/'))
        p.chop(1);
    return p.mid(p.lastIndexOf(u'/') + 1);
}

QString joinPath(const QString &dir, const QString &name) {
    return dir.endsWith(u'/') ? dir + name : dir + u'/' + name;
}

QStringList childNames(const QByteArray &dir, QString *error) {
    QStringList names;
    DIR *d = opendir(dir.constData());
    if (!d) {
        *error = errnoString();
        return names;
    }
    while (true) {
        errno = 0;
        const dirent *de = readdir(d);
        if (!de) {
            if (errno != 0)
                *error = errnoString();
            break;
        }
        if (strcmp(de->d_name, ".") == 0 || strcmp(de->d_name, "..") == 0)
            continue;
        names << QFile::decodeName(de->d_name);
    }
    closedir(d);
    return names;
}

struct Attribute {
    QByteArray name;
    QByteArray value;
    bool operator==(const Attribute &) const = default;
};
using Attributes = QList<Attribute>;

constexpr char kAccessList[] = "system.posix_acl_access";

bool isAccessList(const QByteArray &name) { return name.startsWith("system.posix_acl_"); }

// Gives the group's own entry in an access control list no more than others
// get. Where the group may then do less, it also lowers the most that anyone
// but the owner may do to what the remaining entries need. Named users and
// groups keep their rights.
// `groupBits` gets the mode's group bits that go with the list, and `narrowed`
// whether the group may now do less. False, and the list left as it is, for a
// list in a form this doesn't know.
bool narrowGroupEntry(QByteArray *list, mode_t *groupBits, bool *narrowed) {
    // A version, then for each entry what it is for, its rights and whose they are, in little endian.
    enum : quint16 { Owner = 0x01, NamedUser = 0x02, Group = 0x04, NamedGroup = 0x08, Mask = 0x10, Others = 0x20 };
    constexpr qsizetype kHeader = 4, kEntry = 8;
    if (list->size() < kHeader || (list->size() - kHeader) % kEntry != 0 || qFromLittleEndian<quint32>(list->constData()) != 2)
        return false;
    auto rights = [list](qsizetype entry, qsizetype field = 2) {
        return qFromLittleEndian<quint16>(list->constData() + kHeader + entry * kEntry + field);
    };
    auto setRights = [list](qsizetype entry, quint16 value) { qToLittleEndian(value, list->data() + kHeader + entry * kEntry + 2); };
    qsizetype group = -1, mask = -1, others = -1;
    quint16 named = 0;
    for (qsizetype i = 0; i < (list->size() - kHeader) / kEntry; ++i) {
        switch (rights(i, 0)) {
        case Group: group = i; break;
        case Mask: mask = i; break;
        case Others: others = i; break;
        case NamedUser:
        case NamedGroup: named |= rights(i); break;
        case Owner: break;
        default: return false;
        }
    }
    if (group < 0 || others < 0)
        return false;
    const quint16 had = rights(group), allowed = rights(others), most = mask < 0 ? 07 : rights(mask);
    *narrowed = (had & most & ~allowed) != 0;
    // Also what the mask takes from the group for now, which a wider mask would give back.
    if (had & ~allowed)
        setRights(group, had & allowed);
    if (*narrowed && mask >= 0)
        setRights(mask, most & (named | (had & allowed)));
    *groupBits = mode_t(rights(mask < 0 ? group : mask) & 07) << 3;
    return true;
}

// Fills `out` through `read`, which reports the size it needs when given no
// buffer. 0 or an errno.
template <typename Read>
int readSized(QByteArray *out, const Read &read) {
    while (true) {
        const ssize_t size = read(nullptr, 0);
        if (size < 0)
            return errno;
        out->resize(size);
        if (size == 0)
            return 0;
        const ssize_t n = read(out->data(), size_t(size));
        if (n >= 0) {
            out->truncate(n);
            return 0;
        }
        // It has grown since.
        if (errno != ERANGE)
            return errno;
    }
}

// The user's own attributes and the access control lists of an open file or
// folder; 0 or an errno. The others belong to the system the file is on:
// security labels, and capabilities, which a copy doesn't get for the same
// reason that it isn't setuid. `capabilities`, if given, learns whether it has those.
int readAttributes(int fd, Attributes *attributes, bool *capabilities = nullptr) {
    QByteArray names;
    if (const int err = readSized(&names, [fd](char *buffer, size_t size) { return flistxattr(fd, buffer, size); }))
        return err == ENOTSUP || err == ENOSYS ? 0 : err;
    for (const QByteArray &name : names.split('\0')) {
        if (capabilities && name == "security.capability")
            *capabilities = true;
        if (!name.startsWith("user.") && !isAccessList(name))
            continue;
        QByteArray value;
        const int err = readSized(&value, [&](char *buffer, size_t size) { return fgetxattr(fd, name.constData(), buffer, size); });
        // Removed meanwhile.
        if (err == ENODATA)
            continue;
        if (err != 0)
            return err;
        attributes->append({name, value});
    }
    // A list can take away the owner's right to write, which setting the others
    // needs. Sorted, as the order they are listed in can change by itself.
    std::sort(attributes->begin(), attributes->end(), [](const Attribute &a, const Attribute &b) {
        return std::pair(isAccessList(a.name), a.name) < std::pair(isAccessList(b.name), b.name);
    });
    return 0;
}

// fchmod(), and then whether the disk took the mode: 0, the errno, or
// EOPNOTSUPP where it reports success and shows another. vfat and exFAT make
// modes up from how they were mounted, and quietly ignore what they can't show.
int setMode(int fd, mode_t mode) {
    if (fchmod(fd, mode) != 0)
        return errno;
    struct stat st {};
    return fstat(fd, &st) != 0 || (st.st_mode & 0777) == (mode & 0777) ? 0 : EOPNOTSUPP;
}

// What a disk that doesn't keep modes answers, unlike one that fails.
bool modesUnsupported(int err) { return err == EOPNOTSUPP || err == ENOSYS; }

QString groupName(gid_t gid) {
    struct group entry {};
    struct group *found = nullptr;
    for (size_t size = 1024; size <= (size_t(1) << 20); size *= 4) {
        std::vector<char> buffer(size);
        const int err = getgrgid_r(gid, &entry, buffer.data(), size, &found);
        if (err == 0 && found)
            return QString::fromLocal8Bit(found->gr_name);
        if (err != ERANGE)
            break;
    }
    return QString::number(gid);
}

QString describeAttribute(const QByteArray &name) {
    if (name == kAccessList)
        return QStringLiteral("its access control list");
    if (isAccessList(name))
        return QStringLiteral("its default access control list");
    return QString::fromLocal8Bit(name);
}

void measure(const QString &path, qint64 *bytes, int *items) {
    struct stat st {};
    const QByteArray enc = QFile::encodeName(path);
    if (lstat(enc.constData(), &st) != 0)
        return;
    ++*items;
    if (S_ISDIR(st.st_mode)) {
        QString err;
        for (const QString &child : childNames(enc, &err))
            measure(joinPath(path, child), bytes, items);
    } else if (S_ISREG(st.st_mode)) {
        *bytes += st.st_size;
    }
}

// "name (n).ext", keeping double extensions like .tar.gz together.
QString numberedName(const QString &name, int n) {
    QString stem = name;
    QString ext;
    static const QStringList doubleExts = {QStringLiteral(".tar.gz"), QStringLiteral(".tar.xz"),
                                           QStringLiteral(".tar.bz2"), QStringLiteral(".tar.zst")};
    for (const QString &d : doubleExts) {
        if (name.endsWith(d, Qt::CaseInsensitive) && name.size() > d.size()) {
            stem = name.left(name.size() - d.size());
            ext = name.right(d.size());
            break;
        }
    }
    if (ext.isEmpty()) {
        const int dot = int(name.lastIndexOf(u'.'));
        if (dot > 0) {
            stem = name.left(dot);
            ext = name.mid(dot);
        }
    }
    // One arg() call, so a "%1" in the name stays as it is.
    return QStringLiteral("%1 (%2)%3").arg(stem, QString::number(n), ext);
}

} // namespace

QString uniqueDestination(const QString &dir, const QString &name) {
    QString candidate = joinPath(dir, name);
    struct stat st {};
    if (lstat(QFile::encodeName(candidate).constData(), &st) != 0)
        return candidate;
    for (int i = 2; i < 10000; ++i) {
        candidate = joinPath(dir, numberedName(name, i));
        if (lstat(QFile::encodeName(candidate).constData(), &st) != 0)
            return candidate;
    }
    return {};
}

int renameNoReplace(const QString &from, const QString &to) {
    const QByteArray f = QFile::encodeName(from), t = QFile::encodeName(to);
    if (renameat2(AT_FDCWD, f.constData(), AT_FDCWD, t.constData(), RENAME_NOREPLACE) == 0)
        return 0;
    if (errno != EINVAL && errno != ENOSYS && errno != EOPNOTSUPP)
        return errno;
    return renameByReservation(from, to);
}

int renameByReservation(const QString &from, const QString &to) {
    const QByteArray f = QFile::encodeName(from), t = QFile::encodeName(to);
    // Filesystems without RENAME_NOREPLACE: atomically reserve the destination,
    // then rename over our own reservation. rename() only replaces an empty
    // directory, so a folder someone fills in the meantime makes it fail.
    struct stat st {};
    if (lstat(f.constData(), &st) != 0)
        return errno;
    if (S_ISDIR(st.st_mode)) {
        if (mkdir(t.constData(), 0700) != 0)
            return errno;
    } else {
        if (link(f.constData(), t.constData()) == 0)
            return unlink(f.constData()) == 0 ? 0 : errno;
        if (errno == EEXIST)
            return EEXIST;
        const int fd = open(t.constData(), O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
        if (fd < 0)
            return errno;
        close(fd);
    }
    if (::rename(f.constData(), t.constData()) == 0)
        return 0;
    const int err = errno;
    if (S_ISDIR(st.st_mode))
        rmdir(t.constData());
    else
        unlink(t.constData());
    return err;
}

QString moveToUnique(const QString &from, const QString &dir, const QString &name, int *errorNumber) {
    for (int attempt = 0; attempt < 64; ++attempt) {
        const QString dest = uniqueDestination(dir, name);
        if (dest.isEmpty())
            break;
        const int err = renameNoReplace(from, dest);
        if (err == 0)
            return dest;
        if (err != EEXIST) {
            *errorNumber = err;
            return {};
        }
    }
    *errorNumber = EEXIST;
    return {};
}

bool isSameOrInside(const QString &dir, const QString &folder) {
    if (dir == folder || dir.startsWith(folder + u'/'))
        return true;
    struct stat st {};
    // Moving or copying a symlink never recurses into its target.
    if (lstat(QFile::encodeName(folder).constData(), &st) != 0 || !S_ISDIR(st.st_mode))
        return false;
    const QString realDir = QFileInfo(dir).canonicalFilePath();
    const QString realFolder = QFileInfo(folder).canonicalFilePath();
    return !realDir.isEmpty() && !realFolder.isEmpty() &&
           (realDir == realFolder || realDir.startsWith(realFolder + u'/'));
}

FileStamp fileStamp(const QString &path) {
    struct statx sx {};
    if (statx(AT_FDCWD, QFile::encodeName(path).constData(), AT_SYMLINK_NOFOLLOW, STATX_INO | STATX_BTIME | STATX_CTIME, &sx) != 0)
        return {};
    // Filesystems without birth times fall back to the change time.
    const statx_timestamp t = (sx.stx_mask & STATX_BTIME) ? sx.stx_btime : sx.stx_ctime;
    return {makedev(sx.stx_dev_major, sx.stx_dev_minor), sx.stx_ino, qint64(t.tv_sec) * 1000000000 + t.tv_nsec};
}

// The freedesktop trash: https://specifications.freedesktop.org/trash-spec/1.0/

QString homeTrash() {
    return QStandardPaths::writableLocation(QStandardPaths::GenericDataLocation) + QStringLiteral("/Trash");
}

namespace {

// Bind mounts share a device, and Btrfs subvolumes a mount.
struct MountId {
    quint64 dev = 0;
    quint64 mount = 0;
    bool known = false;
    bool operator==(const MountId &) const = default;
};

// Follows symlinks.
MountId mountOf(const QString &path) {
    unsigned int mask = 0;
#ifdef STATX_MNT_ID
    mask |= STATX_MNT_ID;
#endif
    struct statx sx {};
    if (statx(AT_FDCWD, QFile::encodeName(path).constData(), 0, mask, &sx) != 0)
        return {};
    MountId id{makedev(sx.stx_dev_major, sx.stx_dev_minor), 0, true};
#ifdef STATX_MNT_ID
    if (sx.stx_mask & STATX_MNT_ID)
        id.mount = sx.stx_mnt_id;
#endif
    return id;
}

// Of the closest folder above `path` that exists, since the home trash may not exist yet.
MountId closestMountOf(QString path) {
    for (;;) {
        const MountId id = mountOf(path);
        if (id.known || path == QLatin1String("/"))
            return id;
        path = parentOf(path);
    }
}

// A home trash on the folder's mount takes it; otherwise the trash at the top of the folder's mount.
bool homeTrashTakes(const QString &home, const MountId &folder) { return folder.known && closestMountOf(home) == folder; }

QString userId() { return QString::number(getuid()); }

// The trash an administrator may have made at the top of a mount, and the user's own one there.
QString sharedTrashAt(const QString &top) { return joinPath(joinPath(top, QStringLiteral(".Trash")), userId()); }
QString ownTrashAt(const QString &top) { return joinPath(top, QStringLiteral(".Trash-") + userId()); }

// Only a real folder with the sticky bit, as the specification says.
bool sharedTrashUsable(const QString &top) {
    struct stat st {};
    return lstat(QFile::encodeName(joinPath(top, QStringLiteral(".Trash"))).constData(), &st) == 0 &&
           S_ISDIR(st.st_mode) && (st.st_mode & S_ISVTX);
}

// Absolute, but "link/.." stays for the kernel to resolve: QFileInfo and
// cleanPath would take it for the folder that holds the link.
QString absoluteEntry(const QString &source) {
    const QString absolute = source.startsWith(u'/') ? source : joinPath(QDir::currentPath(), source);
    return absolute.split(u'/').contains(QLatin1String("..")) ? absolute : QDir::cleanPath(absolute);
}

// The trash folders that trashing `source` may use, found without changing anything.
QStringList trashesFor(const QString &source) {
    const QString parent = parentOf(absoluteEntry(source)), home = homeTrash();
    if (homeTrashTakes(home, mountOf(parent)))
        return {home};
    const QString topDir = mountTop(parent);
    if (topDir.isEmpty())
        return {};
    return {sharedTrashAt(topDir), ownTrashAt(topDir)};
}

// Like `mkdir -p`, with folders only the user may enter, as the basedir specification asks. 0 or an errno.
int makeFolders(const QString &path) {
    struct stat st {};
    if (stat(QFile::encodeName(path).constData(), &st) == 0)
        return S_ISDIR(st.st_mode) ? 0 : ENOTDIR;
    if (errno != ENOENT)
        return errno;
    if (path != QLatin1String("/"))
        if (const int err = makeFolders(parentOf(path)))
            return err;
    return mkdir(QFile::encodeName(path).constData(), 0700) == 0 || errno == EEXIST ? 0 : errno;
}

enum class TrashOwner {
    Home, // in the user's own folder, where symlinks are theirs
    Mount, // at the top of a mount, where others can write too, so a symlink could lead anywhere
};

// A folder of a trash, made if missing. 0 or an errno.
int trashFolder(const QString &path, TrashOwner owner, bool mustBeMine) {
    const QByteArray p = QFile::encodeName(path);
    struct stat st {};
    const auto look = [&] { return owner == TrashOwner::Home ? stat(p.constData(), &st) : lstat(p.constData(), &st); };
    if (look() != 0) {
        if (errno != ENOENT)
            return errno;
        if (mkdir(p.constData(), 0700) != 0 && errno != EEXIST)
            return errno;
        if (look() != 0)
            return errno;
    }
    if (!S_ISDIR(st.st_mode))
        return ENOTDIR;
    return mustBeMine && st.st_uid != getuid() ? EPERM : 0;
}

int openTrash(const QString &trash, TrashOwner owner) {
    if (const int err = trashFolder(trash, owner, true))
        return err;
    for (const char *inside : {"files", "info"})
        if (const int err = trashFolder(joinPath(trash, QLatin1String(inside)), owner, owner == TrashOwner::Mount))
            return err;
    return 0;
}

int writeAll(int fd, const QByteArray &data) {
    qsizetype done = 0;
    while (done < data.size()) {
        const ssize_t n = write(fd, data.constData() + done, size_t(data.size() - done));
        if (n < 0 && errno == EINTR)
            continue;
        if (n < 0)
            return errno;
        if (n == 0)
            return EIO;
        done += n;
    }
    return 0;
}

// Moves `source` into `trash` under its own name or the first free numbered
// one, with an info file that says it came from `recorded`. The info file
// claims the name first, with O_EXCL, so others trashing at the same time pick
// another one. An entry without its info or an info without its entry, as a
// crash leaves them, keeps its name too. 0 or an errno.
int moveIntoTrash(const QString &trash, const QString &source, const QString &recorded, QString *inTrash) {
    const QByteArray text = "[Trash Info]\nPath=" + QFile::encodeName(recorded).toPercentEncoding("/") + "\nDeletionDate=" +
                            QDateTime::currentDateTime().toString(QStringLiteral("yyyy-MM-ddTHH:mm:ss")).toLatin1() + '\n';
    const QString name = baseName(source), files = joinPath(trash, QStringLiteral("files")), infos = joinPath(trash, QStringLiteral("info"));
    for (int n = 1; n < 10000; ++n) {
        const QString candidate = n == 1 ? name : numberedName(name, n);
        const QString entry = joinPath(files, candidate);
        const QByteArray info = QFile::encodeName(joinPath(infos, candidate + QStringLiteral(".trashinfo")));
        struct stat st {};
        if (lstat(QFile::encodeName(entry).constData(), &st) == 0 || lstat(info.constData(), &st) == 0)
            continue;
        const int fd = open(info.constData(), O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
        if (fd < 0 && errno == EEXIST)
            continue;
        if (fd < 0)
            return errno;
        struct stat made {};
        const bool known = fstat(fd, &made) == 0;
        int err = writeAll(fd, text);
        if (close(fd) != 0 && err == 0)
            err = errno;
        if (err == 0)
            err = renameNoReplace(source, entry);
        if (err == 0) {
            *inTrash = entry;
            return 0;
        }
        // Only the info file made here.
        if (known && lstat(info.constData(), &st) == 0 && st.st_dev == made.st_dev && st.st_ino == made.st_ino)
            unlink(info.constData());
        if (err != EEXIST)
            return err;
    }
    return EEXIST;
}

QString errorText(int err) { return QString::fromLocal8Bit(strerror(err)); }

} // namespace

QString mountTop(const QString &folder) {
    QString top = QFileInfo(folder).canonicalFilePath();
    const MountId mount = mountOf(top);
    if (top.isEmpty() || !mount.known)
        return {};
    while (top != QLatin1String("/")) {
        const MountId above = mountOf(parentOf(top));
        if (!above.known || above != mount)
            break;
        top = parentOf(top);
    }
    return top;
}

QString trashEntry(const QString &source, QString *error, const QString &home, const std::function<QString(const QString &)> &top) {
    const auto fail = [error](const QString &why) {
        *error = why;
        return QString();
    };
    // Cleaning "folder/." would make it name the folder.
    const QString named = baseName(source);
    if (named.isEmpty() || named == QLatin1String(".") || named == QLatin1String(".."))
        return fail(errorText(EINVAL));
    const QString path = absoluteEntry(source);
    // "link/.." is the folder above the link's target, so such paths are recorded resolved.
    const bool climbs = path.split(u'/').contains(QLatin1String(".."));
    const QString name = baseName(path), parent = parentOf(path);
    struct stat st {};
    if (lstat(QFile::encodeName(path).constData(), &st) != 0)
        return fail(errnoString());
    const QString realParent = QFileInfo(parent).canonicalFilePath();
    const QString real = realParent.isEmpty() ? QString() : joinPath(realParent, name);
    QString inTrash;

    if (homeTrashTakes(home, mountOf(parent))) {
        if (climbs && real.isEmpty())
            return fail(errorText(ENOENT));
        int err = makeFolders(parentOf(home));
        if (err == 0)
            err = openTrash(home, TrashOwner::Home);
        if (err != 0)
            return fail(QStringLiteral("could not move to trash: %1: %2").arg(home, errorText(err)));
        err = moveIntoTrash(home, path, climbs ? real : path, &inTrash);
        if (err == 0)
            return inTrash;
        // A mount of the same file system, which the trash can't take it from.
        if (err != EXDEV)
            return fail(QStringLiteral("could not move to trash: %1").arg(errorText(err)));
    }

    // Never copied into the home trash: that could take long and fill the disk, and a
    // trashed file is expected to stay on its disk.
    const QString topDir = top(parent);
    if (topDir.isEmpty() || real.isEmpty())
        return fail(QStringLiteral("can't trash it on this disk: its mount wasn't found"));
    const QString inside = topDir == QLatin1String("/") ? topDir : topDir + u'/';
    if (!real.startsWith(inside))
        return fail(QStringLiteral("can't trash it on this disk: it isn't below %1").arg(topDir));
    // The path from the top of the mount, which holds wherever the disk is mounted.
    const QString recorded = topDir == QLatin1String("/") ? real : real.mid(inside.size());
    if (sharedTrashUsable(topDir)) {
        const QString shared = sharedTrashAt(topDir);
        if (openTrash(shared, TrashOwner::Mount) == 0 && moveIntoTrash(shared, path, recorded, &inTrash) == 0)
            return inTrash;
    }
    const QString own = ownTrashAt(topDir);
    if (const int err = openTrash(own, TrashOwner::Mount))
        return fail(QStringLiteral("can't trash it on this disk: %1: %2").arg(own, errorText(err)));
    const int err = moveIntoTrash(own, path, recorded, &inTrash);
    if (err == 0)
        return inTrash;
    if (err == EXDEV)
        return fail(QStringLiteral("can't trash it on this disk: %1 is on another one").arg(own));
    return fail(QStringLiteral("could not move to trash: %1").arg(errorText(err)));
}

Task::Task(Kind kind, QStringList sources, QString targetDir, QObject *parent)
    : QObject(parent), m_kind(kind), m_sources(std::move(sources)), m_targetDir(std::move(targetDir)) {
    m_progress.totalItems = int(m_sources.size());
}

QString Task::verb() const {
    switch (m_kind) {
    case Copy: return QStringLiteral("Copying");
    case Move: return QStringLiteral("Moving");
    case Link: return QStringLiteral("Linking");
    case Trash: return QStringLiteral("Trashing");
    case Delete: return QStringLiteral("Deleting");
    case Restore: return QStringLiteral("Restoring");
    }
    return {};
}

QString Task::title() const {
    const QString what = m_sources.size() == 1 ? baseName(m_sources.first())
                                               : QStringLiteral("%1 items").arg(m_sources.size());
    if (m_kind == Trash || m_kind == Delete || m_kind == Restore)
        return QStringLiteral("%1 %2").arg(verb(), what);
    return QStringLiteral("%1 %2 to %3").arg(verb(), what, baseName(m_targetDir));
}

Task::Progress Task::progress() const {
    QMutexLocker lock(&m_mutex);
    return m_progress;
}

double Task::fraction() const {
    const Progress p = progress();
    if (p.state != Running)
        return 1.0;
    if (p.totalBytes > 0)
        return std::clamp(double(p.doneBytes) / double(p.totalBytes), 0.0, 1.0);
    return p.totalItems > 0 ? double(p.doneItems) / p.totalItems : 0.0;
}

void Task::update(const std::function<void(Progress &)> &fn) {
    QMutexLocker lock(&m_mutex);
    fn(m_progress);
}

void Task::stampSources() {
    for (const QString &source : std::as_const(m_sources))
        m_stamps << fileStamp(source);
}

void Task::noteWaiting() {
    update([](Progress &p) { p.current = QStringLiteral("waiting for another task to finish"); });
}

namespace {

using Identity = QPair<quint64, quint64>; // device and inode

// Where a folder path leads, followed one entry at a time as the kernel does.
struct Walk {
    QString real; // with symlinks resolved, as far as the folder exists
    QList<QPair<QString, Identity>> passed; // every entry on the way, symlinks included
};

Walk walkFolder(const QString &folder) {
    QStringList left = folder.split(u'/', Qt::SkipEmptyParts);
    Walk walk;
    QString here = QStringLiteral("/");
    int links = 0;
    while (!left.isEmpty()) {
        const QString part = left.takeFirst();
        if (part == QLatin1String("."))
            continue;
        if (part == QLatin1String("..")) {
            here = parentOf(here);
            continue;
        }
        const QString entry = joinPath(here, part);
        const QByteArray encoded = QFile::encodeName(entry);
        struct stat st {};
        const bool exists = lstat(encoded.constData(), &st) == 0;
        if (exists)
            walk.passed.append({entry, {quint64(st.st_dev), quint64(st.st_ino)}});
        if (exists && S_ISLNK(st.st_mode) && ++links <= 40) {
            char target[PATH_MAX];
            const ssize_t n = readlink(encoded.constData(), target, sizeof target);
            if (n > 0 && n < ssize_t(sizeof target)) {
                const QString to = QFile::decodeName(QByteArray(target, n));
                if (to.startsWith(u'/'))
                    here = QStringLiteral("/");
                left = to.split(u'/', Qt::SkipEmptyParts) + left;
                continue;
            }
        }
        if (!exists || !S_ISDIR(st.st_mode)) {
            walk.real = (QStringList{entry} + left).join(u'/');
            return walk;
        }
        here = entry;
    }
    walk.real = here;
    return walk;
}

// The entries a task works on: what it takes, and the names it is going to use.
class Claims {
public:
    // Without `lookUp`, only what the paths alone say, which never blocks.
    static Claims of(const Task &task, bool lookUp = true) {
        Claims claims;
        claims.m_lookUp = lookUp;
        const QStringList sources = task.sources();
        // A link only names its source.
        if (task.kind() != Task::Link)
            for (const QString &source : sources)
                claims.add(source);
        switch (task.kind()) {
        case Task::Copy:
        case Task::Move:
        case Task::Link:
            for (const QString &source : sources)
                claims.add(joinPath(task.targetDir(), baseName(source)));
            break;
        case Task::Trash:
            for (const QString &source : sources)
                for (const QString &trash : lookUp ? trashesFor(source) : QStringList{homeTrash()}) {
                    claims.add(joinPath(trash + QStringLiteral("/files"), baseName(source)));
                    claims.add(joinPath(trash + QStringLiteral("/info"), baseName(source) + QStringLiteral(".trashinfo")));
                }
            break;
        case Task::Restore:
            for (const QString &destination : task.destinations())
                claims.add(destination);
            break;
        case Task::Delete:
            break;
        }
        return claims;
    }

    // For a rename or a new entry: these paths, while their folders stay free
    // for work on the neighbors.
    static Claims of(const QStringList &paths) {
        Claims claims;
        for (const QString &path : paths)
            claims.add(path);
        return claims;
    }

    bool overlap(const Claims &other) const { return reaches(other) || other.reaches(*this); }

private:
    bool reaches(const Claims &other) const {
        return std::any_of(m_entries.begin(), m_entries.end(), [&](const QString &key) {
            return other.m_entries.contains(key) || other.m_above.contains(key);
        });
    }

    void add(const QString &path) {
        const QString clean = QDir::cleanPath(QFileInfo(path).absoluteFilePath());
        const QString folder = parentOf(clean);
        const Walk walk = m_lookUp ? walkTo(folder) : Walk{folder, {}};
        for (const QString &dir : walk.real == folder ? QStringList{folder} : QStringList{folder, walk.real}) {
            insert(&m_entries, joinPath(dir, baseName(clean)));
            for (QString above = dir; !m_above.contains(above); above = parentOf(above))
                insert(&m_above, above);
        }
        // Renaming a link or folder on the way would send the rest of the task elsewhere.
        for (const auto &[entry, file] : walk.passed)
            m_above << entry << fileKey(file);
        // An unfinished copy belongs to the task that is making it, which claims the final name.
        static const QRegularExpression partial(QStringLiteral("/\\.([^/]+)\\.scout-partial-[0-9a-f]{8}(?=/|$)"));
        QString finished = clean;
        if (finished.replace(partial, QStringLiteral("/\\1")) != clean)
            add(finished);
    }

    // The path, and the file it is: paths alone miss bind mounts and folders
    // that ignore case, files alone what doesn't exist yet.
    void insert(QSet<QString> *keys, const QString &path) const {
        keys->insert(path);
        struct stat st {};
        if (m_lookUp && lstat(QFile::encodeName(path).constData(), &st) == 0)
            keys->insert(fileKey({quint64(st.st_dev), quint64(st.st_ino)}));
    }

    static QString fileKey(const Identity &file) { return QStringLiteral("%1:%2").arg(file.first).arg(file.second); }

    // Looked up once for all the entries in `folder`.
    Walk walkTo(const QString &folder) {
        auto known = m_walks.constFind(folder);
        if (known == m_walks.constEnd())
            known = m_walks.insert(folder, walkFolder(folder));
        return *known;
    }

    bool m_lookUp = true;
    QSet<QString> m_entries;
    QSet<QString> m_above; // the folders the entries are in, up to the root, and every entry on the way there
    QHash<QString, Walk> m_walks;
};

// Tasks start in the order they were given, except that unrelated ones may
// pass a task that waits for another one's files.
class TaskQueue {
public:
    static TaskQueue &instance() {
        // Never destroyed: a worker stuck in a syscall may outlive main().
        static auto *queue = new TaskQueue;
        return *queue;
    }

    // Compares `paths` with what each task has claimed. Until a task's worker
    // has looked up its paths, since it was queued or another task ended, they
    // could lead anywhere through a symlink, so the task counts as busy with
    // everything; it gets a moment for the lookup first. Looking them up here
    // could hang the window on a dead network mount.
    TaskManager::Busy busyWith(const QStringList &paths) {
        constexpr qint64 kLookupMs = 200;
        const QDeadlineTimer deadline(kLookupMs);
        QMutexLocker lock(&m_mutex);
        Claims claims;
        std::optional<quint64> claimed; // m_ended when `claims` were looked up
        for (;;) {
            // A task that ended may have changed what `paths` lead to.
            if (claimed != m_ended) {
                if (deadline.hasExpired())
                    return {TaskManager::Busy::Starting};
                claimed = m_ended;
                lock.unlock();
                claims = Claims::of(paths);
                lock.relock();
                continue;
            }
            bool starting = false;
            qint64 left = 0;
            for (const Turn *turn : std::as_const(m_turns)) {
                // Cancelled before it ran, it never will.
                if (!turn->m_running && turn->m_task.isCancelled())
                    continue;
                if (turn->m_claims.overlap(claims))
                    return {TaskManager::Busy::InUse};
                if (!turn->m_running && !(turn->m_lookedUp && turn->m_lookedUpAt == m_ended)) {
                    starting = true;
                    const qint64 due = m_lastEnd.isValid() ? std::min(turn->m_queued.elapsed(), m_lastEnd.elapsed())
                                                           : turn->m_queued.elapsed();
                    left = std::max(left, kLookupMs - due);
                }
            }
            if (!starting)
                return {};
            left = std::min(left, deadline.remainingTime());
            if (left <= 0)
                return {TaskManager::Busy::Starting};
            m_changed.wait(&m_mutex, QDeadlineTimer(left));
        }
    }

    // A place in the queue, and then permission to run until it is destroyed.
    class Turn {
    public:
        explicit Turn(const Task &task) : m_task(task), m_claims(Claims::of(task, false)) {
            m_queued.start();
            QMutexLocker lock(&m_queue.m_mutex);
            m_endedBefore = m_queue.m_ended;
            m_queue.m_turns.append(this);
        }

        ~Turn() {
            QMutexLocker lock(&m_queue.m_mutex);
            m_queue.m_turns.removeOne(this);
            if (m_running) {
                ++m_queue.m_ended;
                m_queue.m_lastEnd.start();
            }
            m_queue.m_changed.wakeAll();
        }

        Q_DISABLE_COPY_MOVE(Turn)

        // Blocks until nothing that overlaps `task` runs or is due before it, or
        // `task` is cancelled. True if other tasks have run since it was queued.
        bool wait(Task *task) {
            QMutexLocker lock(&m_queue.m_mutex);
            bool released = false;
            while (!task->isCancelled()) {
                const quint64 ended = m_queue.m_ended;
                m_lookedUp = false;
                m_lookup.start();
                lock.unlock();
                Claims claims = Claims::of(*task);
                lock.relock();
                m_claims = std::move(claims);
                m_lookedUp = true;
                m_lookedUpAt = ended;
                m_queue.m_changed.wakeAll();
                while (!task->isCancelled() && ended == m_queue.m_ended && !m_queue.mayStart(this)) {
                    if (!released) {
                        // Lets an unrelated task use the thread meanwhile.
                        released = true;
                        task->noteWaiting();
                        taskPool()->releaseThread();
                    }
                    m_queue.m_changed.wait(&m_queue.m_mutex, 100);
                }
                // Another task may have changed what the paths lead to.
                if (ended == m_queue.m_ended && !task->isCancelled()) {
                    m_running = true;
                    break;
                }
            }
            if (released)
                taskPool()->reserveThread();
            return m_queue.m_ended != m_endedBefore;
        }

    private:
        friend class TaskQueue;
        TaskQueue &m_queue = TaskQueue::instance();
        const Task &m_task; // outlives the turn, which ends before the task's finished() is sent
        Claims m_claims;
        QElapsedTimer m_queued;
        bool m_lookedUp = false;
        quint64 m_lookedUpAt = 0; // m_ended when it looked them up
        QElapsedTimer m_lookup;
        quint64 m_endedBefore = 0;
        bool m_running = false;
    };

private:
    bool mayStart(const Turn *turn) const {
        // A task stuck looking up its paths, say on a dead network mount, holds
        // up later ones only this long, unless the paths alone overlap.
        constexpr int kPatienceMs = 5000;
        if (std::count_if(m_turns.begin(), m_turns.end(), [](const Turn *t) { return t->m_running; }) >= kTasksAtOnce)
            return false;
        bool ahead = true;
        for (const Turn *other : m_turns) {
            if (other == turn) {
                ahead = false;
            } else if (other->m_running || ahead) {
                if (turn->m_claims.overlap(other->m_claims))
                    return false;
                if (other->m_running)
                    continue;
                // A waiting task looks up its paths again after each task that ends.
                if (other->m_lookedUp ? other->m_lookedUpAt != m_ended
                                      : (!other->m_lookup.isValid() || !other->m_lookup.hasExpired(kPatienceMs)))
                    return false;
            }
        }
        return true;
    }

    QMutex m_mutex;
    QWaitCondition m_changed;
    QList<const Turn *> m_turns;
    quint64 m_ended = 0;
    QElapsedTimer m_lastEnd;
};

} // namespace

bool tasksOverlap(const Task &a, const Task &b) { return Claims::of(a).overlap(Claims::of(b)); }

namespace {

class Worker {
    // What a source entry looked like when it was copied. Keyed by path, so
    // hard links are judged name by name, and carrying the birth time, since
    // a deleted and recreated entry can get the same inode number at once.
    // With the mode, owner and group the source had, and the attributes the copy got.
    struct Snapshot {
        quint64 dev;
        quint64 ino;
        qint64 born;
        qint64 mtimeNs;
        qint64 size;
        mode_t mode;
        uid_t uid;
        gid_t gid;
        Attributes attributes;
    };
    using Copied = QHash<QString, Snapshot>;

public:
    Worker(const std::function<void(const std::function<void(Task::Progress &)> &)> &update,
           const std::function<bool()> &cancelled)
        : m_update(update), m_cancelled(cancelled) {}

    ~Worker() {
        for (const int fd : std::as_const(m_disks))
            close(fd);
    }

    Q_DISABLE_COPY_MOVE(Worker)

    void error(const QString &path, const QString &message) {
        m_update([&](Task::Progress &p) { p.errors << QStringLiteral("%1: %2").arg(path, message); });
    }

    void attributesError(const QString &path, int err) {
        error(path, QStringLiteral("its extended attributes could not be copied: %1").arg(QString::fromLocal8Bit(strerror(err))));
    }

    // Gives a finished copy of what `st` describes its group, attributes and then
    // its mode. What the copy can't take is noted in m_lost, never silently left out.
    void finishCopy(int fd, const QString &src, const Attributes &attributes, const struct stat &st, bool capabilities = false) {
        // The group bits were meant for the original's group, which the user may
        // give the copy if they are in it, as cp -p does.
        struct stat made {};
        bool known = fstat(fd, &made) == 0;
        int groupWhy = 0;
        if (known && made.st_gid != st.st_gid) {
            groupWhy = fchown(fd, uid_t(-1), st.st_gid) == 0 ? 0 : errno;
            known = fstat(fd, &made) == 0;
        }
        const bool groupKept = known && made.st_gid == st.st_gid;
        mode_t mode = st.st_mode & 07777;
        QStringList lost;
        int why = 0;
        bool listLost = false;
        bool listed = false; // the mode's group bits go with the access list as set
        bool listNarrowed = false;
        for (const Attribute &a : attributes) {
            // In another group, its members get no more than everybody else, also
            // through a list, nor through a folder's default list in what is made
            // there later. Named users and groups keep their rights.
            QByteArray value = a.value;
            mode_t groupBits = 0;
            bool narrowed = false;
            const bool understood = !groupKept && isAccessList(a.name) && narrowGroupEntry(&value, &groupBits, &narrowed);
            if (fsetxattr(fd, a.name.constData(), value.constData(), size_t(value.size()), 0) == 0) {
                listNarrowed = listNarrowed || narrowed;
                if (understood && a.name == kAccessList) {
                    listed = true;
                    mode = (mode & ~mode_t(S_IRWXG)) | groupBits;
                }
                continue;
            }
            why = why ? why : errno;
            lost << describeAttribute(a.name);
            listLost = listLost || a.name == kAccessList;
        }
        // Only root can give file capabilities, so a copy has none.
        if (m_moving && capabilities) {
            lost << QStringLiteral("its file capabilities");
            why = why ? why : EPERM;
        }
        // Without its list, the group bits would let in everyone the list kept out.
        if (listLost)
            mode &= ~mode_t(S_IRWXG | S_IRWXO);
        // Otherwise through the mode, also without a list in a form this knows.
        const mode_t narrowed = (mode & ~mode_t(S_IRWXG)) | (mode & ((mode & S_IRWXO) << 3));
        const bool modeNarrowed = !groupKept && !listed && narrowed != mode;
        if (modeNarrowed)
            mode = narrowed;
        const gid_t newGroup = made.st_gid;
        // A copy belongs to whoever made it, and must not lend that user's
        // rights to others. A move keeps them where the owner or group stays.
        // A folder's setgid bit hands its group on to what is made in it, so
        // it stays only with that group.
        if (S_ISREG(st.st_mode) && !(m_moving && known && made.st_uid == st.st_uid))
            mode &= ~mode_t(S_ISUID);
        if (!groupKept || (S_ISREG(st.st_mode) && !m_moving))
            mode &= ~mode_t(S_ISGID);
        auto shown = [&] { return fstat(fd, &made) == 0 ? made.st_mode : mode_t(0); };
        // After the list, whose write rewrites the mode. The mode agrees with the
        // list as set, so this changes the list only where the mode was narrowed
        // without a list this understands.
        mode_t asked = mode;
        int set = setMode(fd, asked);
        // vfat and exFAT refuse setuid, setgid and sticky bits but may take the
        // rest, and a disk may drop a sticky bit quietly. Without its sticky bit,
        // a folder others may write to would let them remove what anyone put
        // there, so they may not write to it then.
        if ((mode & 07000) && (set == EPERM || set == EOPNOTSUPP || (set == 0 && (mode & S_ISVTX) && !(shown() & S_ISVTX)))) {
            asked = mode & ((mode & S_ISVTX) ? 0755 : 0777);
            set = setMode(fd, asked);
        }
        // A disk that doesn't keep modes, such as vfat, gives every file the access
        // its mount options give, so the group bits mean nothing there, unlike a
        // list it keeps. The mode it shows may match the one asked for by chance,
        // so the disk is then asked for one that differs in a read or execute bit
        // and gives nobody more, and for the mode again.
        int probed = 0, restored = 0;
        if (modeNarrowed && set == 0) {
            probed = setMode(fd, (asked & 0555) ? asked & S_IWUSR : (asked & S_IWUSR) | S_IRUSR);
            restored = setMode(fd, asked);
        }
        // Some file systems have no modes to set; the copy is complete without one.
        int modeLost = 0;
        if (set != 0 && !modesUnsupported(set))
            modeLost = set;
        // One that took the probe and then not the mode again is failing.
        else if (set == 0 && restored != 0 && (probed == 0 || !modesUnsupported(restored)))
            modeLost = restored;
        if (modeLost != 0) {
            lost << QStringLiteral("its mode");
            why = why ? why : modeLost;
        }
        const bool doubtful = modeLost != 0 || (probed != 0 && !modesUnsupported(probed));
        const bool modesIgnored = modeNarrowed && !doubtful && (modesUnsupported(set) || modesUnsupported(probed));
        // What a move had, or a copy was to get.
        if (const mode_t missing = (m_moving ? st.st_mode : mode) & 07000 & ~shown()) {
            if (missing & S_ISUID)
                lost << QStringLiteral("its setuid bit");
            if (missing & S_ISGID)
                lost << QStringLiteral("its setgid bit");
            if (missing & S_ISVTX)
                lost << QStringLiteral("its sticky bit");
            why = why ? why : EPERM;
        }
        if (!lost.isEmpty())
            m_lost << QStringLiteral("%1: copied without %2%3 (%4)")
                          .arg(src, lost.join(QStringLiteral(", ")),
                               listLost ? QStringLiteral(", so only its owner has access") : QString(),
                               QString::fromLocal8Bit(strerror(why)));
        // Looked up only now: until the mode is set, a list can still let the new group in.
        if (listNarrowed || (modeNarrowed && !modesIgnored))
            m_lost << QStringLiteral("%1: copied without its group %2, so %3 gets only what others get (%4)")
                          .arg(src, groupName(st.st_gid),
                               known ? QStringLiteral("group ") + groupName(newGroup) : QStringLiteral("its new group"),
                               QString::fromLocal8Bit(strerror(groupWhy ? groupWhy : EPERM)));
    }

    // Copies `src` into `target` for a Copy task, reporting what the copy couldn't keep.
    QString copy(const QString &src, const QString &target) {
        const QString dest = copyIntoPlace(src, target);
        if (!dest.isEmpty() && !m_lost.isEmpty())
            m_update([&](Task::Progress &p) { p.errors << std::exchange(m_lost, {}); });
        return dest;
    }

    // `attributes` gets those the copy was given.
    bool copyFile(const QString &src, const QString &dst, const struct stat &st, Attributes &attributes) {
        const QByteArray s = QFile::encodeName(src), d = QFile::encodeName(dst);
        const int in = open(s.constData(), O_RDONLY | O_CLOEXEC);
        if (in < 0) {
            error(src, errnoString());
            return false;
        }
        bool capabilities = false;
        if (const int err = readAttributes(in, &attributes, &capabilities)) {
            attributesError(src, err);
            close(in);
            return false;
        }
        // Nobody else may read it before it is finished.
        const int out = open(d.constData(), O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, S_IRUSR | S_IWUSR);
        if (out < 0) {
            error(dst, errnoString());
            close(in);
            return false;
        }
        noteCreated(dst);
        bool ok = true;
        bool useCopyRange = true;
        constexpr size_t kChunk = 8 << 20;
        std::vector<char> buffer;
        while (true) {
            if (m_cancelled()) {
                ok = false;
                break;
            }
            ssize_t n = -1;
            if (useCopyRange) {
                n = copy_file_range(in, nullptr, out, nullptr, kChunk, 0);
                if (n < 0 && (errno == EXDEV || errno == ENOSYS || errno == EINVAL || errno == EOPNOTSUPP)) {
                    useCopyRange = false;
                    continue;
                }
            } else {
                if (buffer.empty())
                    buffer.resize(1 << 20);
                n = read(in, buffer.data(), buffer.size());
                if (n > 0) {
                    ssize_t written = 0;
                    while (written < n) {
                        const ssize_t w = write(out, buffer.data() + written, size_t(n - written));
                        if (w < 0) {
                            if (errno == EINTR)
                                continue;
                            n = -1;
                            break;
                        }
                        written += w;
                    }
                }
            }
            if (n < 0) {
                if (errno == EINTR)
                    continue;
                error(src, errnoString());
                ok = false;
                break;
            }
            if (n == 0)
                break;
            m_update([&](Task::Progress &p) { p.doneBytes += n; });
        }
        if (ok) {
            finishCopy(out, src, attributes, st, capabilities);
            const struct timespec times[2] = {st.st_atim, st.st_mtim};
            futimens(out, times);
        }
        close(in);
        if (close(out) != 0 && ok) {
            error(dst, errnoString());
            ok = false;
        }
        if (!ok)
            unlink(d.constData());
        return ok;
    }

    bool copyTree(const QString &src, const QString &dst) {
        if (m_cancelled())
            return false;
        m_update([&](Task::Progress &p) { p.current = src; });
        struct stat st {};
        const QByteArray s = QFile::encodeName(src), d = QFile::encodeName(dst);
        if (lstat(s.constData(), &st) != 0) {
            error(src, errnoString());
            return false;
        }
        if (S_ISLNK(st.st_mode)) {
            QByteArray target(4096, Qt::Uninitialized);
            const ssize_t n = readlink(s.constData(), target.data(), target.size());
            if (n < 0) {
                error(src, errnoString());
                return false;
            }
            target.truncate(int(n));
            if (symlink(target.constData(), d.constData()) != 0) {
                error(dst, errnoString());
                return false;
            }
            noteCreated(dst);
            noteCopied(src, st, {});
            return true;
        }
        if (S_ISDIR(st.st_mode)) {
            const int source = open(s.constData(), O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
            if (source < 0) {
                error(src, errnoString());
                return false;
            }
            Attributes attributes;
            const int unread = readAttributes(source, &attributes);
            close(source);
            if (unread != 0) {
                attributesError(src, unread);
                return false;
            }
            // Nobody else gets in before it is finished, and the owner may add entries.
            if (mkdir(d.constData(), S_IRWXU) != 0) {
                error(dst, errnoString());
                return false;
            }
            noteCreated(dst);
            QString err;
            const QStringList children = childNames(s, &err);
            if (!err.isEmpty()) {
                error(src, err);
                return false;
            }
            bool ok = true;
            for (const QString &child : children)
                ok = copyTree(joinPath(src, child), joinPath(dst, child)) && ok;
            // A restrictive mode on a half-copied folder would block cleanup.
            if (!ok)
                return false;
            const int made = open(d.constData(), O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
            if (made < 0) {
                error(dst, errnoString());
                return false;
            }
            finishCopy(made, src, attributes, st);
            const struct timespec times[2] = {st.st_atim, st.st_mtim};
            futimens(made, times);
            close(made);
            noteCopied(src, st, attributes);
            return true;
        }
        if (S_ISREG(st.st_mode)) {
            Attributes attributes;
            if (!copyFile(src, dst, st, attributes))
                return false;
            noteCopied(src, st, attributes);
            return true;
        }
        error(src, QStringLiteral("unsupported file type"));
        return false;
    }

    // Deletes through directory descriptors opened with O_NOFOLLOW, so a folder
    // swapped for a symlink mid-delete can't redirect us into another tree.
    bool removeTree(const QString &path, bool honorCancel = true) {
        return removeTree(path, honorCancel, nullptr);
    }

    // A move to another disk: copies now, and leaves the source to
    // finishMoves(), so that several copies can wait for the disk together.
    void moveAcross(const QString &src, const QString &target, const QString &exactName = {}, const QString &info = {}) {
        // Moving a folder and something in it: the second has to see what the first took.
        if (std::any_of(m_unfinished.cbegin(), m_unfinished.cend(), [&](const UnfinishedMove &m) {
                return isSameOrInside(src, m.src) || isSameOrInside(m.src, src);
            }))
            finishMoves();
        rememberDisk(target);
        m_moving = true;
        const QString dest = copyIntoPlace(src, target, exactName);
        m_moving = false;
        if (dest.isEmpty())
            return;
        if (m_unfinished.isEmpty())
            m_unfinishedSince.start();
        m_unfinished.append({src, dest, info, fileStamp(dest), std::exchange(m_copied, {}), std::exchange(m_lost, {})});
        // Cancelling still finishes these, so that must not be much work.
        if (m_unfinished.size() >= 64 || m_unfinishedSince.hasExpired(3000))
            finishMoves();
    }

    // Removes the sources of the copies made so far, once these are on the disk.
    // Of each source only what the copy took, unchanged since, is removed, so
    // anything added or edited meanwhile survives.
    void finishMoves() {
        if (m_unfinished.isEmpty())
            return;
        m_update([](Task::Progress &p) { p.current = QStringLiteral("writing to the disk…"); });
        const QString problem = syncDisks();
        for (const UnfinishedMove &move : std::as_const(m_unfinished)) {
            QString kept = problem;
            if (kept.isEmpty() && (!move.stamp.exists() || fileStamp(move.dest) != move.stamp))
                kept = QStringLiteral("the copy was moved or deleted meanwhile");
            // Removing the original would lose for good what the copy couldn't keep.
            if (kept.isEmpty() && !move.lost.isEmpty())
                kept = QStringLiteral("the copy lacks some of its metadata");
            if (kept.isEmpty() && changedSinceCopied(move.copied, move.src))
                kept = QStringLiteral("it changed during the move");
            if (!kept.isEmpty()) {
                error(move.src, QStringLiteral("copied, but the original was kept: %1").arg(kept));
                m_update([&](Task::Progress &p) {
                    p.errors << move.lost;
                    p.created << move.dest;
                });
                continue;
            }
            if (!removeTree(move.src, false, &move.copied))
                error(move.src, QStringLiteral("copied, but the original could not be fully removed"));
            else if (!move.info.isEmpty()) // A partly restored item stays listed in the trash.
                unlink(QFile::encodeName(move.info).constData());
            m_update([&](Task::Progress &p) {
                p.created << move.dest;
                p.moved.append({move.src, move.dest});
            });
        }
        m_unfinished.clear();
    }

    bool removeAt(int parentFd, const QByteArray &name, const QString &display, bool honorCancel, const Copied *onlyCopied) {
        struct stat st {};
        if (fstatat(parentFd, name.constData(), &st, AT_SYMLINK_NOFOLLOW) != 0) {
            error(display, errnoString());
            return false;
        }
        if (isMountPoint(parentFd, name, st)) {
            error(display, QStringLiteral("is a mount point"));
            return false;
        }
        if (onlyCopied && !wasCopied(*onlyCopied, display, parentFd, name, st)) {
            error(display, QStringLiteral("changed during the move, so it was left in place"));
            return false;
        }
        if (!S_ISDIR(st.st_mode)) {
            if (unlinkat(parentFd, name.constData(), 0) != 0) {
                error(display, errnoString());
                return false;
            }
            return true;
        }
        const int fd = openat(parentFd, name.constData(), O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
        if (fd < 0) {
            error(display, errnoString());
            return false;
        }
        struct stat opened {};
        if (fstat(fd, &opened) != 0 || opened.st_dev != st.st_dev || opened.st_ino != st.st_ino) {
            close(fd);
            error(display, QStringLiteral("changed while deleting"));
            return false;
        }
        DIR *dir = fdopendir(fd);
        if (!dir) {
            close(fd);
            error(display, errnoString());
            return false;
        }
        std::vector<QByteArray> children;
        errno = 0;
        while (const dirent *de = readdir(dir)) {
            if (strcmp(de->d_name, ".") != 0 && strcmp(de->d_name, "..") != 0)
                children.emplace_back(de->d_name);
            errno = 0;
        }
        bool ok = errno == 0;
        if (!ok)
            error(display, errnoString());
        for (const QByteArray &child : children) {
            if (honorCancel && m_cancelled()) {
                closedir(dir);
                return false;
            }
            ok = removeAt(dirfd(dir), child, display + u'/' + QFile::decodeName(child), honorCancel, onlyCopied) && ok;
        }
        closedir(dir);
        // Its own mode, owner or attributes may have changed while its entries went.
        struct stat now {};
        if (ok && onlyCopied && (fstatat(parentFd, name.constData(), &now, AT_SYMLINK_NOFOLLOW) != 0 ||
                                 !wasCopied(*onlyCopied, display, parentFd, name, now))) {
            error(display, QStringLiteral("changed during the move, so it was left in place"));
            return false;
        }
        if (ok && unlinkat(parentFd, name.constData(), AT_REMOVEDIR) != 0) {
            error(display, errnoString());
            return false;
        }
        return ok;
    }

    // Copies into a hidden sibling and renames it into place only on success,
    // so failed or cancelled copies leave nothing behind.
    // With `exactName`, the copy lands under exactly that name or fails.
    QString copyIntoPlace(const QString &src, const QString &target, const QString &exactName = {}) {
        const QString name = exactName.isEmpty() ? baseName(src) : exactName;
        m_copied.clear();
        m_lost.clear();
        const QString temp = uniqueDestination(
            target, QStringLiteral(".%1.scout-partial-%2").arg(name).arg(QRandomGenerator::global()->generate(), 8, 16, QLatin1Char('0')));
        if (temp.isEmpty()) {
            error(src, QStringLiteral("no free name in %1").arg(target));
            return {};
        }
        m_claimTarget = temp;
        m_claimed = false;
        const bool copied = copyTree(src, temp);
        m_claimTarget.clear();
        if (copied) {
            int err = 0;
            QString dest;
            if (exactName.isEmpty()) {
                dest = moveToUnique(temp, target, name, &err);
            } else {
                err = renameNoReplace(temp, joinPath(target, name));
                if (err == 0)
                    dest = joinPath(target, name);
            }
            if (!dest.isEmpty())
                return dest;
            error(src, err == EEXIST ? QStringLiteral("%1 already exists").arg(name)
                                     : QString::fromLocal8Bit(strerror(err)));
        }
        // Only remove the staging entry if this copy created it.
        if (m_claimed && !removeTree(temp, false))
            error(temp, QStringLiteral("partial copy left behind"));
        return {};
    }

    void noteCreated(const QString &path) {
        if (path == m_claimTarget)
            m_claimed = true;
    }

private:
    struct UnfinishedMove {
        QString src;
        QString dest;
        QString info; // the .trashinfo file of a trashed item
        FileStamp stamp;
        Copied copied;
        QStringList lost; // what the copy couldn't keep
    };

    // syncfs() reports only the write errors since its descriptor was opened,
    // so this has to come before the copy.
    void rememberDisk(const QString &dir) {
        const int fd = open(QFile::encodeName(dir).constData(), O_RDONLY | O_DIRECTORY | O_CLOEXEC);
        struct stat st {};
        const bool known = fd >= 0 && fstat(fd, &st) == 0;
        if (known && !m_disks.contains(quint64(st.st_dev))) {
            m_disks.insert(quint64(st.st_dev), fd);
            return;
        }
        m_syncEverything = m_syncEverything || !known;
        if (fd >= 0)
            close(fd);
    }

    // Empty on success.
    QString syncDisks() {
        if (m_syncEverything)
            ::sync();
        for (const int fd : std::as_const(m_disks))
            if (syncfs(fd) != 0)
                return QStringLiteral("the copy could not be written to the disk: %1").arg(errnoString());
        return {};
    }

    // Device numbers alone miss bind mounts, and take Btrfs subvolumes for mounts.
    static bool isMountPoint(int parentFd, const QByteArray &name, const struct stat &st) {
        struct statx sx {};
        if (statx(parentFd, name.constData(), AT_SYMLINK_NOFOLLOW, 0, &sx) == 0 &&
            (sx.stx_attributes_mask & STATX_ATTR_MOUNT_ROOT))
            return sx.stx_attributes & STATX_ATTR_MOUNT_ROOT;
        struct stat parent {};
        return fstat(parentFd, &parent) != 0 || parent.st_dev != st.st_dev;
    }

    bool removeTree(const QString &path, bool honorCancel, const Copied *onlyCopied) {
        const QByteArray parent = QFile::encodeName(parentOf(path));
        const int parentFd = open(parent.constData(), O_RDONLY | O_DIRECTORY | O_CLOEXEC);
        if (parentFd < 0) {
            error(path, errnoString());
            return false;
        }
        const bool ok = removeAt(parentFd, QFile::encodeName(baseName(path)), path, honorCancel, onlyCopied);
        close(parentFd);
        return ok;
    }

    static qint64 mtimeNs(const struct stat &st) { return qint64(st.st_mtim.tv_sec) * 1000000000 + st.st_mtim.tv_nsec; }

    // Birth time; 0 where the filesystem has none, -1 if unknown. Not the
    // change time instead: removing one name of a file, or what is in a
    // folder, changes it. The other checks in wasCopied() have to tell there.
    static qint64 bornNs(int dirFd, const char *path) {
        struct statx sx {};
        if (statx(dirFd, path, AT_SYMLINK_NOFOLLOW, STATX_BTIME, &sx) != 0)
            return -1;
        return (sx.stx_mask & STATX_BTIME) ? qint64(sx.stx_btime.tv_sec) * 1000000000 + sx.stx_btime.tv_nsec : 0;
    }

    void noteCopied(const QString &path, const struct stat &st, const Attributes &attributes) {
        m_copied.insert(QDir::cleanPath(path), {quint64(st.st_dev), quint64(st.st_ino),
                                                bornNs(AT_FDCWD, QFile::encodeName(path).constData()), mtimeNs(st),
                                                qint64(st.st_size), st.st_mode, st.st_uid, st.st_gid, attributes});
    }

    // Folders change mtime as entries come and go; their contents are checked
    // one by one instead. A change of mode, owner or attributes leaves an entry
    // that the copy doesn't match.
    static bool wasCopied(const Copied &copied, const QString &path, int parentFd, const QByteArray &name, const struct stat &st) {
        const auto it = copied.constFind(QDir::cleanPath(path));
        if (it == copied.constEnd() || it->dev != quint64(st.st_dev) || it->ino != quint64(st.st_ino) ||
            it->born < 0 || it->born != bornNs(parentFd, name.constData()))
            return false;
        if (it->mode != st.st_mode || it->uid != st.st_uid || it->gid != st.st_gid)
            return false;
        if (!S_ISDIR(st.st_mode) && (it->mtimeNs != mtimeNs(st) || it->size != qint64(st.st_size)))
            return false;
        // Symlinks have no attributes of their own to copy.
        return S_ISLNK(st.st_mode) || attributesOf(parentFd, name, st) == it->attributes;
    }

    // The attributes readAttributes() finds on the entry `st` describes; none if it can't be read.
    static std::optional<Attributes> attributesOf(int parentFd, const QByteArray &name, const struct stat &st) {
        const int fd = openat(parentFd, name.constData(), O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC);
        if (fd < 0)
            return std::nullopt;
        struct stat opened {};
        Attributes attributes;
        bool capabilities = false;
        const bool same = fstat(fd, &opened) == 0 && opened.st_dev == st.st_dev && opened.st_ino == st.st_ino;
        const int err = same ? readAttributes(fd, &attributes, &capabilities) : EAGAIN;
        close(fd);
        // A copy never has file capabilities, so it doesn't match an entry that has them.
        if (err != 0 || capabilities)
            return std::nullopt;
        return attributes;
    }

    // True if `path` itself is there but isn't what the copy took. What is in a
    // folder is checked as it is removed.
    static bool changedSinceCopied(const Copied &copied, const QString &path) {
        const int parentFd = open(QFile::encodeName(parentOf(path)).constData(), O_RDONLY | O_DIRECTORY | O_CLOEXEC);
        if (parentFd < 0)
            return false;
        const QByteArray name = QFile::encodeName(baseName(path));
        struct stat st {};
        const bool changed = fstatat(parentFd, name.constData(), &st, AT_SYMLINK_NOFOLLOW) == 0 &&
                             !wasCopied(copied, path, parentFd, name, st);
        close(parentFd);
        return changed;
    }

    Copied m_copied;
    QStringList m_lost; // what the copy being made couldn't keep, as errors
    bool m_moving = false; // the copy being made is for a move
    QList<UnfinishedMove> m_unfinished;
    QElapsedTimer m_unfinishedSince;
    QHash<quint64, int> m_disks; // a descriptor for each device that got copies
    bool m_syncEverything = false;
    std::function<void(const std::function<void(Task::Progress &)> &)> m_update;
    std::function<bool()> m_cancelled;
    QString m_claimTarget;
    bool m_claimed = false;
};

} // namespace

void Task::run(bool othersRan) {
    Worker worker([this](const std::function<void(Progress &)> &fn) { update(fn); },
                  [this] { return isCancelled(); });

    if (m_kind == Copy && !isCancelled()) {
        qint64 bytes = 0;
        int items = 0;
        for (const QString &src : m_sources)
            measure(src, &bytes, &items);
        update([&](Progress &p) { p.totalBytes = bytes; });
    }

    const QString target = m_targetDir.size() > 1 && m_targetDir.endsWith(u'/') ? m_targetDir.chopped(1)
                                                                                : m_targetDir;
    for (qsizetype index = 0; index < m_sources.size(); ++index) {
        const QString &src = m_sources[index];
        if (isCancelled())
            break;
        update([&](Progress &p) { p.current = src; });
        const QByteArray s = QFile::encodeName(src);

        const auto unexpected = [&] {
            if (m_expected.isEmpty() || fileStamp(src) == m_expected.value(index))
                return false;
            worker.error(src, QStringLiteral("changed since, so it was left alone"));
            return true;
        };
        if (unexpected()) {
            update([](Progress &p) { ++p.doneItems; });
            continue;
        }
        if (m_expected.isEmpty() && othersRan && m_kind != Link && fileStamp(src) != m_stamps.value(index)) {
            worker.error(src, QStringLiteral("changed while waiting for another task, so nothing was done with it"));
            update([](Progress &p) { ++p.doneItems; });
            continue;
        }

        switch (m_kind) {
        case Copy:
        case Move:
        case Link: {
            if (m_kind != Link && isSameOrInside(target, src)) {
                worker.error(src, QStringLiteral("cannot put a folder inside itself"));
                break;
            }
            if (m_kind == Move && parentOf(src) == target)
                break;
            if (!QFileInfo(target).isDir()) {
                worker.error(src, QStringLiteral("no such folder: %1").arg(target));
                break;
            }
            QString dest;
            if (m_kind == Copy) {
                dest = worker.copy(src, target);
            } else if (m_kind == Link) {
                for (int attempt = 0; attempt < 64 && dest.isEmpty(); ++attempt) {
                    const QString candidate = uniqueDestination(target, baseName(src));
                    if (candidate.isEmpty())
                        break;
                    if (symlink(s.constData(), QFile::encodeName(candidate).constData()) == 0)
                        dest = candidate;
                    else if (errno != EEXIST)
                        break;
                }
                if (dest.isEmpty())
                    worker.error(src, errnoString());
            } else {
                int err = 0;
                dest = moveToUnique(src, target, baseName(src), &err);
                if (dest.isEmpty() && err == EXDEV) {
                    qint64 bytes = 0;
                    int items = 0;
                    measure(src, &bytes, &items);
                    update([&](Progress &p) { p.totalBytes += bytes; });
                    worker.moveAcross(src, target);
                } else if (dest.isEmpty()) {
                    worker.error(src, QString::fromLocal8Bit(strerror(err)));
                }
            }
            if (!dest.isEmpty())
                update([&](Progress &p) {
                    p.created << dest;
                    if (m_kind == Move)
                        p.moved.append({src, dest});
                });
            break;
        }
        case Trash: {
            QString problem;
            const QString inTrash = trashEntry(src, &problem);
            if (inTrash.isEmpty())
                worker.error(src, problem);
            else
                update([&](Progress &p) { p.moved.append({src, inTrash}); });
            break;
        }
        case Restore: {
            const QString to = m_destinations.value(index);
            if (to.isEmpty()) {
                worker.error(src, QStringLiteral("no destination"));
                break;
            }
            const QString info = trashInfoPath(src);
            QDir().mkpath(parentOf(to));
            const int err = renameNoReplace(src, to);
            if (err == 0) {
                if (!info.isEmpty())
                    unlink(QFile::encodeName(info).constData());
                update([&](Progress &p) {
                    p.created << to;
                    p.moved.append({src, to});
                });
            } else if (err == EXDEV) {
                qint64 bytes = 0;
                int items = 0;
                measure(src, &bytes, &items);
                // Measuring a large folder takes a while.
                if (unexpected())
                    break;
                update([&](Progress &p) { p.totalBytes += bytes; });
                worker.moveAcross(src, parentOf(to), baseName(to), info);
            } else {
                worker.error(src, err == EEXIST ? QStringLiteral("%1 already exists").arg(to)
                                                : QString::fromLocal8Bit(strerror(err)));
            }
            break;
        }
        case Delete:
            worker.removeTree(src);
            break;
        }
        update([&](Progress &p) { ++p.doneItems; });
    }
    worker.finishMoves();

    update([&](Progress &p) {
        p.current.clear();
        if (isCancelled())
            p.state = Cancelled;
        else
            p.state = p.errors.isEmpty() ? Done : Failed;
    });
}

TaskManager::TaskManager(QObject *parent) : QObject(parent) {
    m_poll.setInterval(100);
    connect(&m_poll, &QTimer::timeout, this, [this] {
        emit tasksChanged();
        if (activeCount() == 0)
            m_poll.stop();
    });
}

TaskManager::~TaskManager() {
    for (Task *t : m_tasks)
        t->cancel();
    // Other windows' tasks go on. This also waits for a cancelled task that is
    // still queued, since its worker is going to use it.
    if (m_ended->tryAcquire(m_started, 5000))
        return;
    // A worker is stuck in a syscall. Leak its task rather than free memory it still uses.
    for (Task *t : m_tasks)
        if (!m_delivered.contains(t))
            t->setParent(nullptr);
}

Task *TaskManager::start(Task::Kind kind, const QStringList &sources, const QString &targetDir,
                         const QList<FileStamp> &expected) {
    auto *task = new Task(kind, sources, targetDir, this);
    task->setExpected(expected);
    return launch(task);
}

Task *TaskManager::startRestore(const QList<QPair<QString, QString>> &moves, const QList<FileStamp> &expected) {
    QStringList from, to;
    for (const auto &[a, b] : moves) {
        from << a;
        to << b;
    }
    auto *task = new Task(Task::Restore, from, {}, this);
    task->setDestinations(to);
    task->setExpected(expected);
    return launch(task);
}

Task *TaskManager::launch(Task *task) {
    m_tasks << task;
    connect(task, &Task::finished, this, [this, task] {
        m_delivered.insert(task);
        emit taskFinished(task);
        emit tasksChanged();
    });
    task->stampSources();
    ++m_started;
    taskPool()->start([task, turn = std::make_shared<TaskQueue::Turn>(*task), ended = m_ended]() mutable {
        task->run(turn->wait(task));
        // Out of the queue before anybody hears it finished, so busyWith agrees.
        turn.reset();
        QMetaObject::invokeMethod(task, &Task::finished, Qt::QueuedConnection);
        ended->release();
    });
    m_poll.start();
    emit tasksChanged();
    return task;
}

TaskManager::Busy TaskManager::busyWith(const QStringList &paths) { return TaskQueue::instance().busyWith(paths); }

int TaskManager::activeCount() const {
    return int(std::count_if(m_tasks.begin(), m_tasks.end(), [](Task *t) { return !t->isFinished(); }));
}

void TaskManager::clearFinished() {
    for (auto it = m_tasks.begin(); it != m_tasks.end();) {
        if (m_delivered.contains(*it)) {
            m_delivered.remove(*it);
            (*it)->deleteLater();
            it = m_tasks.erase(it);
        } else {
            ++it;
        }
    }
    emit tasksChanged();
}

bool TaskManager::waitForAll(int timeoutMs) {
    const bool done = taskPool()->waitForDone(timeoutMs);
    QCoreApplication::processEvents();
    return done;
}

QString trashInfoPath(const QString &trashedPath) {
    const QString files = parentOf(trashedPath);
    if (baseName(files) != QLatin1String("files"))
        return {};
    const QString info = joinPath(joinPath(parentOf(files), QStringLiteral("info")), baseName(trashedPath) + QStringLiteral(".trashinfo"));
    return QFileInfo::exists(info) ? info : QString();
}

QString trashOriginalPath(const QString &trashedPath) {
    const QString info = trashInfoPath(trashedPath);
    if (info.isEmpty())
        return {};
    QFile f(info);
    if (!f.open(QIODevice::ReadOnly))
        return {};
    bool inSection = false;
    for (const QByteArray &raw : f.readAll().split('\n')) {
        const QByteArray line = raw.trimmed();
        if (line.startsWith('['))
            inSection = line == "[Trash Info]";
        else if (inSection && line.startsWith("Path=")) {
            const QByteArray raw = QByteArray::fromPercentEncoding(line.mid(5));
            // A NUL would end the name early, and restore to another one than the one shown.
            if (raw.isEmpty() || raw.contains('\0'))
                return {};
            const QString path = QFile::decodeName(raw);
            if (path.startsWith(u'/'))
                return QDir::cleanPath(path);
            // Trash directories on other mounts store paths relative to the mount's top, and none may lead out of it.
            if (path.split(u'/').contains(QLatin1String("..")))
                return {};
            const QString trashDir = parentOf(parentOf(trashedPath));
            QString top = parentOf(trashDir);
            if (baseName(trashDir).startsWith(QLatin1String(".Trash-")))
                return QDir::cleanPath(joinPath(top, path));
            if (baseName(top) == QLatin1String(".Trash"))
                return QDir::cleanPath(joinPath(parentOf(top), path));
            return {};
        }
    }
    return {};
}

namespace {

// Why `path` can't be renamed or be a new name; empty if it can.
QString pathProblem(const QString &path) {
    const QString name = baseName(path);
    if (path.contains(QChar(0)) || name.isEmpty() || name == QLatin1String(".") || name == QLatin1String(".."))
        return QStringLiteral("%1 is not a usable name").arg(QString(name).replace(QChar(0), u'?'));
    if (!path.startsWith(u'/') || path.endsWith(u'/'))
        return QStringLiteral("%1 is not a usable path").arg(path);
    return {};
}

// ".<name>.scout-<purpose>-<random>", shortened to fit a file name without cutting a character in half.
QString hiddenName(const QString &name, const char *purpose) {
    constexpr qsizetype kLongestName = 255;
    const QByteArray ending = QStringLiteral(".scout-%1-%2")
                                  .arg(QLatin1String(purpose))
                                  .arg(QRandomGenerator::global()->generate(), 8, 16, QLatin1Char('0'))
                                  .toLatin1();
    const QByteArray bytes = QFile::encodeName(name);
    qsizetype kept = std::min(bytes.size(), kLongestName - 1 - ending.size());
    for (int i = 0; i < 3 && kept > 0 && kept < bytes.size() && (uchar(bytes[kept]) & 0xC0) == 0x80; ++i)
        --kept;
    return QFile::decodeName('.' + bytes.left(kept) + ending);
}

struct RenamePlan {
    // Where each path leads, so that every entry has one spelling.
    QStringList from, to;
    QList<FileStamp> stamps;
};

QString planRenames(const QList<QPair<QString, QString>> &renames, RenamePlan *plan) {
    QList<Walk> fromWalks, toWalks;
    for (const auto &[from, to] : renames) {
        for (const QString &path : {from, to})
            if (const QString problem = pathProblem(path); !problem.isEmpty())
                return problem;
        fromWalks << walkFolder(parentOf(from));
        toWalks << walkFolder(parentOf(to));
        plan->from << joinPath(fromWalks.last().real, baseName(from));
        plan->to << joinPath(toWalks.last().real, baseName(to));
    }
    const QSet<QString> sources(plan->from.cbegin(), plan->from.cend());
    // The entries that get a new name, known by device and inode however they are reached.
    QHash<Identity, QString> moving;
    for (int i = 0; i < renames.size(); ++i) {
        struct stat st {};
        if (plan->from[i] != plan->to[i] && lstat(QFile::encodeName(renames[i].first).constData(), &st) == 0)
            moving.insert({quint64(st.st_dev), quint64(st.st_ino)}, renames[i].first);
    }
    QSet<QString> targets, seen;
    QHash<Identity, QString> files;
    for (int i = 0; i < renames.size(); ++i) {
        const auto &[from, to] = renames[i];
        struct stat st {};
        if (lstat(QFile::encodeName(from).constData(), &st) != 0)
            return QStringLiteral("%1: %2").arg(baseName(from), errnoString());
        plan->stamps << fileStamp(from);
        if (targets.contains(plan->to[i]))
            return QStringLiteral("two entries would be named %1").arg(baseName(to));
        targets.insert(plan->to[i]);
        struct stat taken {};
        if (!sources.contains(plan->to[i]) && lstat(QFile::encodeName(to).constData(), &taken) == 0)
            return QStringLiteral("%1 already exists").arg(baseName(to));
        // Paths through an entry stop leading there once it is renamed, and marks and undo would follow them.
        if (plan->from[i] != plan->to[i]) {
            for (const Walk *walk : {&fromWalks[i], &toWalks[i]}) {
                for (const auto &[path, entry] : walk->passed) {
                    if (const auto renamed = moving.constFind(entry); renamed != moving.cend())
                        return QStringLiteral("%1 is inside %2, which is being renamed too").arg(baseName(from), baseName(*renamed));
                }
            }
        }
        if (seen.contains(plan->from[i]))
            return QStringLiteral("%1 is listed twice").arg(baseName(from));
        seen.insert(plan->from[i]);
        // Hard links, or one entry through two mounts.
        const Identity file{quint64(st.st_dev), quint64(st.st_ino)};
        if (const auto other = files.constFind(file); other != files.cend())
            return QStringLiteral("%1 is the same file as %2").arg(baseName(from), baseName(*other));
        files.insert(file, from);
    }
    return {};
}

} // namespace

QString checkRenames(const QList<QPair<QString, QString>> &renames, QList<FileStamp> *stamps) {
    RenamePlan plan;
    const QString problem = planRenames(renames, &plan);
    if (stamps)
        *stamps = plan.stamps;
    return problem;
}

QList<QPair<QString, QString>> renameAll(const QList<QPair<QString, QString>> &renames, QStringList *errors,
                                         const QList<FileStamp> &expected) {
    RenamePlan plan;
    QString problem = planRenames(renames, &plan);
    for (int i = 0; problem.isEmpty() && !expected.isEmpty() && i < renames.size(); ++i)
        if (expected.value(i) != plan.stamps[i])
            problem = QStringLiteral("%1 has changed since").arg(baseName(renames[i].first));
    if (!problem.isEmpty()) {
        errors->append(problem);
        return {};
    }
    QList<int> moves; // indexes of the pairs that rename something
    for (int i = 0; i < renames.size(); ++i)
        if (plan.from[i] != plan.to[i])
            moves << i;
    const int count = int(moves.size());

    // Where each entry is now, and what it is.
    struct Place {
        QString path;
        FileStamp stamp;
        void movedTo(const QString &to) {
            path = to;
            // A rename changes the change time, which stands in for the birth time on some file systems.
            if (const FileStamp now = fileStamp(to); now.dev == stamp.dev && now.ino == stamp.ino)
                stamp = now;
        }
    };
    struct Step {
        int move;
        QString from, to;
    };
    QList<Place> places;
    for (int i : moves)
        places.append({plan.from[i], plan.stamps[i]});
    QList<Step> steps;
    const auto moveTo = [&](int move, const QString &to, bool hiding) -> QString {
        Place &place = places[move];
        const auto &[from, newPath] = renames[moves[move]];
        if (fileStamp(place.path) != place.stamp)
            return QStringLiteral("%1 has changed since").arg(baseName(from));
        if (const int err = renameNoReplace(place.path, to); err != 0) {
            const QString why = QString::fromLocal8Bit(strerror(err));
            return hiding ? QStringLiteral("%1: %2").arg(baseName(from), why)
                          : QStringLiteral("%1 → %2: %3").arg(baseName(from), baseName(newPath), why);
        }
        steps.append({move, place.path, to});
        place.movedTo(to);
        return {};
    };

    // Each rename waits until its new name is free. Only a circle needs a hidden name, and only one at a
    // time, so little is left out of sight if scout is killed.
    QHash<QString, int> heir; // the move that takes each name
    QSet<QString> taken;
    for (int m = 0; m < count; ++m) {
        heir.insert(plan.to[moves[m]], m);
        taken.insert(plan.from[moves[m]]);
    }
    QList<int> ready;
    for (int m = count - 1; m >= 0; --m)
        if (!taken.contains(plan.to[moves[m]]))
            ready << m;
    QList<bool> left(count, true);
    int firstLeft = 0;
    const auto release = [&](const QString &name) {
        if (taken.remove(name) && heir.contains(name))
            ready << heir.value(name);
    };
    while (problem.isEmpty()) {
        while (!ready.isEmpty() && problem.isEmpty()) {
            const int m = ready.takeLast();
            problem = moveTo(m, plan.to[moves[m]], false);
            if (problem.isEmpty()) {
                left[m] = false;
                release(plan.from[moves[m]]);
            }
        }
        while (firstLeft < count && !left[firstLeft])
            ++firstLeft;
        if (!problem.isEmpty() || firstLeft == count)
            break;
        const QString &from = plan.from[moves[firstLeft]];
        problem = moveTo(firstLeft, joinPath(parentOf(from), hiddenName(baseName(from), "rename")), true);
        if (problem.isEmpty())
            release(from);
    }

    QList<QPair<QString, QString>> done;
    if (problem.isEmpty()) {
        for (int i : moves)
            done.append(renames[i]);
        return done;
    }
    errors->append(problem);
    // Takes back the last step first. An entry isn't there if a later step of its own couldn't be taken
    // back, or if another file has taken its place.
    for (auto step = steps.crbegin(); step != steps.crend(); ++step) {
        Place &place = places[step->move];
        if (place.path == step->to && fileStamp(step->to) == place.stamp && renameNoReplace(step->to, step->from) == 0)
            place.movedTo(step->from);
    }
    for (int m = 0; m < count; ++m) {
        const auto &[from, to] = renames[moves[m]];
        const Place &place = places[m];
        if (place.path == plan.from[moves[m]])
            continue;
        const QString where = place.path == plan.to[moves[m]] ? to : joinPath(parentOf(from), baseName(place.path));
        // Marks and undo follow it only if it is still there.
        if (fileStamp(place.path) != place.stamp) {
            errors->append(QStringLiteral("recovery needed: %1 was moved to %2 and has changed there since").arg(from, where));
            continue;
        }
        errors->append(QStringLiteral("recovery needed: %1 is now at %2").arg(from, where));
        done.append({from, where});
    }
    return done;
}
