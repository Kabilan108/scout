// qtkeys STEPS.json [PATH]: presses keys in a real MainWindow and prints its state
// as one line of JSON at startup and after each step. The formats are in ../README.md.
#include <QApplication>
#include <QElapsedTimer>
#include <QHeaderView>
#include <QJsonObject>
#include <QScrollBar>
#include <QSplitter>
#include <QStackedWidget>
#include <QTemporaryDir>
#include <QTest>
#include <QThreadPool>
#include <QtWidgets>

#include <deque>
#include <functional>
#include <map>
#include <memory>
#include <mutex>
#include <optional>
#include <sstream>

#include "confined.h"
// The state includes a few things only the window itself can see. Every header
// these include from outside scout is above, so only scout's own classes open up.
#define private public
#include "launcher.h"
#include "logging.h"
#include "mainwindow.h"
#include "startup.h"
#include "theme.h"
#undef private

namespace {

constexpr int kRows = 20;
QJsonArray g_launched;

QStringList g_lastLaunch;

bool record(const QString &program, const QStringList &args) {
    g_lastLaunch = QStringList{program} + args;
    QStringList shown = g_lastLaunch;
    if (program == QCoreApplication::arguments().first())
        shown[0] = QStringLiteral("scout");
    g_launched << QJsonArray::fromStringList(shown);
    return true;
}

QString mode(MainWindow &w) {
    if (!w.isVisible())
        return QStringLiteral("closed");
    if (w.prompt()->isOpen()) {
        switch (w.prompt()->style()) {
        case PromptSpec::Style::Confirm: return QStringLiteral("confirm");
        case PromptSpec::Style::Palette: return QStringLiteral("palette");
        case PromptSpec::Style::Bar: return QStringLiteral("prompt ") + w.m_prompt->m_spec.label;
        }
    }
    if (w.m_overlay == MainWindow::Overlay::Tasks)
        return QStringLiteral("tasks");
    if (w.m_overlay == MainWindow::Overlay::KeyMap)
        return QStringLiteral("keymap");
    return w.isVisualMode() ? QStringLiteral("visual") : QStringLiteral("normal");
}

QJsonObject state(MainWindow &w) {
    QStringList names;
    for (int i = 0; i < w.currentModel()->rowCount(); ++i)
        names << w.currentModel()->entry(i)->name;
    QStringList marks = w.marks()->paths();
    marks.sort();
    QStringList tabs;
    for (int i = 0; i < w.m_tabs.size(); ++i)
        tabs << (i == w.m_tab ? w.m_cwd : w.m_tabs[i].cwd);
    QStringList status = w.m_status->m_left;
    for (const StatusBar::Segment &s : std::as_const(w.m_status->m_right))
        status << s.text;
    const FileEntry *cursor = w.currentEntry();
    const bool typing = w.prompt()->isOpen() && w.prompt()->style() != PromptSpec::Style::Confirm;
    return {{"folder", w.cwd()},
            {"cursor", cursor ? QJsonValue(cursor->name) : QJsonValue()},
            {"marks", QJsonArray::fromStringList(marks)},
            {"tabs", QJsonArray::fromStringList(tabs)},
            {"active_tab", w.currentTab()},
            {"mode", mode(w)},
            {"prompt", typing ? QJsonValue(w.prompt()->text()) : QJsonValue()},
            {"message", w.statusBar()->message()},
            {"status", QJsonArray::fromStringList(status)},
            {"names", QJsonArray::fromStringList(names)},
            {"undo_depth", w.undoDepth()},
            {"launched", g_launched}};
}

bool isBusy(MainWindow &w) {
    return !w.isIdle() || w.tasks()->activeCount() > 0 || w.m_tasks.m_delivered.size() < w.m_tasks.m_tasks.size() ||
           w.m_walker.isRunning() || w.m_finderTimer.isActive();
}

// Until nothing is running and the state has held for a while: a folder watcher
// reports a change some time after it was made.
QJsonObject settled(MainWindow &w) {
    QElapsedTimer total, still;
    total.start();
    still.start();
    QJsonObject last = state(w);
    while (still.elapsed() < 150) {
        QTest::qWait(10);
        // The message stays until the next one: how long it shows is not part of the comparison.
        w.m_status->m_messageTimer.stop();
        const QJsonObject now = state(w);
        if (now != last || (w.isVisible() && isBusy(w))) {
            still.restart();
            last = now;
        }
        if (total.elapsed() > 20000) {
            std::fputs("the window never settled\n", stderr);
            std::exit(1);
        }
    }
    return last;
}

// The reverse of KeyMap::tokenFor.
void press(MainWindow &w, const QString &token) {
    static const QHash<QString, Qt::Key> named = {
        {"CR", Qt::Key_Return},   {"Esc", Qt::Key_Escape},      {"Space", Qt::Key_Space},     {"Tab", Qt::Key_Tab},
        {"BS", Qt::Key_Backspace}, {"Del", Qt::Key_Delete},     {"Up", Qt::Key_Up},           {"Down", Qt::Key_Down},
        {"Left", Qt::Key_Left},   {"Right", Qt::Key_Right},     {"Home", Qt::Key_Home},       {"End", Qt::Key_End},
        {"PageUp", Qt::Key_PageUp}, {"PageDown", Qt::Key_PageDown}, {"Insert", Qt::Key_Insert}, {"F2", Qt::Key_F2}};
    QWidget *target = w.prompt()->isOpen() ? static_cast<QWidget *>(w.prompt()->edit()) : &w;
    if (token.size() == 1) {
        // Text comes with the event; the key code only has to be plausible.
        const QChar c = token[0];
        const auto shift = c.isUpper() ? Qt::ShiftModifier : Qt::NoModifier;
        QTest::sendKeyEvent(QTest::Click, target, Qt::Key(c.toUpper().unicode()), QString(c), shift);
        return;
    }
    QString name = token.mid(1, token.size() - 2);
    Qt::KeyboardModifiers mods;
    while (name.size() > 2 && name[1] == u'-') {
        mods |= name[0] == u'C' ? Qt::ControlModifier : name[0] == u'A' ? Qt::AltModifier : Qt::ShiftModifier;
        name = name.mid(2);
    }
    if (name.size() != 1 && !named.contains(name)) {
        std::fprintf(stderr, "unknown key %s\n", qPrintable(token));
        std::exit(2);
    }
    const Qt::Key key = name.size() == 1 ? Qt::Key(name[0].toUpper().unicode()) : named[name];
    QTest::keyClick(target, key == Qt::Key_Tab && (mods & Qt::ShiftModifier) ? Qt::Key_Backtab : key, mods);
}

// Stands in for the editor started last: writes the names file and reports success.
void edit(const QJsonArray &lines) {
    QFile names(g_lastLaunch.value(g_lastLaunch.size() - 2)), done(g_lastLaunch.value(g_lastLaunch.size() - 1));
    if (g_lastLaunch.size() < 2 || !names.open(QIODevice::WriteOnly) || !done.open(QIODevice::WriteOnly)) {
        std::fputs("no editor is waiting\n", stderr);
        std::exit(2);
    }
    for (const QJsonValue &line : lines)
        names.write(line.toString().toUtf8() + '\n');
    names.close();
    done.write("0");
}

} // namespace

