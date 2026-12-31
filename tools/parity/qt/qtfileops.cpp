// qtfileops OPERATIONS.json TRASH: applies file operations with scout's fileops.cpp
// and prints one line of JSON after each. The formats are in ../README.md.
#include "confined.h"
#include "fileops.h"

#include <QCoreApplication>
#include <QFile>
#include <QFileInfo>
#include <QJsonObject>
#include <QStandardPaths>
#include <QThread>

#include <algorithm>
#include <thread>
#include <unistd.h>

namespace {

QStringList strings(const QJsonValue &value) {
    QStringList out;
    for (const QJsonValue &v : value.toArray())
        out << v.toString();
    return out;
}

QList<QPair<QString, QString>> pairs(const QJsonValue &value) {
    QList<QPair<QString, QString>> out;
    for (const QJsonValue &v : value.toArray())
        out.append({v[0].toString(), v[1].toString()});
    return out;
}

QJsonArray json(const QList<QPair<QString, QString>> &pairs) {
    QJsonArray out;
    for (const auto &[from, to] : pairs)
        out << QJsonArray{from, to};
    return out;
}

QJsonObject runTask(Task &task, const QJsonValue &cancelAt) {
    std::thread worker([&task] { task.run(); });
    if (!cancelAt.isUndefined()) {
        while (!task.isFinished() && task.progress().doneBytes < cancelAt.toInteger())
            QThread::usleep(200);
        task.cancel();
    }
    worker.join();
    const Task::Progress p = task.progress();
    static const char *states[] = {"running", "done", "failed", "cancelled"};
    return {{"state", states[p.state]},
            {"errors", QJsonArray::fromStringList(p.errors)},
            {"created", QJsonArray::fromStringList(p.created)},
            {"moved", json(p.moved)}};
}

// The folders above `path` that don't exist, the deepest first.
QStringList missingFolders(const QString &path) {
    QStringList missing;
    for (QString folder = QFileInfo(path).path(); !QFileInfo(folder).exists() && !QFileInfo(folder).isSymLink(); folder = QFileInfo(folder).path())
        missing << folder;
    return missing;
}

QJsonObject apply(const QJsonObject &operation) {
    static const QHash<QString, Task::Kind> kinds = {{"copy", Task::Copy},   {"move", Task::Move},     {"link", Task::Link},
                                                     {"trash", Task::Trash}, {"delete", Task::Delete}, {"restore", Task::Restore}};
    const QString op = operation["op"].toString();
    if (op == QLatin1String("rename_all")) {
        QStringList errors;
        const auto done = renameAll(pairs(operation["renames"]), &errors);
        return {{"state", errors.isEmpty() ? "done" : "failed"},
                {"errors", QJsonArray::fromStringList(errors)},
                {"created", QJsonArray()},
                {"moved", json(done)}};
    }
    if (!kinds.contains(op)) {
        std::fprintf(stderr, "unknown operation %s\n", qPrintable(op));
        std::exit(2);
    }
    if (op == QLatin1String("restore")) {
        QStringList from, to, missing;
        for (const auto &[a, b] : pairs(operation["moves"])) {
            from << a;
            to << b;
            missing << missingFolders(b);
        }
        Task task(Task::Restore, from, {});
        task.setDestinations(to);
        const QJsonObject outcome = runTask(task, QJsonValue::Undefined);
        // Scout leaves the folders it made for what it then couldn't restore, and the Rust version doesn't; see
        // rust/differences.md. Left alone, the operations after this one would find different files. rmdir only takes
        // empty ones.
        std::sort(missing.begin(), missing.end(), [](const QString &a, const QString &b) { return a.size() > b.size(); });
        const QStringList restored = strings(outcome["created"]);
        // An empty folder can also be one that was restored, or be in one.
        const auto isRestored = [&restored](const QString &folder) {
            return std::any_of(restored.begin(), restored.end(),
                               [&folder](const QString &r) { return folder == r || folder.startsWith(r + QLatin1Char('/')); });
        };
        for (const QString &folder : std::as_const(missing))
            if (!isRestored(folder))
                rmdir(QFile::encodeName(folder).constData());
        return outcome;
    }
    Task task(kinds[op], strings(operation["sources"]), operation["into"].toString());
    return runTask(task, operation["cancel_at_bytes"]);
}

} // namespace

int main(int argc, char *argv[]) {
    if (argc != 3) {
        std::fputs("usage: qtfileops OPERATIONS.json TRASH\n", stderr);
        return 2;
    }
    requireConfinement();
    QCoreApplication app(argc, argv);
    // Qt finds the trash by itself; make sure that it finds the one meant.
    if (QStandardPaths::writableLocation(QStandardPaths::GenericDataLocation) + QStringLiteral("/Trash") != QString::fromLocal8Bit(argv[2])) {
        std::fputs("TRASH must be $XDG_DATA_HOME/Trash\n", stderr);
        return 2;
    }
    for (const QJsonValue &operation : readJsonArray(argv[1]))
        printLine(QJsonDocument(apply(operation.toObject())));
    return 0;
}
