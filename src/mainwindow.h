#pragma once

#include <QHash>
#include <QSplitter>
#include <QStackedWidget>
#include <QTimer>
#include <QWidget>

#include <atomic>
#include <memory>
#include <optional>

#include "actions.h"
#include "chooser.h"
#include "clipboard.h"
#include "columnview.h"
#include "commands.h"
#include "desktopentry.h"
#include "dirmodel.h"
#include "fileops.h"
#include "finder.h"
#include "keymap.h"
#include "launcher.h"
#include "overlays.h"
#include "preview.h"
#include "prompt.h"

class QMenu;
class QTemporaryDir;

class MainWindow : public QWidget {
    Q_OBJECT
public:
    explicit MainWindow(const QString &startPath, bool loadUserConfig = true, QWidget *parent = nullptr);
    ~MainWindow() override;

    QString cwd() const { return m_cwd; }
    const FileEntry *currentEntry() const;
    int cursorRow() const;
    DirModel *currentModel() const { return m_currentModel; }
    DirModel *parentModel() const { return m_parentModel; }
    ColumnView *currentView() const { return m_currentView; }
    Preview *preview() const { return m_preview; }
    Prompt *prompt() const { return m_prompt; }
    PickerList *picker() const { return m_picker; }
    StatusBar *statusBar() const { return m_status; }
    HeaderBar *headerBar() const { return m_header; }
    WhichKey *whichKey() const { return m_whichKey; }
    KeyMapSheet *keyMapSheet() const { return m_keySheet; }
    FailureCard *failureCard() const { return m_failure; }
    PropertiesShelf *propertiesShelf() const { return m_shelf; }
    bool isVisualMode() const { return m_visual; }
    TaskManager *tasks() { return &m_tasks; }
    Marks *marks() { return &m_marks; }
    KeyMap *keymap() { return &m_keys; }
    // The bindings before scout.conf ran.
    const KeyMap &defaultKeys() const { return m_defaultKeys; }
    const CommandRegistry &commands() const { return m_commands; }
    const ViewOptions &options() const { return m_options; }
    bool isIdle() const;

    bool runCommandLine(const QString &line, int count = 0);
    bool cd(const QString &path, const QString &selectName = {}, bool recordHistory = true);
    QStringList targets() const;

    int tabCount() const { return int(m_tabs.size()); }
    // Reopens the tabs of the window closed last (see state.h), skipping
    // folders that are gone. False if nothing was saved.
    bool restoreSession();
    int currentTab() const { return m_tab; }
    int undoDepth() const { return int(m_undo.size()); }
    // Applies renames (see renameAll) and records for undo what happened; returns false if anything failed.
    // `expected` holds the identity of each source when the renames were checked.
    bool applyRenames(const QList<QPair<QString, QString>> &renames, bool recordUndo = true, const QList<FileStamp> &expected = {});
    // Bulk rename without an editor: `edit` receives the lines and returns the edited lines.
    void bulkRenameWith(const std::function<QStringList(const QStringList &)> &edit);

    // Turns this window into a file chooser. `done` runs exactly once, when the
    // user accepts or cancels, or the window closes.
    void setChooser(const ChooserRequest &request, std::function<void(const ChooserResult &)> done);
    bool isChooser() const { return m_chooserBar != nullptr; }
    ChooserBar *chooserBar() const { return m_chooserBar; }
    void finishChooser(bool accepted);

protected:
    void closeEvent(QCloseEvent *event) override;
    bool event(QEvent *event) override;
    bool eventFilter(QObject *watched, QEvent *event) override;
    void keyPressEvent(QKeyEvent *event) override;
    void resizeEvent(QResizeEvent *event) override;
    void showEvent(QShowEvent *event) override;

private:
    enum class Overlay { None, Tasks, KeyMap };

    struct Tab {
        QString cwd;
        QStringList back;
        QStringList forward;
        QHash<QString, QString> lastSelected;
        int lastRow = 0;
    };

