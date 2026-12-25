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
#include <QtConcurrent>
#include <QtWidgets>

#include <KSyntaxHighlighting/Definition>
#include <KSyntaxHighlighting/Repository>
#include <KSyntaxHighlighting/SyntaxHighlighter>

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
#include "preview.h"
#include "startup.h"
#include "theme.h"
#undef private

namespace {

constexpr int kRows = 20;
constexpr int kStillMs = 150;
QJsonArray g_launched;
QStringList g_lastLaunch;

void record(const QString &program, const QStringList &args) {
    g_lastLaunch = QStringList{program} + args;
    QStringList shown = g_lastLaunch;
    if (program == QCoreApplication::arguments().first())
        shown[0] = QStringLiteral("scout");
    g_launched << QJsonArray::fromStringList(shown);
}

[[noreturn]] void giveUp(const char *why, int status = 1) {
    std::fprintf(stderr, "%s\n", why);
    std::exit(status);
}

QJsonValue orNull(const QString &text) { return text.isEmpty() ? QJsonValue() : QJsonValue(text); }

QMenu *openMenu() { return qobject_cast<QMenu *>(QApplication::activePopupWidget()); }

QString mode(MainWindow &w) {
    if (!w.isVisible())
        return QStringLiteral("closed");
    if (openMenu())
        return QStringLiteral("menu");
    if (w.prompt()->isOpen()) {
        switch (w.prompt()->style()) {
        case PromptSpec::Style::Confirm: return QStringLiteral("confirm");
        case PromptSpec::Style::Palette:
            // Three cards share this style; only their placeholder tells which one is open.
            if (w.m_finderActive)
                return QStringLiteral("find");
            return w.m_prompt->m_spec.placeholder == QStringLiteral("Search applications") ? QStringLiteral("open-with")
                                                                                           : QStringLiteral("palette");
        case PromptSpec::Style::Bar: return QStringLiteral("prompt ") + w.m_prompt->m_spec.label;
        }
    }
    if (w.m_overlay == MainWindow::Overlay::Tasks)
        return QStringLiteral("tasks");
    if (w.m_overlay == MainWindow::Overlay::KeyMap)
        return QStringLiteral("keymap");
    if (w.m_failure->isVisible())
        return QStringLiteral("failure");
    return w.isVisualMode() ? QStringLiteral("visual") : QStringLiteral("normal");
}

QString focus(MainWindow &w) {
    if (openMenu())
        return QStringLiteral("menu");
    QWidget *widget = QApplication::focusWidget();
    if (widget == w.prompt()->edit())
        return QStringLiteral("prompt");
    if (widget == &w)
        return QStringLiteral("list");
    return widget ? QStringLiteral("elsewhere: ") + QLatin1String(widget->metaObject()->className()) : QStringLiteral("nowhere");
}

QJsonObject preview(MainWindow &w) {
    Preview *p = w.preview();
    QJsonValue kind, name, page, pages, line, text;
    if (p->isVisible()) {
        static const char *kinds[] = {"none", "folder", "text", "image", "info"};
        kind = kinds[int(p->kind())];
        name = orNull(p->path().section(u'/', -1));
        if (p->kind() == Preview::Kind::Text) {
            const QTextBlock top = p->m_text->cursorForPosition(QPoint(0, 0)).block();
            line = top.blockNumber() + 1;
            text = top.text();
        } else if (p->kind() == Preview::Kind::Directory) {
            if (const QModelIndex top = p->dirView()->indexAt(QPoint(1, 1)); top.isValid()) {
                line = top.row() + 1;
                text = p->dirModel()->entry(top.row())->name;
            }
        } else if (p->kind() == Preview::Kind::Image && p->pdfPages() > 0) {
            page = p->pdfPage();
            pages = p->pdfPages();
        }
    }
    return {{"shown", p->isVisible()}, {"kind", kind}, {"name", name}, {"page", page}, {"pages", pages}, {"line", line}, {"text", text}};
}

QJsonValue picker(MainWindow &w) {
    if (QMenu *menu = openMenu()) {
        int items = 0;
        for (const QAction *a : menu->actions())
            items += !a->isSeparator();
        const QAction *active = menu->activeAction();
        return QJsonObject{{"selected", active ? QJsonValue(active->text().section(u'\t', 0, 0)) : QJsonValue()}, {"items", items}};
    }
    if (!w.picker()->isVisible())
        return {};
    const PickerItem *selected = w.prompt()->style() == PromptSpec::Style::Confirm ? nullptr : w.picker()->selectedItem();
    return QJsonObject{{"selected", selected ? QJsonValue(selected->text) : QJsonValue()}, {"items", w.picker()->items().size()}};
}

QJsonObject state(MainWindow &w) {
    QStringList names;
    for (int i = 0; i < w.currentModel()->rowCount(); ++i)
        names << w.currentModel()->entry(i)->name;
    QStringList tabs;
    for (int i = 0; i < w.m_tabs.size(); ++i)
        tabs << (i == w.m_tab ? w.m_cwd : w.m_tabs[i].cwd);
    QStringList status = w.m_status->m_left;
    for (const StatusBar::Segment &s : std::as_const(w.m_status->m_right))
        status << s.text;
    const FileEntry *cursor = w.currentEntry();
    const bool typing = w.prompt()->isOpen() && w.prompt()->style() != PromptSpec::Style::Confirm;
    const HeaderBar *header = w.headerBar();
    const QModelIndex top = w.currentView()->indexAt(QPoint(1, 1));
    QJsonValue failure;
    if (w.m_failure->isVisible())
        failure = QJsonArray::fromStringList(QStringList{w.m_failure->title(), w.m_failure->m_meta} + w.m_failure->lines());
    return {{"folder", w.cwd()},
            {"cursor", cursor ? QJsonValue(cursor->name) : QJsonValue()},
            {"marks", QJsonArray::fromStringList(w.marks()->paths())},
            {"tabs", QJsonArray::fromStringList(tabs)},
            {"active_tab", w.currentTab()},
            {"mode", mode(w)},
            {"focus", focus(w)},
            {"title", w.windowTitle()},
            {"header", QJsonArray{header->m_dir, header->m_name}},
            {"prompt", typing ? QJsonValue(w.prompt()->text()) : QJsonValue()},
            {"picker", picker(w)},
            {"search", QJsonObject{{"text", orNull(w.currentView()->highlight().pattern())},
                                   {"match", orNull(w.prompt()->isOpen() ? w.prompt()->info() : QString())}}},
            {"preview", preview(w)},
            {"properties", w.m_propertiesOpen},
            {"text_size", Theme::instance().font().pointSizeF()},
            {"failure", failure},
            {"message", w.statusBar()->message()},
            {"status", QJsonArray::fromStringList(status)},
            {"names", QJsonArray::fromStringList(names)},
            {"first_row", top.isValid() ? QJsonValue(top.row() + 1) : QJsonValue()},
            {"undo_depth", w.undoDepth()},
            {"launched", g_launched}};
}

bool isLoading(DirModel *model) { return model->isLoading() || model->m_reloadTimer.isActive(); }

// Anything that will still change the state without another key. The which-key
// delay isn't here: its popup is not part of the state.
QString busyWith(MainWindow &w) {
    if (!w.isVisible())
        return {};
    if (!w.isIdle() || isLoading(w.currentModel()) || isLoading(w.parentModel()) || isLoading(w.preview()->dirModel()))
        return QStringLiteral("a listing");
    if (w.m_previewTimer.isActive() || (w.preview()->m_process && w.preview()->m_process->state() != QProcess::NotRunning) ||
        (w.preview()->m_infoProcess && w.preview()->m_infoProcess->state() != QProcess::NotRunning))
        return QStringLiteral("a preview");
    if (QThreadPool::globalInstance()->activeThreadCount() > 0)
        return QStringLiteral("a background thread");
    if (w.tasks()->activeCount() > 0 || w.m_tasks.m_delivered.size() < w.m_tasks.m_tasks.size())
        return QStringLiteral("a file task");
    if (w.m_walker.isRunning() || w.m_finderTimer.isActive())
        return QStringLiteral("the finder");
    if (w.m_sizeTimer.isActive())
        return QStringLiteral("counting a folder's size");
    if (w.m_ambiguityTimer.isActive())
        return QStringLiteral("keys that could go on");
    if (!w.m_runningActions.isEmpty() || launcher::runningCount() > 0)
        return QStringLiteral("an action");
    // A poll for an editor that is still open never ends by itself.
    if (const QString done = g_lastLaunch.value(g_lastLaunch.size() - 1);
        w.m_renamePoll.isActive() && done.endsWith(QStringLiteral("/done")) && QFile::exists(done))
        return QStringLiteral("a finished editor");
    return {};
}

// Until nothing is running and the state has held for a while: a folder watcher
// reports a change some time after it was made.
QJsonObject settled(MainWindow &w) {
    QElapsedTimer total, still;
    total.start();
    still.start();
    QJsonObject last = state(w);
    while (still.elapsed() < kStillMs) {
        QTest::qWait(10);
        // The message stays until the next one: how long it shows is not part of the comparison.
        w.m_status->m_messageTimer.stop();
        const QJsonObject now = state(w);
        const QString busy = busyWith(w);
        if (now != last || !busy.isEmpty()) {
            still.restart();
            last = now;
        }
        if (total.elapsed() > 20000)
            giveUp(qPrintable(QStringLiteral("the window never settled: ") + (busy.isEmpty() ? QStringLiteral("its state keeps changing") : busy)));
    }
    return last;
}

// The reverse of KeyMap::tokenFor, sent where a real key press would go.
void press(MainWindow &w, const QString &token) {
    static const QHash<QString, Qt::Key> named = {
        {"CR", Qt::Key_Return},   {"Esc", Qt::Key_Escape},      {"Space", Qt::Key_Space},     {"Tab", Qt::Key_Tab},
        {"BS", Qt::Key_Backspace}, {"Del", Qt::Key_Delete},     {"Up", Qt::Key_Up},           {"Down", Qt::Key_Down},
        {"Left", Qt::Key_Left},   {"Right", Qt::Key_Right},     {"Home", Qt::Key_Home},       {"End", Qt::Key_End},
        {"PageUp", Qt::Key_PageUp}, {"PageDown", Qt::Key_PageDown}, {"Insert", Qt::Key_Insert}, {"F2", Qt::Key_F2}};
    if (!w.isVisible())
        giveUp("a key after the window closed", 2);
    QWidget *target = QApplication::activePopupWidget();
    if (!target)
        target = QApplication::focusWidget();
    if (!target)
        giveUp("no widget has the focus");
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
    if (name.size() != 1 && !named.contains(name))
        giveUp(qPrintable(QStringLiteral("unknown key ") + token), 2);
    const Qt::Key key = name.size() == 1 ? Qt::Key(name[0].toUpper().unicode()) : named[name];
    QTest::keyClick(target, key == Qt::Key_Tab && (mods & Qt::ShiftModifier) ? Qt::Key_Backtab : key, mods);
}

// Stands in for the editor started last: writes the names file and reports success.
void edit(const QJsonArray &lines) {
    QFile names(g_lastLaunch.value(g_lastLaunch.size() - 2)), done(g_lastLaunch.value(g_lastLaunch.size() - 1));
    if (g_lastLaunch.size() < 2 || !names.open(QIODevice::WriteOnly) || !done.open(QIODevice::WriteOnly))
        giveUp("no editor is waiting", 2);
    for (const QJsonValue &line : lines)
        names.write(line.toString().toUtf8() + '\n');
    names.close();
    done.write("0");
}

class Player {
public:
    Player(MainWindow &w, QJsonArray steps) : m_w(w), m_steps(std::move(steps)) {}

