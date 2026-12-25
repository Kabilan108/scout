#pragma once

#include <QByteArray>
#include <QFile>
#include <QJsonArray>
#include <QJsonDocument>
#include <QString>
#include <QtEnvironmentVariables>

#include <cerrno>
#include <cstdio>
#include <cstdlib>
#include <fcntl.h>
#include <unistd.h>

// These programs act on whatever files they are told to, so they only run where
// `parity` has confined them: the folder above SCOUT_PARITY_ROOT must be out of reach.
inline void requireConfinement() {
    const QByteArray root = qgetenv("SCOUT_PARITY_ROOT");
    const QByteArray probe = root + "/../.confinement-probe";
    const int fd = root.isEmpty() ? -1 : open(probe.constData(), O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (fd >= 0) {
        close(fd);
        unlink(probe.constData());
    }
    if (root.isEmpty() || fd >= 0 || errno != EACCES) {
        std::fputs("not confined: start this through `parity`\n", stderr);
        std::exit(2);
    }
}

inline QJsonArray readJsonArray(const char *path) {
    QFile file(QString::fromLocal8Bit(path));
    QJsonParseError error;
    if (file.open(QIODevice::ReadOnly))
        if (const auto doc = QJsonDocument::fromJson(file.readAll(), &error); doc.isArray())
            return doc.array();
    std::fprintf(stderr, "%s: not a JSON array\n", path);
    std::exit(2);
}

inline void printLine(const QJsonDocument &json) {
    const QByteArray line = json.toJson(QJsonDocument::Compact) + '\n';
    std::fwrite(line.constData(), 1, size_t(line.size()), stdout);
    std::fflush(stdout);
}