    struct UndoStep {
        enum Kind { Moves, Renames, Restored } kind;
        QString description;
        QList<QPair<QString, QString>> pairs; // (original, current)
        // Identity of each current path when recorded; undo leaves alone
        // anything that has been replaced since.
        QList<FileStamp> ids;
    };

    void buildUi();
    void registerCommands();
    void bindDefaults();
    void loadConfig();
    void applyTheme();
    void applyOptions();
    void positionOverlays();

    void onCursorMoved();
    void onCurrentRefreshed();
    void onParentRefreshed();
    void updatePreview();
    void updateStatus();
    void updateHeader();
    // Errors and warnings also go to scout.log.
    void message(const QString &text, StatusBar::Level level = StatusBar::Level::Info);
    void error(const QString &text) { message(text, StatusBar::Level::Error); }

    void runFromKeys(const KeyMap::Result &result);
    // For a key the system repeats: whether it moves, scrolls, zooms or marks, which go on while a key is held.
    bool runsWhileHeld(const QKeyEvent *event) const;
    // How a command was started, for the log: "quit (key <C-q>)".
    QString trigger(const QString &command) const;

    void setCursor(int row);
    void moveCursor(int delta);
    void enter();
    void leave();
    void openTargets();
    void openWith(const DesktopApp &app, const QStringList &paths);
    void showOpenWith();
    bool handleEscape();
    void handleOverlayKey(QKeyEvent *event);
    void showWhichKey();
    void hideWhichKey();
    void cancelPendingKeys();
    void startVisual();
    void endVisual();
    void updateVisual();
    void showTasks();
    void showKeyMap();
    void closeOverlay();
    void toggleProperties();
    void updateProperties();

    void yank(bool cut);
    void paste(Task::Kind kind);
    void startTask(Task::Kind kind, const QStringList &paths, const QString &target);
    void onTaskFinished(Task *task);
    void promptRename();
    void promptCreate();
    void promptCreateFolder();
    void createPath(const QString &input);
    void confirm(const QString &title, const QString &meta, const QList<PickerItem> &items, const QString &body,
                 const QString &yes, std::function<void()> accept, std::function<void()> reject);
    void confirmDelete();
    void promptFilter();
    void promptSearch(bool backwards = false);
    void searchNext(int direction);
    QString searchPosition(const NameMatcher &matcher) const;
    void promptCommand(const QString &initial = {});
    void updateCommandList(const QString &text);
    QList<PickerItem> commandItems(const QString &query) const;
    void promptFind();
    void updateFinderList();
    void showContextMenu(int row, const QPoint &globalPos);
    void fillContextMenu(QMenu *menu, const FileEntry *entry);
    void addOpenWithMenu(QMenu *menu, const FileEntry &entry, const std::function<void()> &other);
    // Commands work on the cursor, the marks and the folder shown, and all of
    // these can change under an open menu. Puts the cursor back on `entry`
    // (empty for items that don't need one), and runs nothing if `cwd` or
    // `paths` aren't what the menu was opened on.
    void runFromMenu(const QString &command, const QString &cwd, const QString &entry, const QStringList &paths);

    void defineAction(const Action &action);
    const Action *findAction(const QString &name) const;
    void runAction(const QString &name, const QStringList &paths);
    void startAction(const Action &action, const QStringList &paths);
    void finishAction(const Action &action, const launcher::RunResult &result);
    void copyActionOutput(const QString &label, const QString &text);
    void openPrompt(PromptSpec spec);

    void saveTab();
    void loadTab(int index);
    void newTab(const QString &path);
    void closeTab();
    void updateTabs();

    void pushUndo(UndoStep step);
    void undo();
    void restoreFromTrash();
    void confirmEmptyTrash();

    void bulkRename();
    void startBulkRename(const QStringList &paths);
    void finishBulkRename(const QStringList &paths, const QStringList &lines, const QString &baseDir);
    QString editorCommand() const;