    // An open menu runs an event loop of its own, so the steps that follow it run
    // inside that loop, up to the one that closes the menu.
    void play(bool inMenu = false) {
        while (m_next < m_steps.size()) {
            const QJsonValue step = m_steps[m_next++];
            if (step["menu"].toBool()) {
                QTimer::singleShot(0, &m_w, [this] {
                    if (!openMenu())
                        giveUp("no menu opened");
                    print();
                    play(true);
                    // The steps ended with the menu open.
                    if (QMenu *menu = openMenu())
                        menu->close();
                });
                const int row = m_w.cursorRow();
                const QRect rect = m_w.currentView()->visualRect(m_w.currentModel()->index(std::max(0, row)));
                emit m_w.currentView()->contextMenuRequested(row, m_w.currentView()->viewport()->mapToGlobal(rect.center()));
                if (m_owed)
                    print();
                continue;
            }
            if (step["editor"].isArray())
                edit(step["editor"].toArray());
            for (const QString &token : KeyMap::parseSequence(step["keys"].toString()))
                press(m_w, token);
            if (inMenu && !openMenu()) {
                m_owed = true;
                return;
            }
            print();
        }
    }

private:
    void print() {
        m_owed = false;
        printLine(QJsonDocument(settled(m_w)));
    }

    MainWindow &m_w;
    QJsonArray m_steps;
    qsizetype m_next = 0;
    bool m_owed = false; // the step that closed the menu hasn't been printed yet
};

} // namespace

