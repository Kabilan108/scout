#pragma once

#include <QByteArray>
#include <QString>
#include <QStringList>
#include <QUrl>

#include <functional>

// Every program scout starts for the user (apps, terminals, editors, new
// windows) and every URL it hands to the desktop goes through here, so tests
// can see the launches without starting anything.
namespace launcher {

bool startDetached(const QString &program, const QStringList &args, const QString &workingDir);
bool openUrl(const QUrl &url);

struct RunResult {
    bool started = false;
    bool crashed = false;
    int exitCode = 0;
    QByteArray out; // the last megabyte, as for err
    bool outTruncated = false;
    QByteArray err; // or why the program could not start
};
// Runs a program without a shell and reports how it ended. The program is in a
// session of its own and writes to files rather than pipes, so it carries on
// when scout quits; `done` then never runs.
void run(const QString &program, const QStringList &args, const QString &workingDir,
         std::function<void(const RunResult &)> done);
int runningCount();

// Sees every run() first; returning false keeps the program from starting.
using RunFilter = std::function<bool(const QString &program, const QStringList &args, const QString &workingDir)>;
void setRunFilter(RunFilter filter);

// Replaces startDetached and openUrl. For openUrl the program is "open-url" and the URL is the only argument.
using Hook = std::function<bool(const QString &program, const QStringList &args, const QString &workingDir)>;
void setHook(Hook hook);

} // namespace launcher