    void chooserAccept(bool fromCursor);
    void chooserAcceptPaths(const QStringList &paths);
    void chooserSave(const QString &name);
    void updateChooserHint();

    // Models and views
    Marks m_marks;
    ViewOptions m_options;
    DirModel *m_parentModel = nullptr;
    DirModel *m_currentModel = nullptr;
    ColumnView *m_parentView = nullptr;
    ColumnView *m_currentView = nullptr;
    Preview *m_preview = nullptr;
    QWidget *m_previewPane = nullptr;
    PropertiesShelf *m_shelf = nullptr;
    QSplitter *m_splitter = nullptr;
    HeaderBar *m_header = nullptr;
    QWidget *m_bottom = nullptr;
    QWidget *m_promptSpace = nullptr;
    StatusBar *m_status = nullptr;
    Prompt *m_prompt = nullptr;
    PickerList *m_picker = nullptr;
    Scrim *m_scrim = nullptr;
    WhichKey *m_whichKey = nullptr;
    TasksView *m_tasksView = nullptr;
    KeyMapSheet *m_keySheet = nullptr;
    FailureCard *m_failure = nullptr;
    Overlay m_overlay = Overlay::None;
    bool m_showPreview = true;

    // State
    QString m_cwd;
    QStringList m_back;
    QStringList m_forward;
    QHash<QString, QString> m_lastSelected;
    QString m_pendingSelect;
    int m_lastRow = 0;
    QString m_search;
    bool m_searchBackwards = false;
    bool m_searching = false; // the / bar is open
    ClipboardFiles m_register;

    // Properties shelf; folder sizes are counted on a worker thread.
    struct SizeCount {
        std::atomic_bool cancel = false;
        std::atomic_bool done = false;
        std::atomic<qint64> bytes = 0;
        std::atomic<int> children = -1;
    };
    bool m_propertiesOpen = false;
    // The targets the shelf shows; unset forces a refresh.
    std::optional<QString> m_propertiesKey;
    std::shared_ptr<SizeCount> m_sizeCount;
    QTimer m_sizeTimer;

    // Visual mode: marks are the ones from before plus anchor..cursor.
    bool m_visual = false;
    QString m_visualAnchor;
    int m_visualAnchorRow = 0;
    QSet<QString> m_visualBase;

    // Fuzzy finder
    FileWalker m_walker;
    QStringList m_finderItems;
    QString m_finderRoot;
    bool m_finderTruncated = false;
    bool m_finderActive = false;
    qint64 m_quitArmedAt = 0;
    QString m_trigger;     // keys running the current command, if any
    QString m_closeReason; // logged when the window closes
    QTimer m_finderTimer;

    // Tabs
    QList<Tab> m_tabs;
    int m_tab = 0;
    QList<Tab> m_closedTabs;

    // Undo
    QList<UndoStep> m_undo;
    QSet<Task *> m_undoTasks;

    // Actions from scout.conf
    QList<Action> m_actions;
    QStringList m_menu = actions::defaultMenu();
    QStringList m_runningActions; // labels
    std::function<void()> m_pendingCopy; // waits for the window to be active

    // Bulk rename
    std::unique_ptr<QTemporaryDir> m_renameDir;
    QStringList m_renamePaths;
    QTimer m_renamePoll;
    QString m_editor;

    // File chooser
    ChooserRequest m_chooser;
    ChooserBar *m_chooserBar = nullptr;
    std::function<void(const ChooserResult &)> m_chooserDone;

    TaskManager m_tasks;
    KeyMap m_keys;
    KeyMap m_defaultKeys;
    CommandRegistry m_commands;
    QTimer m_previewTimer;
    QTimer m_whichKeyTimer;
    QTimer m_ambiguityTimer;
    bool m_loadUserConfig;
    bool m_loadingConfig = false;
};