int main(int argc, char *argv[]) {
    if (argc < 2 || argc > 3)
        giveUp("usage: qtkeys STEPS.json [PATH]", 2);
    requireConfinement();
    // `parity` passes no QT_PLUGIN_PATH on, and without the plugins Qt shows some images as text.
    for (const QString &path : QStringLiteral(SCOUT_QT_PLUGINS).split(u':', Qt::SkipEmptyParts))
        QCoreApplication::addLibraryPath(path);
    QApplication app(argc, argv);
    QApplication::setApplicationName(QStringLiteral("scout"));
    launcher::setHook([](const QString &program, const QStringList &args, const QString &) {
        record(program, args);
        return true;
    });
    // Actions report how they ended, so the fixture's own scripts do run, and a
    // program that doesn't exist is left to fail.
    launcher::setRunFilter([](const QString &program, const QStringList &args, const QString &) {
        record(program, args);
        return program.startsWith(QDir::homePath() + QStringLiteral("/bin/")) || QStandardPaths::findExecutable(program).isEmpty();
    });
    Theme::instance().init();
    const QJsonArray steps = readJsonArray(argv[1]);
    const auto window = startup::openWindow(argc > 2 ? QStringList{QString::fromLocal8Bit(argv[2])} : QStringList(), true);
    MainWindow &w = *window;
    // Without a display Qt says that no clipboard is ever ours, so the window would forget what it copied at once.
    QObject::disconnect(QGuiApplication::clipboard(), &QClipboard::dataChanged, &w, nullptr);
    w.resize(1200, 600);
    w.show();
    w.activateWindow();
    if (!QTest::qWaitForWindowActive(&w))
        giveUp("the window never became active");
    // Pages move by the rows that fit, so the same number has to fit everywhere.
    const int row = Theme::instance().rowHeight();
    w.resize(w.width(), w.height() + kRows * row - w.currentView()->viewport()->height());
    QTest::qWait(1);
    if (w.currentView()->visibleRows() != kRows)
        giveUp(qPrintable(QStringLiteral("%1 rows fit, not %2").arg(w.currentView()->visibleRows()).arg(kRows)));
    printLine(QJsonDocument(settled(w)));
    Player(w, steps).play();
    if (w.isVisible())
        w.close();
    return 0;
}
