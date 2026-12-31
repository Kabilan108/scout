#pragma once

#include <QList>
#include <QMutex>
#include <QObject>
#include <QPair>
#include <QSemaphore>
#include <QSet>
#include <QStringList>
#include <QTimer>

#include <atomic>
#include <functional>
#include <memory>

// Device, inode and birth time: inode numbers alone get reused right away.
struct FileStamp {
    quint64 dev = 0;
    quint64 ino = 0;
    qint64 born = 0;
    bool exists() const { return ino != 0; }
    bool operator==(const FileStamp &) const = default;
};
FileStamp fileStamp(const QString &path);

class Task : public QObject {
    Q_OBJECT
public:
    // Restore moves each source to an exact destination path; undo uses it.
    enum Kind { Copy, Move, Link, Trash, Delete, Restore };
    enum State { Running, Done, Failed, Cancelled };

    struct Progress {
        State state = Running;
        qint64 totalBytes = 0;
        qint64 doneBytes = 0;
        int totalItems = 0;
        int doneItems = 0;
        QString current;
        QStringList errors;
        QStringList created; // destination paths of copied/moved/linked/restored items
        QList<QPair<QString, QString>> moved; // (from, to) for moves, trashing and restores
    };

    Task(Kind kind, QStringList sources, QString targetDir, QObject *parent = nullptr);
    // For Restore: one destination per source.
    void setDestinations(QStringList destinations) { m_destinations = std::move(destinations); }
    // For undo: one stamp per source. A source that isn't that file when its
    // turn comes is left alone.
    void setExpected(QList<FileStamp> stamps) { m_expected = std::move(stamps); }

    Kind kind() const { return m_kind; }
    QStringList sources() const { return m_sources; }
    QString targetDir() const { return m_targetDir; }
    QStringList destinations() const { return m_destinations; }
    QString title() const;
    QString verb() const;
    Progress progress() const;
    double fraction() const;
    bool isFinished() const { return progress().state != Running; }
    void cancel() { m_cancel = true; }
    bool isCancelled() const { return m_cancel.load(); }

    // Remembers which files the sources are now, for a run that has to wait.
    void stampSources();
    void noteWaiting();
    // Runs on a worker thread. After other tasks `othersRan`, sources that
    // aren't the files they were when the task was started are left alone.
    void run(bool othersRan = false);

signals:
    void finished();

private:
    void update(const std::function<void(Progress &)> &fn);

    Kind m_kind;
    QStringList m_sources;
    QString m_targetDir;
    QStringList m_destinations;
    QList<FileStamp> m_stamps;
    QList<FileStamp> m_expected;
    mutable QMutex m_mutex;
    Progress m_progress;
    std::atomic_bool m_cancel{false};
};

// True if one task takes, or is going to create, something that is the same as,
// inside, or reached through something of the other's. Such tasks run one after
// the other.
bool tasksOverlap(const Task &a, const Task &b);

// Tasks of all managers share one queue, since every window works on the same files.
class TaskManager : public QObject {
    Q_OBJECT
public:
    explicit TaskManager(QObject *parent = nullptr);
    ~TaskManager() override;

    // `expected`: see Task::setExpected.
    Task *start(Task::Kind kind, const QStringList &sources, const QString &targetDir = {},
                const QList<FileStamp> &expected = {});
    // Moves each pair's first path to exactly its second path, never replacing anything.
    Task *startRestore(const QList<QPair<QString, QString>> &moves, const QList<FileStamp> &expected = {});
    QList<Task *> tasks() const { return m_tasks; }
    struct Busy {
        // Starting: a task hasn't looked up where its paths lead yet, so they
        // could lead to any of `paths`.
        enum Reason { No, InUse, Starting } reason = No;
        explicit operator bool() const { return reason != No; }
    };
    // Whether an unfinished task of any manager takes or makes one of `paths`,
    // something inside or reached through one, or a folder one is in. Renames
    // and new files check this first, as they don't wait in the queue. May wait
    // a moment for tasks that are about to look up their paths.
    static Busy busyWith(const QStringList &paths);
    int activeCount() const;
    void clearFinished();
    // Blocks until every running task finishes. Used by tests and on quit.
    bool waitForAll(int timeoutMs);

signals:
    void tasksChanged();
    void taskFinished(Task *task);

private:
    Task *launch(Task *task);

    QList<Task *> m_tasks;
    QSet<Task *> m_delivered;
    int m_started = 0;
    // Counts the workers that are done with their task. They share it, as one may outlive the manager.
    std::shared_ptr<QSemaphore> m_ended = std::make_shared<QSemaphore>();
    QTimer m_poll;
};

// First free "name", "name (2)", ... in `dir`; empty if none is free.
QString uniqueDestination(const QString &dir, const QString &name);
// rename() that fails with EEXIST instead of replacing; returns 0 or an errno.
int renameNoReplace(const QString &from, const QString &to);
// The fallback for filesystems without RENAME_NOREPLACE.
int renameByReservation(const QString &from, const QString &to);
// Renames `from` into `dir` under the first free variant of `name`.
QString moveToUnique(const QString &from, const QString &dir, const QString &name, int *errorNumber);
// True if `dir` is `folder` or below it, following symlinks in `dir`.
bool isSameOrInside(const QString &dir, const QString &folder);
// $XDG_DATA_HOME/Trash
QString homeTrash();
// The top folder of the mount that `folder` is on; empty if it can't be found.
QString mountTop(const QString &folder);
// Moves `source` into the trash `home` if that is on the same mount, and
// otherwise into the trash at the top of the source's own mount, which `top`
// finds. Never copies and never replaces anything. Returns where it went, or
// empty with the reason in `error`.
QString trashEntry(const QString &source, QString *error, const QString &home = homeTrash(),
                   const std::function<QString(const QString &)> &top = mountTop);
// Where a file in a freedesktop trash ("<trash>/files/<name>") came from; empty if unknown.
QString trashOriginalPath(const QString &trashedPath);
// The .trashinfo file that belongs to a trashed path; empty if it isn't one.
QString trashInfoPath(const QString &trashedPath);
// Checks renames as renameAll does, changing nothing. Returns the problem, or
// an empty string: a path that leads through something else being renamed, one
// file named twice, a new name that is taken, a name that can't be one, a path
// that isn't absolute.
// `stamps` gets the identity of each source, for renameAll's `expected`.
QString checkRenames(const QList<QPair<QString, QString>> &renames, QList<FileStamp> *stamps = nullptr);
// Renames every (from, to) pair, also when they swap names or pass them on in a
// circle. Never replaces a path that isn't itself being renamed away. Changes
// nothing if checkRenames finds a problem, or if a source isn't the file that
// `expected` (when given) describes. All or nothing: after a failure, every
// rename is taken back. An entry that can't be put back is named in `errors` as
// "recovery needed: <from> is now at <path>", and returned as (from, path),
// unless it has changed there since.
// Otherwise returns the pairs that were applied.
QList<QPair<QString, QString>> renameAll(const QList<QPair<QString, QString>> &renames, QStringList *errors,
                                         const QList<FileStamp> &expected = {});
