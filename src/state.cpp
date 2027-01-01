#include "state.h"

#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QRandomGenerator>
#include <QScopeGuard>
#include <QStandardPaths>

#include <cerrno>
#include <climits>
#include <cstring>
#include <fcntl.h>
#include <functional>
#include <sys/file.h>
#include <sys/stat.h>
#include <unistd.h>

namespace {

QJsonObject load() {
    QFile f(state::path());
    if (!f.open(QIODevice::ReadOnly))
        return {};
    return QJsonDocument::fromJson(f.readAll()).object();
}

bool writeAll(int fd, const QByteArray &data) {
    const char *next = data.constData();
    size_t left = size_t(data.size());
    while (left > 0) {
        const ssize_t n = ::write(fd, next, left);
        if (n < 0 && errno == EINTR)
            continue;
        if (n <= 0) {
            if (n == 0)
                errno = EIO;
            return false;
        }
        next += n;
        left -= size_t(n);
    }
    return true;
}

// Replaces the file `path` leads to, keeping the symlinks on the way and the
// file's permissions, and returns an error or nothing. Not synced: on a busy
// disk that takes seconds, in which a window can't zoom or close. Only a power
// cut could lose the new file, and then it counts as empty.
QString replace(const QString &path, const QByteArray &contents) {
    auto failed = [](int err) { return QString::fromLocal8Bit(strerror(err)); };
    QByteArray final = QFile::encodeName(path);
    // Each link is read from its own folder without folding "..", which the
    // kernel follows through a folder that is itself a link; QFileInfo folds it.
    for (int links = 0;; ++links) {
        char next[PATH_MAX];
        const ssize_t n = ::readlink(final.constData(), next, sizeof next);
        if (n < 0)
            break;
        if (links == 40)
            return failed(ELOOP);
        const QByteArray target(next, qsizetype(n));
        final = target.startsWith('/') ? target : final.left(final.lastIndexOf('/') + 1) + target;
    }
    struct stat old {};
    bool existing = false;
    // Opened for writing, so a file made read-only on purpose stays as it is.
    if (const int fd = ::open(final.constData(), O_WRONLY | O_NONBLOCK | O_NOCTTY | O_CLOEXEC); fd >= 0) {
        existing = fstat(fd, &old) == 0;
        ::close(fd);
    } else if (errno != ENOENT) {
        return failed(errno);
    }
    QByteArray temp;
    int fd = -1;
    for (int attempt = 0; fd < 0 && attempt < 100; ++attempt) {
        temp = final + '.' + QByteArray::number(QRandomGenerator::global()->generate64(), 36);
        // A new file gets 0666 less the umask, as it did from QSaveFile.
        fd = ::open(temp.constData(), O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, existing ? 0600 : 0666);
        if (fd < 0 && errno != EEXIST)
            return failed(errno);
    }
    if (fd < 0)
        return failed(EEXIST);
    bool ok = (!existing || fchmod(fd, old.st_mode & 07777) == 0) && writeAll(fd, contents);
    int err = errno;
    if (::close(fd) != 0 && ok) {
        ok = false;
        err = errno;
    }
    if (ok) {
        if (::rename(temp.constData(), final.constData()) == 0)
            return {};
        err = errno;
    }
    ::unlink(temp.constData());
    return failed(err);
}

// The lock keeps another scout process from saving in between our read and our write.
void update(const std::function<void(QJsonObject &)> &change) {
    QDir().mkpath(QFileInfo(state::path()).absolutePath());
    const int lock = ::open(QFile::encodeName(state::path() + QStringLiteral(".lock")).constData(),
                            O_RDWR | O_CREAT | O_CLOEXEC, 0644);
    if (lock >= 0)
        flock(lock, LOCK_EX);
    const auto unlock = qScopeGuard([lock] {
        if (lock >= 0)
            ::close(lock);
    });
    QJsonObject root = load();
    change(root);
    if (const QString error = replace(state::path(), QJsonDocument(root).toJson()); !error.isEmpty())
        qWarning("could not write %s: %s", qPrintable(state::path()), qPrintable(error));
}

} // namespace

QString state::path() {
    return QStandardPaths::writableLocation(QStandardPaths::GenericStateLocation) + QStringLiteral("/scout/state.json");
}

std::optional<double> state::fontSize() {
    const QJsonValue v = load().value(QLatin1String("font-size"));
    return v.isDouble() ? std::optional<double>(v.toDouble()) : std::nullopt;
}

void state::setFontSize(std::optional<double> points) {
    update([points](QJsonObject &root) {
        if (points)
            root.insert(QLatin1String("font-size"), *points);
        else
            root.remove(QLatin1String("font-size"));
    });
}

std::optional<state::Session> state::session() {
    const QJsonValue v = load().value(QLatin1String("session"));
    if (!v.isObject())
        return std::nullopt;
    Session s;
    for (const QJsonValue &tab : v.toObject().value(QLatin1String("tabs")).toArray())
        if (tab.isString())
            s.tabs << tab.toString();
    s.active = v.toObject().value(QLatin1String("active")).toInt();
    return s;
}

void state::setSession(const Session &session) {
    update([&session](QJsonObject &root) {
        root.insert(QLatin1String("session"),
                    QJsonObject{{QLatin1String("tabs"), QJsonArray::fromStringList(session.tabs)},
                                {QLatin1String("active"), session.active}});
    });
}