int main(int argc, char *argv[]) {
    if (argc < 2 || argc > 3) {
        std::fputs("usage: qtkeys STEPS.json [PATH]\n", stderr);
        return 2;
    }
    requireConfinement();
    QApplication app(argc, argv);
    QApplication::setApplicationName(QStringLiteral("scout"));
    launcher::setHook([](const QString &program, const QStringList &args, const QString &) { return record(program, args); });
    launcher::setRunFilter([](const QString &program, const QStringList &args, const QString &) { return !record(program, args); });
    Theme::instance().init();
    const QJsonArray steps = readJsonArray(argv[1]);
    const auto window = startup::openWindow(argc > 2 ? QStringList{QString::fromLocal8Bit(argv[2])} : QStringList(), true);
    MainWindow &w = *window;
    w.resize(1200, 600);
    w.show();
    QTest::qWait(1);
    // Pages move by the rows that fit, so the same number has to fit everywhere.
    const int row = Theme::instance().rowHeight();
    w.resize(w.width(), w.height() + kRows * row + row / 2 - w.currentView()->viewport()->height());
    QTest::qWait(1);
    if (w.currentView()->visibleRows() != kRows) {
        std::fprintf(stderr, "%d rows fit, not %d\n", w.currentView()->visibleRows(), kRows);
        return 1;
    }
    printLine(QJsonDocument(settled(w)));
    for (const QJsonValue &step : steps) {
        if (step["editor"].isArray())
            edit(step["editor"].toArray());
        for (const QString &token : KeyMap::parseSequence(step["keys"].toString()))
            press(w, token);
        // The editor's end is noticed by a timer.
        if (step["editor"].isArray())
            QTest::qWait(400);
        printLine(QJsonDocument(settled(w)));
    }
    std::fflush(stdout);
    if (w.isVisible())
        w.close();
    return 0;
}
