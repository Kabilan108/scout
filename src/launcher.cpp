#include "launcher.h"

#include <QDesktopServices>
#include <QFile>
#include <QProcess>
#include <QStandardPaths>
#include <QTemporaryFile>

#include <memory>
#include <unistd.h>

namespace {

launcher::Hook &hook() {
    static launcher::Hook h;
    return h;
}

launcher::RunFilter &runFilter() {
    static launcher::RunFilter f;
    return f;
}

int g_running = 0;

struct Output {
    QTemporaryFile out;
    QTemporaryFile err;
};

constexpr qint64 kOutputLimit = 1024 * 1024;

QByteArray contents(QFile &file) {
    file.seek(std::max<qint64>(0, file.size() - kOutputLimit));
    return file.read(kOutputLimit);
}

} // namespace

bool launcher::startDetached(const QString &program, const QStringList &args, const QString &workingDir) {
    if (hook())
        return hook()(program, args, workingDir);
    return QProcess::startDetached(program, args, workingDir);
}

bool launcher::openUrl(const QUrl &url) {
    if (hook())
        return hook()(QStringLiteral("open-url"), {url.toString()}, {});
    return QDesktopServices::openUrl(url);
}

void launcher::run(const QString &program, const QStringList &args, const QString &workingDir,
                   std::function<void(const RunResult &)> done) {
    if (runFilter() && !runFilter()(program, args, workingDir))
        return;
    auto fail = [&done](const QString &why) {
        RunResult result;
        result.err = why.toUtf8();
        done(result);
    };
    if (!program.contains(u'/') && QStandardPaths::findExecutable(program).isEmpty()) {
        fail(QStringLiteral("%1 isn't on scout's PATH").arg(program));
        return;
    }
    auto output = std::make_shared<Output>();
    if (!output->out.open() || !output->err.open()) {
        fail(QStringLiteral("could not create a temporary file for the output"));
        return;
    }
    // No parent, and never deleted while running: destroying a QProcess kills its program.
    auto *process = new QProcess;
    process->setWorkingDirectory(workingDir);
    process->setStandardInputFile(QProcess::nullDevice());
    process->setStandardOutputFile(output->out.fileName());
    process->setStandardErrorFile(output->err.fileName());
    process->setChildProcessModifier([] { ::setsid(); });
    ++g_running;
    QObject::connect(process, &QProcess::finished, process, [process, output, done](int code, QProcess::ExitStatus status) {
        --g_running;
        process->deleteLater();
        done(RunResult{true, status == QProcess::CrashExit, code, contents(output->out),
                       output->out.size() > kOutputLimit, contents(output->err)});
    });
    QObject::connect(process, &QProcess::errorOccurred, process, [process, done](QProcess::ProcessError error) {
        if (error != QProcess::FailedToStart)
            return;
        --g_running;
        process->deleteLater();
        RunResult result;
        result.err = process->errorString().toUtf8();
        done(result);
    });
    process->start(program, args);
    // The program has both open by now; unlinked, nothing is left behind however scout exits.
    for (QTemporaryFile *file : {&output->out, &output->err}) {
        ::unlink(QFile::encodeName(file->fileName()).constData());
        file->setAutoRemove(false);
    }
}

int launcher::runningCount() { return g_running; }

void launcher::setRunFilter(RunFilter filter) { runFilter() = std::move(filter); }

void launcher::setHook(Hook h) { hook() = std::move(h); }
