// qtfileops OPERATIONS.json TRASH: applies file operations with scout's fileops.cpp
// and prints one line of JSON after each. The formats are in ../README.md.
#include "confined.h"
#include "fileops.h"

#include <QCoreApplication>
#include <QJsonObject>
#include <QStandardPaths>
#include <QThread>

#include <thread>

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
        QStringList from, to;
        for (const auto &[a, b] : pairs(operation["moves"])) {
            from << a;
            to << b;
        }
        Task task(Task::Restore, from, {});
        task.setDestinations(to);
        return runTask(task, QJsonValue::Undefined);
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
