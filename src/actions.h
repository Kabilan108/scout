#pragma once

#include <QColor>
#include <QIcon>
#include <QSet>
#include <QString>
#include <QStringList>

// A program from scout.conf that runs on the selected files:
// action <name> <label> [options] <program> [arguments]
struct Action {
    QString name;
    QString label;
    QString icon; // absolute image path; empty for none
    bool filesOnly = false;
    bool confirm = false;
    bool copyOutput = false;
    QStringList command; // the selected paths are appended when it runs
};

namespace actions {

// Reads the words after `action`. On a problem, `name` is still set if it was usable.
Action parse(const QStringList &args, QString *problem);

// What `menu` accepts besides action names: built-in items, `actions`
// (every action not named in the line) and `|` (a divider).
const QStringList &builtinItems();
const QStringList &defaultMenu();
QString checkMenu(const QStringList &items, const QSet<QString> &actionNames);

// Black, white and single-grey images are redrawn in `ink`, so one-color SVGs
// stay visible in dark and light themes. Null if the image can't be read.
QIcon icon(const QString &path, int size, qreal devicePixelRatio, const QColor &ink);

} // namespace actions
